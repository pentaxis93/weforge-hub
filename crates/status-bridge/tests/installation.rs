#![allow(clippy::unwrap_used)]

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::net::Shutdown;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

const SELECT: &str = "WEFORGE_SEED_TOOLS_INSTALL_TEST";
const NODE_USER: &str = "radicle-node-example";
const HTTP_USER: &str = "radicle-http-example";
const PROFILE: &str = "/srv/radicle-example";
const NATIVE_SOCKET: &str = "/srv/radicle-example/node/control.sock";
const BRIDGE_SOCKET: &str = "/run/radicle-status-example/control.sock";
const PRIVATE_KEY: &str = "/srv/radicle-example/keys/radicle";
const PUBLIC_KEY: &str = "/srv/radicle-example/keys/radicle.pub";
const CONFIG: &str = "/srv/radicle-example/config.json";
const INSTALLED_BRIDGE: &str = "/usr/local/libexec/weforge-seed/radicle-status-bridge";
const RAD: &str = "/opt/radicle/bin/rad";
const HTTP_GIT_CONFIG: &str = "/var/lib/radicle-http-example/.gitconfig";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
struct Account {
    uid: u32,
    gid: u32,
    shell: String,
}

fn read_pipe<R: Read>(mut pipe: R) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn run<I, S>(program: &Path, arguments: I, timeout: Duration) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir("/")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn installation-test command");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout_worker = thread::spawn(move || read_pipe(stdout));
    let stderr_worker = thread::spawn(move || read_pipe(stderr));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll installation-test command") {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            panic!("installation-test command timed out: {command:?}");
        }
        thread::sleep(Duration::from_millis(20));
    };
    Output {
        status,
        stdout: stdout_worker.join().unwrap().unwrap(),
        stderr: stderr_worker.join().unwrap().unwrap(),
    }
}

fn run_strings(program: &str, arguments: &[&str], timeout: Duration) -> Output {
    run(Path::new(program), arguments, timeout)
}

fn run_as_user(user: &str, program: &str, arguments: &[&str], timeout: Duration) -> Output {
    let mut command = vec!["-u", user, "--", program];
    command.extend_from_slice(arguments);
    run_strings("runuser", &command, timeout)
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn account(name: &str) -> Account {
    let output = run_strings("getent", &["passwd", name], Duration::from_secs(5));
    assert_success(&output, &format!("missing account: {name}"));
    let text = String::from_utf8(output.stdout).expect("UTF-8 passwd entry");
    let fields: Vec<_> = text.trim().split(':').collect();
    assert_eq!(fields.len(), 7, "malformed passwd entry for {name}");
    Account {
        uid: fields[2].parse().expect("numeric uid"),
        gid: fields[3].parse().expect("numeric gid"),
        shell: fields[6].to_owned(),
    }
}

fn metadata(path: &str) -> fs::Metadata {
    fs::metadata(path).unwrap_or_else(|error| panic!("missing installation path {path}: {error}"))
}

fn hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(encoded, "{byte:02x}").unwrap();
    }
    encoded
}

struct Probe(PathBuf);

impl Probe {
    fn install() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!(
            "/tmp/weforge-status-probe-{}-{serial}",
            std::process::id()
        ));
        fs::copy(env!("CARGO_BIN_EXE_status-bridge-test-probe"), &path)
            .expect("copy cross-account probe");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("make cross-account probe executable");
        Self(path)
    }

    fn as_user(&self, user: &str, arguments: &[&str], timeout: Duration) -> Output {
        let mut command = vec![
            OsString::from("-u"),
            OsString::from(user),
            OsString::from("--"),
            self.0.clone().into_os_string(),
        ];
        command.extend(arguments.iter().map(OsString::from));
        run(Path::new("runuser"), command, timeout)
    }

    fn request(&self, user: &str, socket: &str, payload: &[u8]) -> Output {
        self.as_user(
            user,
            &["unix-request", socket, &hex(payload)],
            Duration::from_secs(12),
        )
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn under(parent: &Path, prefix: &str) -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{prefix}-{}-{serial}", std::process::id()));
        fs::create_dir(&path).expect("create test directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FileRestore {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Drop for FileRestore {
    fn drop(&mut self) {
        let _ = fs::write(&self.path, &self.bytes);
    }
}

struct NodeDirectoryCleanup(&'static str);

impl Drop for NodeDirectoryCleanup {
    fn drop(&mut self) {
        let _ = run_as_user(NODE_USER, "rm", &["-rf", self.0], Duration::from_secs(10));
    }
}

fn assert_denied(output: &Output) {
    assert!(!output.status.success(), "operation unexpectedly succeeded");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .to_ascii_lowercase()
            .contains("permission denied"),
        "denial was not a permission error: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn systemctl_value(unit: &str, property: &str) -> String {
    let unit = if unit.ends_with("@.service") {
        unit.replace("@.service", "@inspect.service")
    } else {
        unit.to_owned()
    };
    let output = run_strings(
        "systemctl",
        &["show", &unit, "--property", property, "--value"],
        Duration::from_secs(20),
    );
    assert_success(&output, &format!("systemctl show {unit} {property}"));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn assert_unit_setting(unit: &str, setting: &str, expected: &str) {
    assert_eq!(
        systemctl_value(unit, setting),
        expected,
        "{unit}: {setting}"
    );
}

fn connection_count() -> u64 {
    systemctl_value("radicle-status.socket", "NConnections")
        .parse()
        .expect("numeric NConnections")
}

fn running_helpers() -> Vec<String> {
    let output = run_strings(
        "systemctl",
        &[
            "list-units",
            "radicle-status@*.service",
            "--state=running",
            "--plain",
            "--no-legend",
        ],
        Duration::from_secs(20),
    );
    assert_success(&output, "list running status helpers");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

fn wait_for(mut predicate: impl FnMut() -> bool, message: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("{message}");
}

fn assert_no_helpers() {
    wait_for(
        || connection_count() == 0 && running_helpers().is_empty(),
        "a per-connection status helper remained after completion",
        Duration::from_secs(8),
    );
}

fn assert_no_http_acl(path: &str) {
    let output = run_strings("getfacl", &["-cp", path], Duration::from_secs(10));
    assert_success(&output, "getfacl");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(&format!("user:{HTTP_USER}:")),
        "{path} grants an HTTP-account ACL"
    );
}

fn rad_as_node(arguments: &[&str], timeout: Duration) -> Output {
    let mut command = vec![
        OsString::from("-u"),
        OsString::from(NODE_USER),
        OsString::from("--"),
        OsString::from("env"),
        OsString::from("-u"),
        OsString::from("RAD_SOCKET"),
        OsString::from(format!("RAD_HOME={PROFILE}")),
        OsString::from("RAD_PASSPHRASE="),
        OsString::from("PATH=/opt/radicle/bin:/usr/bin"),
        OsString::from(RAD),
    ];
    command.extend(arguments.iter().map(OsString::from));
    run(Path::new("runuser"), command, timeout)
}

fn json_shape(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), json_shape(value)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) => Value::Array(
            items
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

fn assert_stable_config(expected: &Value, actual: &Value) {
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

fn native_request(probe: &Probe, command: &str) -> Value {
    let payload = format!("{{\"command\":\"{command}\"}}\n");
    let output = probe.request(NODE_USER, NATIVE_SOCKET, payload.as_bytes());
    assert_success(&output, "native node request");
    assert!(output.stdout.ends_with(b"\n"));
    serde_json::from_slice(&output.stdout).expect("native JSON response")
}

fn bridge_request(probe: &Probe, payload: &[u8]) -> Output {
    probe.request(HTTP_USER, BRIDGE_SOCKET, payload)
}

struct HttpResponse {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

fn decode_chunked(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::new();
    loop {
        let end = body
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| "chunk size has no terminator".to_owned())?;
        let size_text = std::str::from_utf8(&body[..end]).map_err(|error| error.to_string())?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap(), 16)
            .map_err(|error| error.to_string())?;
        body = &body[end + 2..];
        if size == 0 {
            return Ok(decoded);
        }
        if body.len() < size + 2 || &body[size..size + 2] != b"\r\n" {
            return Err("truncated HTTP chunk".to_owned());
        }
        decoded.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

fn parse_http(response: &[u8]) -> Result<HttpResponse, String> {
    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "HTTP response lacks header terminator".to_owned())?;
    let headers = String::from_utf8_lossy(&response[..separator]);
    let mut lines = headers.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| "HTTP response lacks status".to_owned())?
        .parse()
        .map_err(|error| format!("invalid HTTP status: {error}"))?;
    let mut content_type = String::new();
    let mut chunked = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-type") {
                value
                    .trim()
                    .split(';')
                    .next()
                    .unwrap()
                    .clone_into(&mut content_type);
            }
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
            {
                chunked = true;
            }
        }
    }
    let raw_body = &response[separator + 4..];
    let body = if chunked {
        decode_chunked(raw_body)?
    } else {
        raw_body.to_vec()
    };
    Ok(HttpResponse {
        status,
        content_type,
        body,
    })
}

fn http_as_http(probe: &Probe, path: &str) -> Result<HttpResponse, String> {
    let output = probe.as_user(
        HTTP_USER,
        &["http-get", "8080", path],
        Duration::from_secs(8),
    );
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    parse_http(&output.stdout)
}

fn http_json_as_http(probe: &Probe, path: &str) -> Value {
    let response = http_as_http(probe, path).unwrap_or_else(|error| panic!("HTTP {path}: {error}"));
    assert_eq!(response.status, 200, "{path}");
    assert_eq!(response.content_type, "application/json", "{path}");
    let body: Value = serde_json::from_slice(&response.body).expect("HTTP JSON body");
    assert!(body.is_object(), "{path} did not return a JSON object");
    body
}

fn wait_for_http_state(probe: &Probe, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut last = None;
    while Instant::now() < deadline {
        if let Ok(response) = http_as_http(probe, "/api/v1/node")
            && response.status == 200
            && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
        {
            if body["state"] == expected {
                return body;
            }
            last = Some(body);
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("HTTPD did not report node state {expected:?}; last response: {last:?}");
}

fn unique_name(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    format!("{prefix}-{}-{nanos:x}", std::process::id())
}

fn chown(path: &Path, account: &Account) {
    let owner = format!("{}:{}", account.uid, account.gid);
    let output = run(
        Path::new("chown"),
        [OsString::from(owner), path.as_os_str().to_owned()],
        Duration::from_secs(10),
    );
    assert_success(&output, "chown test path");
}

fn create_public_repository(probe: &Probe, node: &Account) -> (String, PathBuf, TempDir) {
    let temporary = TempDir::under(Path::new("/tmp"), "status-vm-httpd");
    chown(&temporary.0, node);
    let repository = &temporary.0;
    for arguments in [
        vec!["init", "-q", "-b", "master", repository.to_str().unwrap()],
        vec![
            "-C",
            repository.to_str().unwrap(),
            "config",
            "user.name",
            "HTTPD VM Test",
        ],
        vec![
            "-C",
            repository.to_str().unwrap(),
            "config",
            "user.email",
            "test@example.com",
        ],
    ] {
        let output = run_as_user(NODE_USER, "git", &arguments, Duration::from_secs(20));
        assert_success(&output, "create Git fixture");
    }
    let readme = repository.join("README.md");
    let written = probe.as_user(
        NODE_USER,
        &[
            "write-file",
            readme.to_str().unwrap(),
            &hex(b"# VM HTTPD fixture\n"),
        ],
        Duration::from_secs(10),
    );
    assert_success(&written, "write fixture README");
    for arguments in [
        vec!["-C", repository.to_str().unwrap(), "add", "README.md"],
        vec![
            "-C",
            repository.to_str().unwrap(),
            "commit",
            "-qm",
            "initial",
        ],
    ] {
        let output = run_as_user(NODE_USER, "git", &arguments, Duration::from_secs(20));
        assert_success(&output, "commit Git fixture");
    }
    let name = unique_name("status-vm-httpd");
    let initialized = rad_as_node(
        &[
            "init",
            "--public",
            "--name",
            &name,
            "--description",
            "Disposable VM HTTPD fixture",
            "--no-confirm",
            "--no-seed",
            repository.to_str().unwrap(),
        ],
        Duration::from_secs(30),
    );
    assert_success(&initialized, "rad init fixture");
    let inspected = rad_as_node(
        &["inspect", "--rid", repository.to_str().unwrap()],
        Duration::from_secs(30),
    );
    assert_success(&inspected, "rad inspect fixture RID");
    let rid = String::from_utf8(inspected.stdout)
        .unwrap()
        .trim()
        .to_owned();
    assert!(
        rid.strip_prefix("rad:z")
            .is_some_and(|body| !body.is_empty() && body.bytes().all(is_base58)),
        "invalid fixture RID: {rid}"
    );
    let visibility = rad_as_node(&["inspect", "--visibility", &rid], Duration::from_secs(30));
    assert_success(&visibility, "rad inspect fixture visibility");
    assert_eq!(String::from_utf8_lossy(&visibility.stdout).trim(), "public");
    let storage = Path::new(PROFILE)
        .join("storage")
        .join(rid.strip_prefix("rad:").unwrap());
    assert!(
        storage.is_dir(),
        "missing generated repository: {}",
        storage.display()
    );
    (rid, storage, temporary)
}

fn is_base58(byte: u8) -> bool {
    matches!(byte, b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z')
}

fn add_http_safe_directory(storage: &Path) -> FileRestore {
    let original_stat = metadata(HTTP_GIT_CONFIG);
    assert_eq!(original_stat.uid(), 0);
    assert_eq!(original_stat.mode() & 0o022, 0);
    let restore = FileRestore {
        path: PathBuf::from(HTTP_GIT_CONFIG),
        bytes: fs::read(HTTP_GIT_CONFIG).expect("read HTTP Git config"),
    };
    let configured = run_strings(
        "git",
        &[
            "config",
            "--file",
            HTTP_GIT_CONFIG,
            "--add",
            "safe.directory",
            storage.to_str().unwrap(),
        ],
        Duration::from_secs(10),
    );
    assert_success(&configured, "add HTTP safe.directory");
    let configured_stat = metadata(HTTP_GIT_CONFIG);
    assert_eq!(configured_stat.uid(), 0);
    assert_eq!(configured_stat.mode() & 0o022, 0);
    let values = run_strings(
        "git",
        &[
            "config",
            "--file",
            HTTP_GIT_CONFIG,
            "--get-all",
            "safe.directory",
        ],
        Duration::from_secs(10),
    );
    assert_success(&values, "read HTTP safe.directory");
    assert!(
        String::from_utf8_lossy(&values.stdout)
            .lines()
            .any(|value| value == storage.to_str().unwrap())
    );
    restore
}

fn drop_in_settings(path: &str) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read drop-in {path}: {error}"))
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
        .map(str::to_owned)
        .collect()
}

fn assert_drop_ins(unit: &str) {
    for path in systemctl_value(unit, "DropInPaths").split_whitespace() {
        assert_eq!(
            path, "/usr/lib/systemd/system/service.d/10-timeout-abort.conf",
            "systemd loaded an unreviewed drop-in for {unit}: {path}"
        );
        assert_eq!(
            drop_in_settings(path),
            ["[Service]", "TimeoutStopFailureMode=abort"]
        );
    }
}

fn release_bridge() -> PathBuf {
    std::env::var_os("WEFORGE_STATUS_BRIDGE_RELEASE_BIN").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release/radicle-status-bridge"),
        PathBuf::from,
    )
}

fn bind_fake_upstream(
    node: &Account,
    handler: impl FnOnce(UnixListener) + Send + 'static,
) -> (JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let errors = Arc::new(Mutex::new(Vec::new()));
    let worker_errors = Arc::clone(&errors);
    let node = node.clone();
    let worker = thread::spawn(move || {
        let result = (|| -> Result<(), String> {
            let listener = UnixListener::bind(NATIVE_SOCKET).map_err(|error| error.to_string())?;
            chown(Path::new(NATIVE_SOCKET), &node);
            fs::set_permissions(NATIVE_SOCKET, fs::Permissions::from_mode(0o600))
                .map_err(|error| error.to_string())?;
            ready_tx.send(()).map_err(|error| error.to_string())?;
            handler(listener);
            Ok(())
        })();
        if let Err(error) = result {
            worker_errors.lock().unwrap().push(error);
            let _ = ready_tx.send(());
        }
    });
    ready_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("fake upstream did not start");
    assert!(
        errors.lock().unwrap().is_empty(),
        "fake upstream startup failed"
    );
    (worker, errors)
}

struct RestartGuard {
    active: bool,
}

impl RestartGuard {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for RestartGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = run_strings(
                "systemctl",
                &["restart", "radicle-node.service"],
                Duration::from_secs(30),
            );
        }
    }
}

#[test]
#[ignore = "set WEFORGE_SEED_TOOLS_INSTALL_TEST=1 and run as root in a disposable systemd VM"]
#[allow(clippy::too_many_lines)]
fn documented_installation_boundary() {
    assert_eq!(
        std::env::var(SELECT).ok().as_deref(),
        Some("1"),
        "set {SELECT}=1 and run as root in a disposable systemd VM"
    );
    let uid = run_strings("id", &["-u"], Duration::from_secs(5));
    assert_success(&uid, "query effective uid");
    let uid = String::from_utf8(uid.stdout).unwrap().trim().to_owned();
    let pid_one = fs::read_to_string("/proc/1/comm").map_or_else(
        |error| format!("unreadable: {error}"),
        |value| value.trim().to_owned(),
    );
    let mut missing = Vec::new();
    if uid != "0" {
        missing.push(format!("root (effective uid is {uid})"));
    }
    if pid_one != "systemd" {
        missing.push(format!("systemd as PID 1 (found {pid_one:?})"));
    }
    assert!(
        missing.is_empty(),
        "installation test requires {}",
        missing.join(" and ")
    );

    let node = account(NODE_USER);
    let http = account(HTTP_USER);
    assert!(node.shell.ends_with("/nologin"));
    assert!(http.shell.ends_with("/nologin"));
    for path in [
        PROFILE,
        NATIVE_SOCKET,
        BRIDGE_SOCKET,
        PRIVATE_KEY,
        PUBLIC_KEY,
        CONFIG,
        INSTALLED_BRIDGE,
        RAD,
        HTTP_GIT_CONFIG,
    ] {
        metadata(path);
    }
    assert_eq!(
        fs::read(INSTALLED_BRIDGE).unwrap(),
        fs::read(release_bridge()).unwrap()
    );
    let installation = metadata("/usr/local/libexec/weforge-seed");
    let installed = metadata(INSTALLED_BRIDGE);
    assert_eq!(installation.uid(), 0);
    assert_eq!(installation.mode() & 0o022, 0);
    assert_eq!(installed.uid(), 0);
    assert_eq!(installed.mode() & 0o022, 0);
    assert_eq!(metadata("/run/radicle-status-example").uid(), 0);
    assert_eq!(
        metadata("/run/radicle-status-example").mode() & 0o777,
        0o755
    );
    assert_eq!(metadata(BRIDGE_SOCKET).mode() & 0o777, 0o600);
    assert_eq!(metadata(NATIVE_SOCKET).mode() & 0o777, 0o600);
    assert_no_http_acl(NATIVE_SOCKET);
    assert_eq!(metadata(PRIVATE_KEY).mode() & 0o777, 0o600);
    assert_eq!(metadata(NATIVE_SOCKET).uid(), node.uid);
    assert_eq!(metadata(PRIVATE_KEY).uid(), node.uid);
    assert_eq!(metadata(BRIDGE_SOCKET).uid(), http.uid);

    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/systemd");
    for name in [
        "radicle-node.service",
        "radicle-httpd.service",
        "radicle-status.socket",
        "radicle-status@.service",
    ] {
        let installed_unit = Path::new("/etc/systemd/system").join(name);
        assert_eq!(
            fs::read(&installed_unit).unwrap(),
            fs::read(examples.join(name)).unwrap(),
            "installed unit differs from example: {name}"
        );
        assert_eq!(
            systemctl_value(name, "FragmentPath"),
            installed_unit.to_str().unwrap()
        );
        assert_drop_ins(name);
    }
    for unit in [
        "radicle-node.service",
        "radicle-status.socket",
        "radicle-httpd.service",
    ] {
        assert_eq!(systemctl_value(unit, "ActiveState"), "active");
    }
    assert_unit_setting("radicle-status.socket", "Accept", "yes");
    assert_unit_setting("radicle-status.socket", "MaxConnections", "32");
    assert_unit_setting("radicle-status.socket", "SocketMode", "0600");
    assert_unit_setting("radicle-status@.service", "RuntimeMaxUSec", "5s");
    assert_unit_setting("radicle-status@.service", "TimeoutStartUSec", "5s");
    assert!(
        systemctl_value("radicle-status@.service", "InaccessiblePaths")
            .contains("/srv/radicle-example/keys")
    );
    assert!(systemctl_value("radicle-httpd.service", "InaccessiblePaths").contains(PRIVATE_KEY));
    assert!(systemctl_value("radicle-httpd.service", "ReadOnlyPaths").contains(PROFILE));
    assert_unit_setting("radicle-httpd.service", "User", HTTP_USER);
    assert_unit_setting("radicle-httpd.service", "Group", HTTP_USER);
    let environment = systemctl_value("radicle-httpd.service", "Environment");
    for setting in [
        "RAD_HOME=/srv/radicle-example",
        "RAD_SOCKET=/run/radicle-status-example/control.sock",
        "HOME=/var/lib/radicle-http-example",
        "GIT_CONFIG_GLOBAL=/var/lib/radicle-http-example/.gitconfig",
    ] {
        assert!(
            environment.contains(setting),
            "missing HTTPD environment {setting}"
        );
    }

    let probe = Probe::install();
    assert_success(
        &probe.as_user(
            NODE_USER,
            &["read-one", PRIVATE_KEY],
            Duration::from_secs(5),
        ),
        "node reads private key",
    );
    assert_denied(&probe.as_user(
        HTTP_USER,
        &["read-one", PRIVATE_KEY],
        Duration::from_secs(5),
    ));
    for readable in [PUBLIC_KEY, CONFIG] {
        assert_success(
            &probe.as_user(HTTP_USER, &["read-one", readable], Duration::from_secs(5)),
            "HTTP account read",
        );
    }
    assert_success(
        &probe.as_user(NODE_USER, &["open-write", CONFIG], Duration::from_secs(5)),
        "node opens config read-write",
    );
    assert_denied(&probe.as_user(HTTP_USER, &["open-write", CONFIG], Duration::from_secs(5)));

    let fixture_parent = "/srv/radicle-example/storage/boundary-fixture";
    let _fixture_cleanup = NodeDirectoryCleanup(fixture_parent);
    let fixture = "/srv/radicle-example/storage/boundary-fixture/readable";
    let create = probe.as_user(
        NODE_USER,
        &["create-fixture", fixture],
        Duration::from_secs(5),
    );
    assert_success(&create, "create storage ACL fixture");
    assert_eq!(metadata(fixture).mode() & 0o777, 0o640);
    let repository_read = probe.as_user(HTTP_USER, &["cat", fixture], Duration::from_secs(5));
    assert_success(&repository_read, "HTTP account reads repository storage");
    assert_eq!(repository_read.stdout, b"public\n");
    assert_success(
        &probe.as_user(NODE_USER, &["open-write", fixture], Duration::from_secs(5)),
        "node opens storage read-write",
    );
    assert_denied(&probe.as_user(HTTP_USER, &["open-write", fixture], Duration::from_secs(5)));
    let removed = run_as_user(
        NODE_USER,
        "rm",
        &["-rf", fixture_parent],
        Duration::from_secs(10),
    );
    assert_success(&removed, "remove storage ACL fixture");

    assert!(native_request(&probe, "status").is_object());
    assert_denied(&probe.as_user(
        HTTP_USER,
        &["unix-connect", NATIVE_SOCKET],
        Duration::from_secs(5),
    ));
    let bridge_status = bridge_request(&probe, b"{\"command\":\"status\"}\n");
    assert_success(&bridge_status, "bridge status request");
    assert!(
        serde_json::from_slice::<Value>(&bridge_status.stdout)
            .unwrap()
            .is_object()
    );
    let native_config = native_request(&probe, "config");
    let bridge_config = bridge_request(&probe, b"{\"command\":\"config\"}\n");
    assert_success(&bridge_config, "bridge config request");
    let bridge_config_body: Value = serde_json::from_slice(&bridge_config.stdout).unwrap();
    assert_eq!(json_shape(&bridge_config_body), json_shape(&native_config));
    assert_stable_config(&native_config, &bridge_config_body);
    let baseline_config = native_config;
    assert_no_helpers();

    let (rid, storage, _repository_guard) = create_public_repository(&probe, &node);
    let _git_config_restore = add_http_safe_directory(&storage);
    let restarted_httpd = run_strings(
        "systemctl",
        &["restart", "radicle-httpd.service"],
        Duration::from_secs(30),
    );
    assert_success(&restarted_httpd, "restart HTTPD");
    assert_unit_setting("radicle-httpd.service", "ActiveState", "active");
    let identity = rad_as_node(&["self", "--did"], Duration::from_secs(30));
    assert_success(&identity, "rad self --did");
    let node_id = String::from_utf8(identity.stdout)
        .unwrap()
        .trim()
        .trim_start_matches("did:key:")
        .to_owned();
    assert!(
        node_id
            .strip_prefix('z')
            .is_some_and(|body| !body.is_empty() && body.bytes().all(is_base58))
    );
    let running_http = wait_for_http_state(&probe, "running");
    assert_eq!(running_http["id"], node_id);
    assert!(running_http["config"].is_object());
    assert_stable_config(&baseline_config, &running_http["config"]);
    let repository_http = http_json_as_http(&probe, &format!("/api/v1/repos/{rid}"));
    assert_eq!(repository_http["rid"], rid);
    assert_eq!(
        repository_http["visibility"],
        serde_json::json!({"type": "public"})
    );

    let stopped_node = run_strings(
        "systemctl",
        &["stop", "radicle-node.service"],
        Duration::from_secs(30),
    );
    assert_success(&stopped_node, "stop node");
    let mut restart_guard = RestartGuard { active: true };
    wait_for(
        || http_as_http(&probe, "/api/v1/node").is_ok_and(|response| response.status == 500),
        "HTTPD did not answer 500 for /api/v1/node while the node was stopped",
        Duration::from_secs(8),
    );
    assert_unit_setting("radicle-httpd.service", "ActiveState", "active");
    let restarted_node = run_strings(
        "systemctl",
        &["restart", "radicle-node.service"],
        Duration::from_secs(30),
    );
    assert_success(&restarted_node, "restart node");
    restart_guard.disarm();

    assert!(native_request(&probe, "status").is_object());
    let recovered_native_config = native_request(&probe, "config");
    assert_stable_config(&baseline_config, &recovered_native_config);
    for command in ["status", "config"] {
        let payload = format!("{{\"command\":\"{command}\"}}\n");
        let recovered = bridge_request(&probe, payload.as_bytes());
        assert_success(&recovered, "recovered bridge request");
        let body: Value = serde_json::from_slice(&recovered.stdout).unwrap();
        assert!(body.is_object());
        if command == "config" {
            assert_eq!(json_shape(&body), json_shape(&recovered_native_config));
            assert_stable_config(&recovered_native_config, &body);
        }
    }
    let recovered_http = wait_for_http_state(&probe, "running");
    assert_eq!(recovered_http["id"], node_id);
    assert_stable_config(&recovered_native_config, &recovered_http["config"]);
    let recovered_repository = http_json_as_http(&probe, &format!("/api/v1/repos/{rid}"));
    assert_eq!(recovered_repository["rid"], rid);
    assert_eq!(
        recovered_repository["visibility"],
        serde_json::json!({"type": "public"})
    );
    assert_no_helpers();

    assert_denied(&probe.as_user(
        HTTP_USER,
        &["unlink", BRIDGE_SOCKET],
        Duration::from_secs(5),
    ));
    let replacement = TempDir::under(Path::new("/run"), "radicle-status-replacement");
    chown(&replacement.0, &http);
    let replacement_socket = replacement.0.join("control.sock");
    assert_denied(&probe.as_user(
        HTTP_USER,
        &[
            "replace-socket",
            replacement_socket.to_str().unwrap(),
            BRIDGE_SOCKET,
        ],
        Duration::from_secs(5),
    ));

    for payload in [
        b"{\"command\":\"shutdown\"}\n".as_slice(),
        b"{\"command\":\"seed\"}\n",
        b"not-json\n",
        &[vec![b' '; 1_025], vec![b'\n']].concat(),
        b"{\"command\":\"config\",\"extra\":true}\n",
    ] {
        let rejected = bridge_request(&probe, payload);
        assert!(rejected.stdout.is_empty(), "rejected request returned data");
        assert_eq!(native_request(&probe, "config"), baseline_config);
        assert!(native_request(&probe, "status").is_object());
        assert_no_helpers();
    }

    let mut trickle = UnixStream::connect(BRIDGE_SOCKET).expect("connect trickle client");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(8) {
        if trickle.write_all(b" ").is_err() {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    let elapsed = started.elapsed();
    assert!(elapsed > Duration::from_secs(4));
    assert!(elapsed < Duration::from_secs(7));
    drop(trickle);
    assert_no_helpers();

    let mut clients = Vec::new();
    for _ in 0..32 {
        let mut client = UnixStream::connect(BRIDGE_SOCKET).expect("connect ceiling client");
        client.write_all(b" ").unwrap();
        clients.push(client);
    }
    let keep_sending = Arc::new(AtomicBool::new(true));
    let sender_flag = Arc::clone(&keep_sending);
    let mut sender_clients: Vec<_> = clients
        .iter()
        .map(|client| client.try_clone().unwrap())
        .collect();
    let sender = thread::spawn(move || {
        while sender_flag.load(Ordering::Relaxed) {
            for client in &mut sender_clients {
                let _ = client.write_all(b" ");
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    wait_for(
        || connection_count() == 32,
        "socket never reached its 32-connection ceiling",
        Duration::from_secs(8),
    );
    wait_for(
        || running_helpers().len() == 32,
        "32 status helpers did not remain running",
        Duration::from_secs(8),
    );
    // Like the Python original, a timeout means the connection stayed open;
    // any other failure to connect, send or read means systemd refused it.
    let extra_closed = UnixStream::connect(BRIDGE_SOCKET)
        .and_then(|mut extra| {
            extra.set_read_timeout(Some(Duration::from_secs(1)))?;
            extra.write_all(b" ")?;
            extra.shutdown(Shutdown::Write)?;
            let mut byte = [0_u8; 1];
            extra.read(&mut byte)
        })
        .map_or_else(
            |error| {
                !matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                )
            },
            |read| read == 0,
        );
    assert!(
        extra_closed,
        "connection 33 was neither rejected nor closed"
    );
    assert_eq!(connection_count(), 32);
    assert_eq!(running_helpers().len(), 32);
    for client in &mut clients {
        client.set_nonblocking(true).unwrap();
        let mut byte = [0_u8; 1];
        assert_eq!(
            client.read(&mut byte).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    keep_sending.store(false, Ordering::Relaxed);
    sender.join().unwrap();
    drop(clients);
    assert_no_helpers();

    let stopped = run_strings(
        "systemctl",
        &["stop", "radicle-node.service"],
        Duration::from_secs(30),
    );
    assert_success(&stopped, "stop node for fake upstream");
    let _ = fs::remove_file(NATIVE_SOCKET);
    let mut fake_restart_guard = RestartGuard { active: true };
    let (worker, errors) = bind_fake_upstream(&node, |listener| {
        let (mut connection, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(connection.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        loop {
            if connection.write_all(b" ").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
    let mut client = UnixStream::connect(BRIDGE_SOCKET).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    client.write_all(b"{\"command\":\"status\"}\n").unwrap();
    let started = Instant::now();
    let mut sink = Vec::new();
    let _ = client.read_to_end(&mut sink);
    let elapsed = started.elapsed();
    worker.join().unwrap();
    assert!(errors.lock().unwrap().is_empty());
    assert!(elapsed > Duration::from_secs(4));
    assert!(elapsed < Duration::from_secs(7));
    assert_no_helpers();
    let _ = fs::remove_file(NATIVE_SOCKET);

    let accepted = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let accepted_worker = Arc::clone(&accepted);
    let (worker, errors) = bind_fake_upstream(&node, move |listener| {
        let (mut connection, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        BufReader::new(connection.try_clone().unwrap())
            .read_until(b'\n', &mut request)
            .unwrap();
        accepted_worker.lock().unwrap().push(request);
        connection.write_all(b"{\"status\":\"ok\"}\n").unwrap();
        drop(connection);
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((connection, _)) => {
                    let mut request = Vec::new();
                    BufReader::new(connection)
                        .read_until(b'\n', &mut request)
                        .unwrap();
                    accepted_worker.lock().unwrap().push(request);
                    return;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("second fake accept failed: {error}"),
            }
        }
    });
    let result = bridge_request(
        &probe,
        b"{\"command\":\"status\"}\n{\"command\":\"shutdown\"}\n",
    );
    assert_success(&result, "one-request bridge probe");
    assert_eq!(result.stdout, b"{\"status\":\"ok\"}\n");
    worker.join().unwrap();
    assert!(errors.lock().unwrap().is_empty());
    assert_eq!(
        *accepted.lock().unwrap(),
        [b"{\"command\": \"status\"}\n".to_vec()]
    );
    assert_no_helpers();
    let _ = fs::remove_file(NATIVE_SOCKET);
    let restarted = run_strings(
        "systemctl",
        &["restart", "radicle-node.service"],
        Duration::from_secs(30),
    );
    assert_success(&restarted, "restart node after fake upstream");
    fake_restart_guard.disarm();
    wait_for(
        || metadata_if_exists(NATIVE_SOCKET).is_some(),
        "native socket did not return after node restart",
        Duration::from_secs(8),
    );

    assert!(native_request(&probe, "status").is_object());
    assert_eq!(native_request(&probe, "config"), baseline_config);
    assert_eq!(metadata(NATIVE_SOCKET).mode() & 0o777, 0o600);
    assert_no_http_acl(NATIVE_SOCKET);
    assert_denied(&probe.as_user(
        HTTP_USER,
        &["unix-connect", NATIVE_SOCKET],
        Duration::from_secs(5),
    ));
    assert_unit_setting("radicle-httpd.service", "ActiveState", "active");
}

fn metadata_if_exists(path: &str) -> Option<fs::Metadata> {
    fs::metadata(path).ok()
}
