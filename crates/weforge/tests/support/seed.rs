#![allow(dead_code)]

use super::registry::{self, RECEIVER_NID, Recorded, Script, StubRegistry};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use weforge::registry::config::RegistryConfig;

pub type Handler = Box<dyn FnMut(&Recorded) -> Script + Send>;
pub type CommandLog = Arc<(Mutex<Vec<serde_json::Value>>, Condvar)>;

pub const URL: &str = "https://seed.example/nodes/seed.example/repository";

/// A loopback registry whose script a test sets once local readiness has fixed
/// the target. Until then every request is closed without an answer.
pub struct Seed {
    pub stub: StubRegistry,
    handler: Arc<Mutex<Handler>>,
}

impl Seed {
    pub fn start() -> Self {
        let handler: Arc<Mutex<Handler>> = Arc::new(Mutex::new(Box::new(|_| Script::Close)));
        let shared = handler.clone();
        let stub = StubRegistry::start(move |request| {
            let mut handler = shared.lock().unwrap();
            (*handler)(request)
        });
        Self { stub, handler }
    }

    pub fn config(&self) -> RegistryConfig {
        self.stub.config()
    }

    pub fn script(&self, handler: impl FnMut(&Recorded) -> Script + Send + 'static) {
        *self.handler.lock().unwrap() = Box::new(handler);
    }

    pub fn methods(&self) -> Vec<String> {
        self.stub
            .requests()
            .iter()
            .map(|request| request.method.clone())
            .collect()
    }
}

pub fn respond(status: u16, body: String) -> Script {
    Script::Respond { status, body }
}

pub fn plain(registered: bool, pending: Option<bool>) -> Script {
    respond(200, registry::status_body(registered, pending, None, URL))
}

/// Every status says registered, as for a repository already in `WeForge`.
pub fn registered() -> impl FnMut(&Recorded) -> Script + Send + 'static {
    |request| match request.method.as_str() {
        "GET" => plain(true, None),
        other => panic!("unexpected registry request {other} {}", request.target),
    }
}

/// Unregistered until one add by `signer`, then pending once, then
/// registered. The added RID is the one in the request's path.
pub fn registering(signer: &str) -> impl FnMut(&Recorded) -> Script + Send + 'static {
    let signer = signer.to_owned();
    let mut added = false;
    let mut polls = 0;
    move |request| match request.method.as_str() {
        "GET" if !added => plain(false, None),
        "GET" => {
            polls += 1;
            if polls == 1 {
                plain(false, Some(false))
            } else {
                plain(true, None)
            }
        }
        "POST" => respond(201, registry::challenge_body(1)),
        "PUT" => {
            added = true;
            let rid = request.path().rsplit('/').next().unwrap().to_owned();
            respond(200, registry::added_body(&rid, &signer, true))
        }
        other => panic!("unexpected registry request {other}"),
    }
}

pub fn command_names(log: &CommandLog) -> Vec<String> {
    log.0
        .lock()
        .unwrap()
        .iter()
        .map(|command| command["command"].as_str().unwrap().to_owned())
        .collect()
}

pub const ANNOUNCE: [&str; 6] = [
    "session",
    "connect",
    "session",
    "addInventory",
    "announceInventory",
    "announceRefsFor",
];

/// A fake native control socket answering the announcement commands.
pub struct NativeControl {
    path: PathBuf,
    commands: CommandLog,
    rids: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl NativeControl {
    #[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
    pub fn start(profile: &Path, creator_nid: &str) -> Self {
        let profile = ::radicle::profile::Home::load(profile).unwrap();
        let path = profile.socket_default();
        let _ = fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let commands: CommandLog = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let command_log = Arc::clone(&commands);
        let stop_flag = Arc::clone(&stop);
        let rids = Arc::new(Mutex::new(Vec::new()));
        let observed_rids = Arc::clone(&rids);
        let creator = creator_nid.to_owned();
        let worker = thread::spawn(move || {
            let mut sessions = 0;
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_millis(100)))
                            .unwrap();
                        let mut line = String::new();
                        let read = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                        if let Err(error) = read {
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                            ) {
                                continue;
                            }
                            break;
                        }
                        if line.is_empty() {
                            continue;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                        let command: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let name = command["command"].as_str().unwrap().to_owned();
                        if name == "session" {
                            assert_eq!(command["nid"], RECEIVER_NID);
                        }
                        let (log, wake) = &*command_log;
                        log.lock().unwrap().push(command.clone());
                        wake.notify_all();
                        let response = match name.as_str() {
                            "session" if sessions == 0 => {
                                sessions += 1;
                                "null".to_owned()
                            }
                            "session" => format!(
                                r#"{{"nid":"{RECEIVER_NID}","link":"outbound","addr":"127.0.0.1:8776","state":{{"connected":{{"since":1699983994234}}}}}}"#
                            ),
                            "connect" => {
                                assert_eq!(
                                    command["addr"],
                                    format!("{RECEIVER_NID}@127.0.0.1:8776")
                                );
                                assert_eq!(command["opts"]["persistent"], true);
                                assert!(command["opts"].get("timeout").is_some());
                                r#"{"status":"connected"}"#.to_owned()
                            }
                            "addInventory" => {
                                observed_rids
                                    .lock()
                                    .unwrap()
                                    .push(command["rid"].as_str().unwrap().to_owned());
                                "{}".to_owned()
                            }
                            "announceInventory" => {
                                assert_eq!(
                                    command,
                                    serde_json::json!({"command":"announceInventory"})
                                );
                                "{}".to_owned()
                            }
                            "announceRefsFor" => {
                                observed_rids
                                    .lock()
                                    .unwrap()
                                    .push(command["rid"].as_str().unwrap().to_owned());
                                assert_eq!(command["namespaces"], serde_json::json!([creator]));
                                format!(r#"{{"remote":"{creator}","at":"{}"}}"#, "a".repeat(40))
                            }
                            other => panic!("unexpected native control command: {other}"),
                        };
                        stream.write_all(response.as_bytes()).unwrap();
                        stream.write_all(b"\n").unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            path,
            commands,
            rids,
            stop,
            worker: Some(worker),
        }
    }

    pub fn rids(&self) -> Vec<String> {
        self.rids.lock().unwrap().clone()
    }

    pub fn log(&self) -> CommandLog {
        Arc::clone(&self.commands)
    }

    pub fn wait_for_commands(&self, expected: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let (log, wake) = &*self.commands;
        let mut commands = log.lock().unwrap();
        while commands.len() < expected {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out observing native commands");
            let (next, timeout) = wake.wait_timeout(commands, remaining).unwrap();
            commands = next;
            assert!(!timeout.timed_out() || commands.len() >= expected);
        }
        let names = commands
            .iter()
            .map(|command| command["command"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(names.len(), expected);
        names
    }
}

impl Drop for NativeControl {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut wake) = std::os::unix::net::UnixStream::connect(&self.path) {
            let _ = wake.write_all(b"\n");
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}
