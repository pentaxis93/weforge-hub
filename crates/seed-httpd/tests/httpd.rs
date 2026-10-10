#![allow(clippy::unwrap_used)]
//! radicle-httpd on a seed node's profile serves what the node fetches.
//!
//! The seed node and HTTPD share one profile; a second node contributes a
//! repository. HTTPD starts before the seed holds anything, so every object it
//! serves arrives through the node's fetch, the path that writes packs readable
//! only by their owner. HTTPD must serve the first fetch and a later update,
//! report the node through its native control socket, and follow the node
//! through an outage.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const REQUIRED_RAD_VERSION: &str = "rad 1.10.3 ";
const REQUIRED_NODE_VERSION: &str = "radicle-node 1.10.3 ";
const REQUIRED_HTTPD_VERSION: &str = "radicle-httpd 0.28.0 ";
const WAIT: Duration = Duration::from_secs(30);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        // Short, because a node's control socket path must fit in sun_path.
        let path = PathBuf::from(format!("/tmp/wfh-{}-{serial}", std::process::id()));
        fs::create_dir(&path).expect("create short HTTPD integration directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_pipe<R: Read>(mut pipe: R) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn run_command<I, S>(
    program: &Path,
    arguments: I,
    cwd: &Path,
    environment: &[(OsString, OsString)],
    input: Option<&[u8]>,
    timeout: Duration,
) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir(cwd)
        .envs(environment.iter().cloned())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().expect("spawn integration command");
    if let Some(input) = input {
        child
            .stdin
            .take()
            .expect("piped command stdin")
            .write_all(input)
            .expect("write command stdin");
    }
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout_worker = thread::spawn(move || read_pipe(stdout));
    let stderr_worker = thread::spawn(move || read_pipe(stderr));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll integration command") {
            break status;
        }
        assert!(
            started.elapsed() < timeout,
            "command timed out: {command:?}"
        );
        thread::sleep(Duration::from_millis(20));
    };
    Output {
        status,
        stdout: stdout_worker
            .join()
            .expect("stdout reader")
            .expect("read stdout"),
        stderr: stderr_worker
            .join()
            .expect("stderr reader")
            .expect("read stderr"),
    }
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn stdout_line(output: &Output, context: &str) -> String {
    assert_success(output, context);
    String::from_utf8(output.stdout.clone())
        .expect("UTF-8 output")
        .trim()
        .to_owned()
}

fn require_executable(name: &str) -> PathBuf {
    let value = std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set"));
    let path = PathBuf::from(value);
    let metadata = fs::metadata(&path).unwrap_or_else(|error| {
        panic!(
            "required executable is unavailable at {}: {error}",
            path.display()
        )
    });
    assert!(
        metadata.is_file(),
        "required binary is not a file: {}",
        path.display()
    );
    assert_ne!(
        metadata.mode() & 0o111,
        0,
        "required binary is not executable: {}",
        path.display()
    );
    path
}

fn assert_version(path: &Path, expected: &str) {
    let output = run_command(
        path,
        ["--version"],
        Path::new("/tmp"),
        &[],
        None,
        Duration::from_secs(10),
    );
    assert_success(&output, "version query");
    let lines: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&output.stderr).lines())
        .filter(|line| line.trim().starts_with(expected))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "{} did not report exactly one {expected:?} line; stdout={} stderr={}",
        path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn valid_rad_id(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|body| !body.is_empty() && body.bytes().all(is_base58))
}

fn is_base58(byte: u8) -> bool {
    matches!(byte, b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z')
}

fn reserve_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .expect("reserve loopback port")
        .local_addr()
        .expect("reserved port address")
        .port()
}

fn terminate(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(status.success(), "kill -TERM failed");
    let started = Instant::now();
    loop {
        if child.try_wait().expect("poll terminated child").is_some() {
            return;
        }
        if started.elapsed() >= Duration::from_secs(5) {
            child.kill().expect("kill unresponsive child");
            child.wait().expect("reap killed child");
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for<T>(message: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(started.elapsed() < WAIT, "{message}");
        thread::sleep(Duration::from_millis(100));
    }
}

fn git(arguments: &[&str], cwd: &Path, environment: &[(OsString, OsString)]) {
    let output = run_command(
        Path::new("git"),
        arguments,
        cwd,
        environment,
        None,
        Duration::from_secs(30),
    );
    assert_success(&output, &format!("git {}", arguments.join(" ")));
}

/// One Radicle node with its own profile, started and stopped by the test.
struct Node {
    root: PathBuf,
    home: PathBuf,
    rad: PathBuf,
    daemon: PathBuf,
    environment: Vec<(OsString, OsString)>,
    port: u16,
    child: Option<Child>,
    starts: u32,
}

impl Node {
    fn new(root: &Path, name: &str, rad: &Path) -> Self {
        let home = root.join(name);
        fs::create_dir(&home).expect("create profile");
        let mut environment: Vec<_> = std::env::vars_os().collect();
        environment.retain(|(variable, _)| variable != "RAD_SOCKET");
        environment.push((OsString::from("RAD_HOME"), home.clone().into_os_string()));
        environment.push((OsString::from("RAD_PASSPHRASE"), OsString::new()));
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        environment.push((
            OsString::from("PATH"),
            OsString::from(format!(
                "{}:{}",
                rad.parent().unwrap().display(),
                inherited_path.to_string_lossy()
            )),
        ));
        let node = Self {
            root: root.to_owned(),
            home,
            rad: rad.to_owned(),
            daemon: rad.with_file_name("radicle-node"),
            environment,
            port: reserve_port(),
            child: None,
            starts: 0,
        };
        let authenticated = node.rad(&["auth", "--alias", name, "--stdin"], None, Some(b"\n"));
        assert_success(&authenticated, "rad auth");
        node.make_hermetic();
        node
    }

    fn rad(&self, arguments: &[&str], cwd: Option<&Path>, input: Option<&[u8]>) -> Output {
        run_command(
            &self.rad,
            arguments,
            cwd.unwrap_or(&self.home),
            &self.environment,
            input,
            WAIT,
        )
    }

    /// Keep the node off the public network: it reaches only the peers the
    /// test names.
    fn make_hermetic(&self) {
        let path = self.home.join("config.json");
        let mut config: Value =
            serde_json::from_slice(&fs::read(&path).expect("read config")).expect("parse config");
        config["preferredSeeds"] = Value::Array(Vec::new());
        config["node"]["connect"] = Value::Array(Vec::new());
        config["node"]["peers"] = serde_json::json!({"type": "static"});
        let mut bytes = serde_json::to_vec(&config).expect("serialize config");
        bytes.push(b'\n');
        fs::write(path, bytes).expect("write hermetic config");
    }

    fn id(&self) -> String {
        let id = stdout_line(&self.rad(&["self", "--nid"], None, None), "rad self --nid");
        assert!(valid_rad_id(&id, "z"), "invalid node ID: {id}");
        id
    }

    fn address(&self) -> String {
        format!("{}@127.0.0.1:{}", self.id(), self.port)
    }

    fn control_socket(&self) -> PathBuf {
        self.home.join("node/control.sock")
    }

    fn start(&mut self) {
        self.starts += 1;
        let log_path = self.root.join(format!(
            "{}-node-{}.log",
            self.home.file_name().unwrap().to_string_lossy(),
            self.starts
        ));
        let log = File::create(&log_path).expect("create node log");
        let mut command = Command::new(&self.daemon);
        command
            .args(["--listen", &format!("127.0.0.1:{}", self.port)])
            .current_dir(&self.home)
            .envs(self.environment.iter().cloned())
            .stdout(Stdio::from(log.try_clone().expect("clone node log")))
            .stderr(Stdio::from(log));
        self.child = Some(command.spawn().expect("start Radicle node"));
        let socket = self.control_socket();
        wait_for(
            "Radicle node did not expose a working control socket",
            || {
                if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                    panic!(
                        "Radicle node exited {status}: {}",
                        fs::read_to_string(&log_path).unwrap_or_default()
                    );
                }
                (fs::metadata(&socket).is_ok_and(|metadata| metadata.file_type().is_socket())
                    && rpc(&socket, "status").is_ok())
                .then_some(())
            },
        );
    }

    fn stop(&mut self) {
        terminate(self.child.as_mut().expect("running node"));
        self.child = None;
        let socket = self.control_socket();
        wait_for("Radicle node left its control socket behind", || {
            (!socket.exists()).then_some(())
        });
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            terminate(&mut child);
        }
    }
}

/// radicle-httpd running on a node's profile, exactly as the node runs: same
/// `RAD_HOME`, and the node's own control socket for status.
struct Httpd {
    child: Child,
    port: u16,
}

impl Httpd {
    fn start(httpd_bin: &Path, node: &Node) -> Self {
        let port = reserve_port();
        let log_path = node.root.join("httpd.log");
        let log = File::create(&log_path).expect("create HTTPD log");
        let mut command = Command::new(httpd_bin);
        command
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .current_dir(&node.root)
            .envs(node.environment.iter().cloned())
            .env("RUST_LOG", "warn")
            .stdout(Stdio::from(log.try_clone().expect("clone HTTPD log")))
            .stderr(Stdio::from(log));
        let mut httpd = Self {
            child: command.spawn().expect("start radicle-httpd"),
            port,
        };
        wait_for("radicle-httpd did not become ready on loopback", || {
            if let Some(status) = httpd.child.try_wait().unwrap() {
                panic!(
                    "radicle-httpd exited {status}: {}",
                    fs::read_to_string(&log_path).unwrap_or_default()
                );
            }
            httpd.get("/api/v1/node").ok().map(|_| ())
        });
        httpd
    }

    fn get(&self, path: &str) -> Result<(u16, Value), String> {
        http_get(self.port, path)
    }

    fn json(&self, path: &str) -> Value {
        match self.get(path) {
            Ok((200, body)) => body,
            Ok((status, body)) => panic!("HTTP request {path} returned {status}: {body}"),
            Err(error) => panic!("HTTP request {path} failed: {error}"),
        }
    }

    fn head(&self, rid: &str) -> Option<String> {
        match self.get(&format!("/api/v1/repos/{rid}")) {
            Ok((200, body)) => body["payloads"]["xyz.radicle.project"]["meta"]["head"]
                .as_str()
                .map(str::to_owned),
            _ => None,
        }
    }

    fn wait_for_node_state(&self, expected: &str) -> Value {
        wait_for(
            &format!("HTTPD did not report node state {expected}"),
            || match self.get("/api/v1/node") {
                Ok((200, node)) if node["state"] == expected => Some(node),
                _ => None,
            },
        )
    }
}

impl Drop for Httpd {
    fn drop(&mut self) {
        terminate(&mut self.child);
    }
}

fn rpc(path: &Path, command: &str) -> Result<Value, String> {
    let mut stream = UnixStream::connect(path).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|error| error.to_string())?;
    writeln!(stream, "{{\"command\":\"{command}\"}}").map_err(|error| error.to_string())?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    if !response.ends_with(b"\n") {
        return Err(format!(
            "{} returned no complete JSON frame",
            path.display()
        ));
    }
    serde_json::from_slice(&response).map_err(|error| error.to_string())
}

/// The status code and JSON body of one GET on loopback.
fn http_get(port: u16, path: &str) -> Result<(u16, Value), String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|error| error.to_string())?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "HTTP response has no header terminator".to_owned())?;
    let headers = String::from_utf8_lossy(&response[..separator]);
    let mut lines = headers.lines();
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("HTTP response has no status: {headers}"))?;
    if !lines.any(|line| line.eq_ignore_ascii_case("content-type: application/json")) {
        return Err(format!("response is not application/json: {headers}"));
    }
    let body =
        serde_json::from_slice(&response[separator + 4..]).map_err(|error| error.to_string())?;
    Ok((status, body))
}

/// A public repository on `contributor`'s profile, with its RID and checkout.
fn contribute_repository(contributor: &Node) -> (String, PathBuf) {
    let checkout = contributor.root.join("checkout");
    fs::create_dir(&checkout).expect("create contributor checkout");
    let environment = &contributor.environment;
    git(&["init", "-q", "-b", "master"], &checkout, environment);
    git(
        &["config", "user.name", "HTTPD Test"],
        &checkout,
        environment,
    );
    git(
        &["config", "user.email", "test@example.com"],
        &checkout,
        environment,
    );
    fs::write(checkout.join("README.md"), b"# HTTPD integration fixture\n")
        .expect("write fixture content");
    git(&["add", "README.md"], &checkout, environment);
    git(&["commit", "-qm", "initial"], &checkout, environment);
    let initialized = contributor.rad(
        &[
            "init",
            "--public",
            "--name",
            "httpd-integration",
            "--description",
            "Disposable public integration fixture",
            "--no-confirm",
        ],
        Some(&checkout),
        None,
    );
    assert_success(&initialized, "rad init");
    let rid = stdout_line(
        &contributor.rad(&["inspect", "--rid"], Some(&checkout), None),
        "rad inspect --rid",
    );
    assert!(valid_rad_id(&rid, "rad:z"), "invalid RID: {rid}");
    (rid, checkout)
}

fn head_commit(checkout: &Path) -> String {
    let output = run_command(
        Path::new("git"),
        ["rev-parse", "HEAD"],
        checkout,
        &[],
        None,
        Duration::from_secs(10),
    );
    stdout_line(&output, "git rev-parse HEAD")
}

/// The seed's native fetch of `rid` from `contributor`, as the registry runs
/// it: seed with no fetch, then sync.
fn seed_fetches(seed: &Node, contributor: &Node, rid: &str) {
    let connected = seed.rad(
        &[
            "node",
            "connect",
            &contributor.address(),
            "--timeout",
            "10s",
        ],
        None,
        None,
    );
    assert_success(&connected, "rad node connect");
    let seeded = seed.rad(&["seed", "--scope", "all", "--no-fetch", rid], None, None);
    assert_success(&seeded, "rad seed");
    let synced = seed.rad(
        &[
            "sync",
            "--fetch",
            "--seed",
            &contributor.id(),
            "--timeout",
            "20s",
            rid,
        ],
        None,
        None,
    );
    assert_success(&synced, "rad sync --fetch");
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3 and radicle-httpd 0.28.0"]
fn httpd_on_the_node_profile_serves_what_the_node_fetches() {
    let rad = require_executable("WEFORGE_RAD_BIN");
    let httpd_bin = require_executable("WEFORGE_HTTPD_BIN");
    assert_version(&rad, REQUIRED_RAD_VERSION);
    assert_version(&rad.with_file_name("radicle-node"), REQUIRED_NODE_VERSION);
    assert_version(&httpd_bin, REQUIRED_HTTPD_VERSION);
    let directory = TempDir::new();

    let mut contributor = Node::new(&directory.0, "contributor", &rad);
    let mut seed = Node::new(&directory.0, "seed", &rad);
    let (rid, checkout) = contribute_repository(&contributor);
    contributor.start();
    seed.start();
    let httpd = Httpd::start(&httpd_bin, &seed);

    // HTTPD reports the node it is part of, through the node's own socket.
    let node = httpd.wait_for_node_state("running");
    assert_eq!(node["id"], seed.id());
    let native_config = rpc(&seed.control_socket(), "config").unwrap();
    for field in ["alias", "listen", "network", "seedingPolicy"] {
        assert!(native_config.get(field).is_some(), "config lacks {field}");
        assert_eq!(
            node["config"][field], native_config[field],
            "config {field}"
        );
    }
    assert_eq!(
        httpd.get(&format!("/api/v1/repos/{rid}")).unwrap().0,
        404,
        "the seed holds nothing before it fetches"
    );

    seed_fetches(&seed, &contributor, &rid);
    let first = head_commit(&checkout);
    assert_eq!(httpd.head(&rid).as_deref(), Some(first.as_str()));
    let repository = httpd.json(&format!("/api/v1/repos/{rid}"));
    assert_eq!(repository["rid"], rid.as_str());
    assert_eq!(
        repository["visibility"],
        serde_json::json!({"type": "public"})
    );

    // An update the node fetches while HTTPD keeps running is served too.
    fs::write(checkout.join("NEWS.md"), b"Second revision\n").expect("write update");
    git(&["add", "NEWS.md"], &checkout, &contributor.environment);
    git(
        &["commit", "-qm", "update"],
        &checkout,
        &contributor.environment,
    );
    git(
        &["push", "-q", "rad", "master"],
        &checkout,
        &contributor.environment,
    );
    let second = head_commit(&checkout);
    assert_ne!(first, second);
    seed_fetches(&seed, &contributor, &rid);
    assert_eq!(httpd.head(&rid).as_deref(), Some(second.as_str()));

    // HTTPD follows the node through an outage and keeps serving storage.
    seed.stop();
    let stopped = httpd.wait_for_node_state("stopped");
    assert!(stopped["config"].is_null());
    assert_eq!(httpd.head(&rid).as_deref(), Some(second.as_str()));
    seed.start();
    let recovered = httpd.wait_for_node_state("running");
    assert_eq!(recovered["id"], seed.id());
    assert_eq!(httpd.head(&rid).as_deref(), Some(second.as_str()));
}
