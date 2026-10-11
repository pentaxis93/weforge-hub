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

use registry_api::{
    Added, Challenge, ChallengeReply, ErrorDetail, ErrorReply, Pending, ReceivedCode, Removed,
    Status, canonical_nid, canonical_rid,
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

type Handler = Box<dyn FnMut(&Recorded) -> Script + Send>;

pub struct StubRegistry {
    port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
    all: Arc<Mutex<Vec<Recorded>>>,
    discovery: Arc<Mutex<Option<Handler>>>,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl StubRegistry {
    /// A registry that answers `GET …/registry`, the discovery document, as
    /// a seed serving this client's contract, and passes every other request
    /// to `handler`. Discovery requests are left out of `requests`, so a
    /// test reads only the requests its script answers; `all_requests`
    /// holds both, in order.
    pub fn start(handler: impl FnMut(&Recorded) -> Script + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub registry");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let all = Arc::new(Mutex::new(Vec::new()));
        let discovery = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let shared_requests = requests.clone();
        let shared_all = all.clone();
        let shared_discovery = discovery.clone();
        let shared_stop = stop.clone();
        let handler = Arc::new(Mutex::new(handler));
        let listener = thread::spawn(move || {
            while !shared_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = shared_requests.clone();
                        let all = shared_all.clone();
                        let discovery = shared_discovery.clone();
                        let handler = handler.clone();
                        thread::spawn(move || serve(stream, &requests, &all, &discovery, &handler));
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
            all,
            discovery,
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
    /// Answer the discovery document with `handler` from now on.
    pub fn script_discovery(&self, handler: impl FnMut(&Recorded) -> Script + Send + 'static) {
        *self.discovery.lock().unwrap() = Some(Box::new(handler));
    }
    /// Answer the discovery document as a seed serving this client's
    /// contract again.
    pub fn serve_discovery(&self) {
        *self.discovery.lock().unwrap() = None;
    }
    pub fn all_requests(&self) -> Vec<Recorded> {
        self.all.lock().unwrap().clone()
    }
    pub fn discoveries(&self) -> usize {
        self.all_requests()
            .iter()
            .filter(|request| is_discovery(request))
            .count()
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

fn is_discovery(request: &Recorded) -> bool {
    request.method == "GET" && request.path().ends_with(registry_api::DISCOVERY_PATH)
}

/// A discovery document naming `contracts`.
pub fn discovery_body(contracts: &[&str]) -> String {
    serde_json::json!({"service": "registry", "version": "0.1.0", "commit": null,
                       "contracts": contracts})
    .to_string()
}

fn serve(
    mut stream: TcpStream,
    requests: &Mutex<Vec<Recorded>>,
    all: &Mutex<Vec<Recorded>>,
    discovery: &Mutex<Option<Handler>>,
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
    all.lock().unwrap().push(request.clone());
    let script = if is_discovery(&request) {
        match discovery.lock().unwrap().as_mut() {
            Some(handler) => handler(&request),
            None => Script::Respond {
                status: 200,
                body: discovery_body(&[registry_api::CONTRACT]),
            },
        }
    } else {
        requests.lock().unwrap().push(request.clone());
        handler.lock().unwrap()(&request)
    };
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

// The canned replies below are built from the registry API's own types, so a
// flow test cannot run against a shape the server never sends. Tests that
// need a malformed reply write it by hand.

pub fn challenge_body(n: u8) -> String {
    json(&ChallengeReply {
        challenge: Challenge::from_bytes([n; 32]),
        expires_in: 60,
    })
}

/// A new add (`added`) is not yet registered; a repeated one finds the
/// repository registered.
pub fn added_body(rid: &str, signer: &str, added: bool) -> String {
    json(&Added {
        rid: canonical_rid(rid).expect("a canonical stub RID"),
        signer: canonical_nid(signer).expect("a canonical stub NID"),
        registered: !added,
        added,
    })
}

pub fn removed_body(rid: &str, signer: &str, removed: bool) -> String {
    json(&Removed {
        rid: canonical_rid(rid).expect("a canonical stub RID"),
        signer: canonical_nid(signer).expect("a canonical stub NID"),
        registered: false,
        removed,
    })
}

/// A status. A registered repository, and one whose add awaits
/// verification (`pending: Some(true)`), carry `added_at`.
pub fn status_body(registered: bool, pending: Option<bool>, url: &str) -> String {
    let at = "2026-09-26T00:00:00Z".to_owned();
    json(&Status {
        registered,
        added_at: (registered || pending == Some(true)).then(|| at.clone()),
        pending: pending.map(|unverified| Pending {
            requested_at: at.clone(),
            unverified,
        }),
        seeding: None,
        delegates: Vec::new(),
        url: url.to_owned(),
    })
}

pub fn error_body(code: &str, retryable: bool) -> String {
    json(&ErrorReply {
        error: ErrorDetail {
            code: ReceivedCode::from(code),
            message: "stub".to_owned(),
            retryable,
        },
    })
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("serialize a stub reply")
}
