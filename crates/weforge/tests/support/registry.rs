#![allow(dead_code)]

use std::fmt::Write as _;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use weforge::registry::config::RegistryConfig;

pub const RECEIVER_NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const MAX_HEAD_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }
    pub fn query(&self) -> Option<&str> {
        self.target.split_once('?').map(|(_, query)| query)
    }
}

pub enum Script {
    Respond {
        status: u16,
        body: String,
    },
    RespondWithHeaders {
        status: u16,
        body: String,
        headers: Vec<(String, String)>,
    },
    Close,
    Hang(Duration),
}

pub struct StubRegistry {
    port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl StubRegistry {
    pub fn start(handler: impl FnMut(&Recorded) -> Script + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub registry");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let shared_requests = requests.clone();
        let shared_stop = stop.clone();
        let handler = Arc::new(Mutex::new(handler));
        let listener = thread::spawn(move || {
            while !shared_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = shared_requests.clone();
                        let handler = handler.clone();
                        thread::spawn(move || serve(stream, &requests, &handler));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("stub accept: {error}"),
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            listener: Some(listener),
        }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/registry/v1", self.port)
    }
    pub fn config(&self) -> RegistryConfig {
        RegistryConfig::new(&self.url(), RECEIVER_NID, "127.0.0.1:8776").unwrap()
    }
    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
    pub fn count(&self, method: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.method == method)
            .count()
    }
}

impl Drop for StubRegistry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.listener.take().unwrap().join().unwrap();
    }
}

fn serve(
    mut stream: TcpStream,
    requests: &Mutex<Vec<Recorded>>,
    handler: &Mutex<impl FnMut(&Recorded) -> Script>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut bytes = Vec::new();
    let head_end = loop {
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        if bytes.len() >= MAX_HEAD_BYTES {
            return;
        }
        let mut chunk = [0; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(length) => bytes.extend_from_slice(&chunk[..length]),
        }
    };
    if head_end > MAX_HEAD_BYTES {
        return;
    }
    let Ok(head) = std::str::from_utf8(&bytes[..head_end]) else {
        return;
    };
    let mut lines = head.split("\r\n");
    let Some(first) = lines.next() else {
        return;
    };
    let mut first = first.split_whitespace();
    let (Some(method), Some(target)) = (first.next(), first.next()) else {
        return;
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
        })
        .collect();
    let content_length = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = bytes[head_end..].to_vec();
    while body.len() < content_length {
        let mut chunk = [0; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(length) => body.extend_from_slice(&chunk[..length]),
        }
    }
    body.truncate(content_length);
    let request = Recorded {
        method: method.to_owned(),
        target: target.to_owned(),
        headers,
        body,
    };
    requests.lock().unwrap().push(request.clone());
    let script = handler.lock().unwrap()(&request);
    match script {
        Script::Respond { status, body } => write_response(&mut stream, status, &body, &[]),
        Script::RespondWithHeaders {
            status,
            body,
            headers,
        } => write_response(&mut stream, status, &body, &headers),
        Script::Close => {}
        Script::Hang(duration) => thread::sleep(duration),
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str, headers: &[(String, String)]) {
    let mut head = format!(
        "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        // Writing to a String cannot fail.
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

pub fn challenge_body(n: u8) -> String {
    serde_json::json!({"challenge": format!("{n:02x}").repeat(32), "expires_in": 60}).to_string()
}

pub fn added_body(rid: &str, signer: &str, added: bool) -> String {
    serde_json::json!({"rid": rid, "signer": signer, "listed": true, "added": added}).to_string()
}

pub fn removed_body(rid: &str, signer: &str, removed: bool) -> String {
    serde_json::json!({"rid": rid, "signer": signer, "listed": false, "removed": removed})
        .to_string()
}

pub fn status_body(
    listed: bool,
    pending: Option<bool>,
    target: Option<(&str, Option<&str>)>,
    url: &str,
) -> String {
    let pending = pending.map(|unverified| serde_json::json!({"requested_at": "2026-09-26T00:00:00Z", "unverified": unverified}));
    let target = target.map(|(verification, error_code)| serde_json::json!({"verification": verification, "error_code": error_code}));
    serde_json::json!({
        "listed": listed,
        "added_at": listed.then_some("2026-09-26T00:00:00Z"),
        "pending": pending,
        "seeding": null,
        "delegates": [],
        "target": target,
        "url": url,
    })
    .to_string()
}

pub fn error_body(code: &str, retryable: bool) -> String {
    serde_json::json!({"error": {"code": code, "message": "stub", "retryable": retryable}})
        .to_string()
}
