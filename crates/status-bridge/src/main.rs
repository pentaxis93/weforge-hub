use std::env;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use conventions::{Exit, output};

const PROGRAM: &str = "radicle-status-bridge";

const DEFAULT_UPSTREAM: &str = "/var/lib/radicle/node/control.sock";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_LIMIT: usize = 1_024;
const RESPONSE_LIMIT: usize = 65_536;

fn top_level_members(data: &[u8]) -> usize {
    let mut depth = 0_u32;
    let mut members = 1_usize;
    let mut in_string = false;
    let mut escaped = false;

    for byte in data {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 1 => members += 1,
            _ => {}
        }
    }
    members
}

fn validate_request(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() > REQUEST_LIMIT {
        return Err("request too large".to_owned());
    }
    let value: serde_json::Value =
        serde_json::from_slice(data).map_err(|error| format!("invalid request JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "expected exactly one command".to_owned())?;
    if object.len() != 1 || top_level_members(data) != 1 {
        return Err("expected exactly one command".to_owned());
    }
    let command = object
        .get("command")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "expected exactly one command".to_owned())?;
    match command {
        "status" => Ok(b"{\"command\": \"status\"}\n".to_vec()),
        "config" => Ok(b"{\"command\": \"config\"}\n".to_vec()),
        _ => Err("only status and config are permitted".to_owned()),
    }
}

fn read_line(stream: &UnixStream, limit: usize) -> Result<Vec<u8>, String> {
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    BufReader::new(stream)
        .take(u64::try_from(limit + 1).expect("protocol limits fit in u64"))
        .read_until(b'\n', &mut response)
        .map_err(|error| error.to_string())?;
    Ok(response)
}

fn connect_with_timeout(path: &Path) -> Result<UnixStream, String> {
    let path = path.to_owned();
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = sender.send(UnixStream::connect(path));
    });
    receiver
        .recv_timeout(IO_TIMEOUT)
        .map_err(|_| "upstream connection timed out".to_owned())?
        .map_err(|error| error.to_string())
}

fn serve(client: &UnixStream, upstream: &Path) -> Result<(), String> {
    let request = read_line(client, REQUEST_LIMIT)?;
    if !request.ends_with(b"\n") {
        return Err("expected bounded newline-terminated request".to_owned());
    }
    let outgoing = validate_request(&request)?;

    let mut node = connect_with_timeout(upstream)?;
    node.set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|error| error.to_string())?;
    node.write_all(&outgoing)
        .map_err(|error| error.to_string())?;
    let response = read_line(&node, RESPONSE_LIMIT)?;
    if response.len() > RESPONSE_LIMIT || !response.ends_with(b"\n") {
        return Err("invalid node response framing".to_owned());
    }
    serde_json::from_slice::<serde_json::Value>(&response)
        .map_err(|error| format!("invalid node response JSON: {error}"))?;

    client
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|error| error.to_string())?;
    (&*client)
        .write_all(&response)
        .map_err(|error| error.to_string())
}

enum Arguments {
    Help,
    Run { upstream: PathBuf },
}

fn usage() -> &'static str {
    "Usage: radicle-status-bridge [--upstream PATH]\n\nForward one read-only Radicle status/config RPC from a connected fd 0.\n\nOptions:\n    --upstream PATH  Radicle node control socket\n    -h, --help       Print help\n"
}

fn arguments() -> Result<Arguments, String> {
    let mut args = env::args_os().skip(1);
    let mut upstream = PathBuf::from(DEFAULT_UPSTREAM);
    while let Some(argument) = args.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Arguments::Help);
        }
        if argument == "--upstream" {
            upstream = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| "--upstream requires a path".to_owned())?;
        } else {
            return Err(format!("unknown option: {}", argument.to_string_lossy()));
        }
    }
    Ok(Arguments::Run { upstream })
}

fn run(upstream: &Path) -> Result<(), String> {
    let owned = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| error.to_string())?;
    let client = UnixStream::from(owned);
    serve(&client, upstream)
}

/// A responder: it keeps the default signal dispositions, so a signal ends
/// it with nothing written and no reply sent.
fn main() -> Exit {
    let upstream = match arguments() {
        Ok(Arguments::Help) => {
            let _ = output::stdout(usage());
            return Exit::Done;
        }
        Ok(Arguments::Run { upstream }) => upstream,
        Err(error) => {
            let _ = output::diagnostic(PROGRAM, &error);
            return Exit::Usage;
        }
    };
    match run(&upstream) {
        Ok(()) => Exit::Done,
        Err(error) => {
            let _ = output::diagnostic(PROGRAM, &error);
            Exit::Failed
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use super::{serve, validate_request};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn socket_path(name: &str) -> PathBuf {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("status-bridge-{}-{serial}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        directory.join(name)
    }

    #[test]
    fn validation_accepts_only_one_allowed_command() {
        assert_eq!(
            validate_request(br#"{"command":"status"}"#).unwrap(),
            b"{\"command\": \"status\"}\n"
        );
        assert_eq!(
            validate_request(br#"{"command":"config"}"#).unwrap(),
            b"{\"command\": \"config\"}\n"
        );

        for rejected in [
            br#"{"command":"shutdown"}"#.as_slice(),
            br#"{"command":"status","extra":true}"#,
            br#"{"command":"status","command":"config"}"#,
            br#"{"command":NaN}"#,
            b"[]",
            b"bad",
        ] {
            assert!(validate_request(rejected).is_err(), "accepted {rejected:?}");
        }
    }

    #[test]
    fn validation_enforces_request_boundary() {
        let mut accepted = br#"{"command":"status"}"#.to_vec();
        accepted.resize(1_023, b' ');
        accepted.push(b'\n');
        assert!(validate_request(&accepted).is_ok());

        let mut rejected = br#"{"command":"status"}"#.to_vec();
        rejected.resize(1_024, b' ');
        rejected.push(b'\n');
        assert!(validate_request(&rejected).is_err());
    }

    #[test]
    fn serve_reconstructs_one_request_and_preserves_response_bytes() {
        let path = socket_path("node.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let responder = thread::spawn(move || {
            let (mut upstream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            loop {
                let mut byte = [0];
                upstream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            assert_eq!(request, b"{\"command\": \"status\"}\n");
            upstream
                .write_all(b"{ \"status\" : \"ok\", \"details\" : [1, 2] }\n")
                .unwrap();
        });

        let (mut client, bridge) = UnixStream::pair().unwrap();
        client
            .write_all(b"{\"command\":\"status\"}\n{\"command\":\"shutdown\"}\n")
            .unwrap();
        serve(&bridge, &path).unwrap();
        drop(bridge);

        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        assert_eq!(response, b"{ \"status\" : \"ok\", \"details\" : [1, 2] }\n");
        responder.join().unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn response_boundary_accepts_65536_and_rejects_65537_bytes() {
        for (length, accepted) in [(65_536, true), (65_537, false)] {
            let path = socket_path("node.sock");
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let responder = thread::spawn(move || {
                let (mut upstream, _) = listener.accept().unwrap();
                let mut request = [0; 21];
                upstream.read_exact(&mut request).unwrap();
                let mut response = b"{\"x\":\"".to_vec();
                response.resize(length - 3, b'a');
                response.extend_from_slice(b"\"}\n");
                assert_eq!(response.len(), length);
                upstream.write_all(&response).unwrap();
            });
            let (mut client, bridge) = UnixStream::pair().unwrap();
            client.write_all(b"{\"command\":\"status\"}\n").unwrap();
            assert_eq!(serve(&bridge, &path).is_ok(), accepted);
            responder.join().unwrap();
            fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn malformed_unframed_and_nonstandard_responses_are_rejected() {
        for response in [
            b"not-json\n".as_slice(),
            b"NaN\n",
            b"Infinity\n",
            b"-Infinity\n",
            b"{\"status\":\"ok\"}",
        ] {
            let path = socket_path("node.sock");
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let response = response.to_vec();
            let responder = thread::spawn(move || {
                let (mut upstream, _) = listener.accept().unwrap();
                let mut request = [0; 21];
                upstream.read_exact(&mut request).unwrap();
                upstream.write_all(&response).unwrap();
            });
            let (mut client, bridge) = UnixStream::pair().unwrap();
            client.write_all(b"{\"command\":\"status\"}\n").unwrap();
            assert!(serve(&bridge, &path).is_err());
            responder.join().unwrap();
            fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn rejected_request_does_not_connect_upstream() {
        let path = socket_path("node.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (mut client, bridge) = UnixStream::pair().unwrap();
        client.write_all(b"{\"command\":\"shutdown\"}\n").unwrap();

        assert!(serve(&bridge, &path).is_err());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
