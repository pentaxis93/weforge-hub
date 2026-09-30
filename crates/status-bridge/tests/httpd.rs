#![allow(clippy::unwrap_used)]

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

const REQUIRED_RAD_VERSION: &str = "rad 1.10.3 ";
const REQUIRED_NODE_VERSION: &str = "radicle-node 1.10.3 ";
const REQUIRED_HTTPD_VERSION: &str = "radicle-httpd 0.28.0 ";
const WAIT: Duration = Duration::from_secs(10);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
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

fn shape(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), shape(value)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(array) => Value::Array(
            array
                .iter()
                .map(|item| Value::String(json_type(item).to_owned()))
                .collect(),
        ),
        other => Value::String(json_type(other).to_owned()),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn stable_config(expected: &Value, actual: &Value) {
    let expected = expected.as_object().expect("native config object");
    let actual = actual.as_object().expect("observed config object");
    for field in ["alias", "listen", "network", "seedingPolicy"] {
        assert!(expected.contains_key(field), "native config lacks {field}");
        assert_eq!(
            actual.get(field),
            expected.get(field),
            "config field {field}"
        );
    }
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

struct Fixture {
    _root_guard: TempDir,
    root: PathBuf,
    profile: PathBuf,
    native_socket: PathBuf,
    bridge_socket: PathBuf,
    rad: PathBuf,
    node_bin: PathBuf,
    httpd_bin: PathBuf,
    bridge_bin: PathBuf,
    environment: Vec<(OsString, OsString)>,
    rid: String,
    node: Option<Child>,
    httpd: Option<Child>,
    http_port: Option<u16>,
    bridge_stop: Arc<AtomicBool>,
    bridge_errors: Arc<Mutex<Vec<String>>>,
    bridge_thread: Option<JoinHandle<()>>,
    log_serial: u64,
}

impl Fixture {
    fn new(rad: PathBuf, httpd_bin: PathBuf, bridge_bin: PathBuf) -> Self {
        let root_guard = TempDir::new();
        let root = root_guard.0.clone();
        let profile = root.join("profile");
        fs::create_dir(&profile).expect("create profile");
        let native_socket = profile.join("node/control.sock");
        let bridge_socket = root.join("bridge/control.sock");
        fs::create_dir(bridge_socket.parent().unwrap()).expect("create bridge directory");
        let node_bin = rad.with_file_name("radicle-node");
        let mut environment: Vec<_> = std::env::vars_os().collect();
        environment.retain(|(name, _)| name != "RAD_SOCKET");
        environment.push((OsString::from("RAD_HOME"), profile.clone().into_os_string()));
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
        let mut fixture = Self {
            _root_guard: root_guard,
            root,
            profile,
            native_socket,
            bridge_socket,
            rad,
            node_bin,
            httpd_bin,
            bridge_bin,
            environment,
            rid: String::new(),
            node: None,
            httpd: None,
            http_port: None,
            bridge_stop: Arc::new(AtomicBool::new(false)),
            bridge_errors: Arc::new(Mutex::new(Vec::new())),
            bridge_thread: None,
            log_serial: 0,
        };
        let authenticated = fixture.rad(
            &["auth", "--alias", "httpd-integration", "--stdin"],
            None,
            Some(b"\n"),
        );
        assert_success(&authenticated, "rad auth");
        fixture.make_profile_hermetic();
        fixture.rid = fixture.make_public_repository();
        fixture
    }

    fn rad(&self, arguments: &[&str], cwd: Option<&Path>, input: Option<&[u8]>) -> Output {
        run_command(
            &self.rad,
            arguments,
            cwd.unwrap_or(&self.profile),
            &self.environment,
            input,
            Duration::from_secs(30),
        )
    }

    fn make_profile_hermetic(&self) {
        let path = self.profile.join("config.json");
        let mut config: Value =
            serde_json::from_slice(&fs::read(&path).expect("read config")).expect("parse config");
        config["preferredSeeds"] = Value::Array(Vec::new());
        config["node"]["connect"] = Value::Array(Vec::new());
        config["node"]["peers"] = serde_json::json!({"type": "static"});
        let mut bytes = serde_json::to_vec(&config).expect("serialize config");
        bytes.push(b'\n');
        fs::write(path, bytes).expect("write hermetic config");
    }

    fn git(arguments: &[&str], cwd: &Path) {
        let output = run_command(
            Path::new("git"),
            arguments,
            cwd,
            &[],
            None,
            Duration::from_secs(20),
        );
        assert_success(&output, "git fixture command");
    }

    fn make_public_repository(&self) -> String {
        let repository = self.root.join("public-repository");
        fs::create_dir(&repository).expect("create fixture repository");
        Self::git(&["init", "-q", "-b", "master"], &repository);
        Self::git(&["config", "user.name", "HTTPD Test"], &repository);
        Self::git(&["config", "user.email", "test@example.com"], &repository);
        fs::write(
            repository.join("README.md"),
            b"# HTTPD integration fixture\n",
        )
        .expect("write fixture content");
        Self::git(&["add", "README.md"], &repository);
        Self::git(&["commit", "-qm", "initial"], &repository);
        let initialized = self.rad(
            &[
                "init",
                "--public",
                "--name",
                "httpd-integration",
                "--description",
                "Disposable public integration fixture",
                "--no-confirm",
                "--no-seed",
            ],
            Some(&repository),
            None,
        );
        assert_success(&initialized, "rad init");
        let inspected = self.rad(&["inspect", "--rid"], Some(&repository), None);
        assert_success(&inspected, "rad inspect --rid");
        let rid = String::from_utf8(inspected.stdout)
            .expect("UTF-8 RID")
            .trim()
            .to_owned();
        assert!(valid_rad_id(&rid, "rad:z"), "invalid RID: {rid}");
        rid
    }

    fn next_log(&mut self, name: &str) -> (PathBuf, File) {
        self.log_serial += 1;
        let path = self.root.join(format!("{name}-{}.log", self.log_serial));
        let file = File::create(&path).expect("create process log");
        (path, file)
    }

    fn start_node(&mut self) {
        let port = reserve_port();
        let (log_path, log) = self.next_log("node");
        let mut command = Command::new(&self.node_bin);
        command
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .current_dir(&self.profile)
            .envs(self.environment.iter().cloned())
            .stdout(Stdio::from(log.try_clone().expect("clone node log")))
            .stderr(Stdio::from(log));
        self.node = Some(command.spawn().expect("start Radicle node"));
        let started = Instant::now();
        loop {
            if fs::metadata(&self.native_socket)
                .is_ok_and(|metadata| metadata.file_type().is_socket())
                && rpc(&self.native_socket, "status").is_ok()
            {
                return;
            }
            let child = self.node.as_mut().unwrap();
            if let Some(status) = child.try_wait().expect("poll Radicle node") {
                panic!(
                    "Radicle node exited {status}: {}",
                    fs::read_to_string(log_path).unwrap_or_default()
                );
            }
            assert!(
                started.elapsed() < WAIT,
                "Radicle node did not expose a working control socket"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop_node(&mut self) {
        terminate(self.node.as_mut().expect("running node"));
        self.node = None;
        let started = Instant::now();
        while self.native_socket.exists() {
            assert!(
                started.elapsed() < WAIT,
                "Radicle node left its control socket behind"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn start_bridge(&mut self) {
        let listener = UnixListener::bind(&self.bridge_socket).expect("bind bridge stand-in");
        listener
            .set_nonblocking(true)
            .expect("nonblocking bridge listener");
        let stop = Arc::clone(&self.bridge_stop);
        let errors = Arc::clone(&self.bridge_errors);
        let bridge = self.bridge_bin.clone();
        let upstream = self.native_socket.clone();
        self.bridge_thread = Some(thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let connection = match listener.accept() {
                    Ok((connection, _)) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    Err(error) => {
                        errors.lock().unwrap().push(error.to_string());
                        return;
                    }
                };
                let input = connection
                    .try_clone()
                    .expect("clone accepted bridge socket");
                let input = OwnedFd::from(input);
                let output = OwnedFd::from(connection);
                if let Err(error) = Command::new(&bridge)
                    .arg("--upstream")
                    .arg(&upstream)
                    .stdin(Stdio::from(input))
                    .stdout(Stdio::from(output))
                    .stderr(Stdio::piped())
                    .output()
                {
                    errors.lock().unwrap().push(error.to_string());
                }
            }
        }));
    }

    fn start_httpd(&mut self) {
        let port = reserve_port();
        let home = self.root.join("httpd-home");
        fs::create_dir(&home).expect("create HTTPD home");
        let (log_path, log) = self.next_log("httpd");
        let mut command = Command::new(&self.httpd_bin);
        command
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .current_dir(&self.root)
            .envs(self.environment.iter().cloned())
            .env("RAD_SOCKET", &self.bridge_socket)
            .env("HOME", home)
            .env("RUST_LOG", "warn")
            .stdout(Stdio::from(log.try_clone().expect("clone HTTPD log")))
            .stderr(Stdio::from(log));
        self.httpd = Some(command.spawn().expect("start radicle-httpd"));
        self.http_port = Some(port);
        let started = Instant::now();
        loop {
            if http_json(port, "/api/v1/node").is_ok() {
                return;
            }
            if let Some(status) = self
                .httpd
                .as_mut()
                .unwrap()
                .try_wait()
                .expect("poll radicle-httpd")
            {
                panic!(
                    "radicle-httpd exited {status}: {}",
                    fs::read_to_string(log_path).unwrap_or_default()
                );
            }
            assert!(
                started.elapsed() < WAIT,
                "radicle-httpd did not become ready on loopback"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn http_json(&self, path: &str) -> Value {
        http_json(self.http_port.expect("HTTPD port"), path)
            .unwrap_or_else(|error| panic!("HTTP request {path} failed: {error}"))
    }

    fn wait_for_node_state(&mut self, expected: &str) -> Value {
        let started = Instant::now();
        loop {
            if let Ok(response) = http_json(self.http_port.unwrap(), "/api/v1/node")
                && response["state"] == expected
            {
                return response;
            }
            assert!(
                started.elapsed() < WAIT,
                "HTTPD did not report node state {expected}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.bridge_stop.store(true, Ordering::Relaxed);
        if let Some(mut httpd) = self.httpd.take() {
            terminate(&mut httpd);
        }
        if let Some(mut node) = self.node.take() {
            terminate(&mut node);
        }
        if let Some(worker) = self.bridge_thread.take() {
            let _ = worker.join();
        }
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

fn http_json(port: u16, path: &str) -> Result<Value, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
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
        .ok_or_else(|| "HTTP response has no status".to_owned())?;
    if !status.starts_with("HTTP/1.1 200 ") && !status.starts_with("HTTP/1.0 200 ") {
        return Err(format!("unexpected HTTP status: {status}"));
    }
    if !lines.any(|line| line.eq_ignore_ascii_case("content-type: application/json")) {
        return Err(format!("response is not application/json: {headers}"));
    }
    serde_json::from_slice(&response[separator + 4..]).map_err(|error| error.to_string())
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3 and radicle-httpd 0.28.0"]
fn httpd_observes_node_repository_outage_and_recovery() {
    let rad = require_executable("WEFORGE_RAD_BIN");
    let httpd = require_executable("WEFORGE_HTTPD_BIN");
    let node = rad.with_file_name("radicle-node");
    assert_version(&rad, REQUIRED_RAD_VERSION);
    assert_version(&node, REQUIRED_NODE_VERSION);
    assert_version(&httpd, REQUIRED_HTTPD_VERSION);
    let bridge = PathBuf::from(env!("CARGO_BIN_EXE_radicle-status-bridge"));
    let mut fixture = Fixture::new(rad, httpd, bridge);

    fixture.start_node();
    fixture.start_bridge();
    fixture.start_httpd();

    assert!(rpc(&fixture.native_socket, "status").unwrap().is_object());
    assert!(rpc(&fixture.bridge_socket, "status").unwrap().is_object());
    let native_config = rpc(&fixture.native_socket, "config").unwrap();
    let bridge_config = rpc(&fixture.bridge_socket, "config").unwrap();
    assert_eq!(shape(&bridge_config), shape(&native_config));
    stable_config(&native_config, &bridge_config);

    let identity = fixture.rad(&["self", "--did"], None, None);
    assert_success(&identity, "rad self --did");
    let node_id = String::from_utf8(identity.stdout)
        .unwrap()
        .trim()
        .trim_start_matches("did:key:")
        .to_owned();
    assert!(valid_rad_id(&node_id, "z"), "invalid node ID: {node_id}");
    let http_node = fixture.http_json("/api/v1/node");
    assert_eq!(http_node["state"], "running");
    assert_eq!(http_node["id"], node_id);
    assert!(http_node["config"].is_object());
    stable_config(&native_config, &http_node["config"]);

    let repository = fixture.http_json(&format!("/api/v1/repos/{}", fixture.rid));
    assert_eq!(repository["rid"], fixture.rid);
    assert_eq!(
        repository["visibility"],
        serde_json::json!({"type": "public"})
    );

    fixture.stop_node();
    let stopped = fixture.wait_for_node_state("stopped");
    assert!(stopped["config"].is_null());

    fixture.start_node();
    let recovered = fixture.wait_for_node_state("running");
    assert!(recovered["config"].is_object());
    let recovered_native_config = rpc(&fixture.native_socket, "config").unwrap();
    stable_config(&recovered_native_config, &recovered["config"]);
    let recovered_repository = fixture.http_json(&format!("/api/v1/repos/{}", fixture.rid));
    assert_eq!(recovered_repository["rid"], fixture.rid);
    let bridge_errors = fixture.bridge_errors.lock().unwrap();
    assert!(bridge_errors.is_empty(), "bridge errors: {bridge_errors:?}");
}
