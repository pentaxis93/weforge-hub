#![allow(clippy::unwrap_used)]
//! The documented installation runs radicle-httpd as part of the node.
//!
//! This suite checks the installation in `docs/httpd.md` on a disposable
//! systemd host: systemd runs the example units as reviewed, HTTPD runs with
//! the node's `User=`, `Group=` and `RAD_HOME`, its sandbox hides the private
//! key file and keeps the profile read-only, the host keeps it out of the
//! running node's memory, and it serves a repository the node fetches from
//! another node while HTTPD is running. The node writes fetched
//! packs readable only by their owner; HTTPD reads them because it runs as the
//! node does.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const SELECT: &str = "WEFORGE_INSTALL_TEST";
const NODE_UNIT: &str = "radicle-node.service";
const HTTPD_UNIT: &str = "radicle-httpd.service";
const NODE_USER: &str = "radicle-node-example";
const PROFILE: &str = "/srv/radicle-example";
const PRIVATE_KEY: &str = "/srv/radicle-example/keys/radicle";
const CONFIG: &str = "/srv/radicle-example/config.json";
const RAD: &str = "/opt/radicle/bin/rad";
const NODE: &str = "/opt/radicle/bin/radicle-node";
const HTTPD_PORT: u16 = 8080;
const WAIT: Duration = Duration::from_secs(30);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn read_pipe<R: Read>(mut pipe: R) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn run<I, S>(program: &Path, arguments: I, environment: &[(&str, &OsStr)]) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir("/")
        .envs(environment.iter().copied())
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
        if started.elapsed() >= WAIT {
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

fn run_strings(program: &str, arguments: &[&str]) -> Output {
    run(Path::new(program), arguments, &[])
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

fn assert_refused(output: &Output, reason: &str, context: &str) {
    assert!(!output.status.success(), "{context} unexpectedly succeeded");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .to_ascii_lowercase()
            .contains(reason),
        "{context} was refused for another reason than {reason:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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

fn systemctl_value(unit: &str, property: &str) -> String {
    stdout_line(
        &run_strings(
            "systemctl",
            &["show", unit, "--property", property, "--value"],
        ),
        &format!("systemctl show {unit} {property}"),
    )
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

/// Only the distribution's reviewed timeout drop-in may change a unit.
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

/// The value of `RAD_HOME` in a unit's environment.
fn rad_home(unit: &str) -> String {
    systemctl_value(unit, "Environment")
        .split_whitespace()
        .find_map(|entry| entry.strip_prefix("RAD_HOME="))
        .unwrap_or_else(|| panic!("{unit} sets no RAD_HOME"))
        .to_owned()
}

fn rad_as_node(arguments: &[&str]) -> Output {
    let mut command = vec![
        "-u",
        NODE_USER,
        "--",
        "env",
        "-u",
        "RAD_SOCKET",
        "RAD_HOME=/srv/radicle-example",
        "RAD_PASSPHRASE=",
        "PATH=/opt/radicle/bin:/usr/bin",
        RAD,
    ];
    command.extend_from_slice(arguments);
    run_strings("runuser", &command)
}

/// Run `arguments` inside HTTPD's mount namespace, as HTTPD runs.
fn inside_httpd(pid: &str, uid: &str, gid: &str, arguments: &[&str]) -> Output {
    let mut command = vec![
        "--target", pid, "--mount", "--setuid", uid, "--setgid", gid, "--",
    ];
    command.extend_from_slice(arguments);
    run_strings("nsenter", &command)
}

fn http_get(path: &str) -> Result<(u16, Value), String> {
    let mut stream =
        TcpStream::connect(("127.0.0.1", HTTPD_PORT)).map_err(|error| error.to_string())?;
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
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("HTTP response has no status: {headers}"))?;
    let body =
        serde_json::from_slice(&response[separator + 4..]).map_err(|error| error.to_string())?;
    Ok((status, body))
}

/// The canonical head HTTPD serves for `rid`, or the response it gave instead.
fn served_head(rid: &str) -> Result<String, String> {
    match http_get(&format!("/api/v1/repos/{rid}")) {
        Ok((200, body)) => body["payloads"]["xyz.radicle.project"]["meta"]["head"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("no head in {body}")),
        Ok((status, body)) => Err(format!("HTTP {status}: {body}")),
        Err(error) => Err(error),
    }
}

/// A second node, run by the test as root, that contributes one repository.
struct Contributor {
    home: PathBuf,
    checkout: PathBuf,
    port: u16,
    child: Option<Child>,
    rid: Option<String>,
}

impl Contributor {
    fn new() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/wfi-{}-{serial}", std::process::id()));
        fs::create_dir(&root).expect("create contributor directory");
        let port = TcpListener::bind(("127.0.0.1", 0))
            .expect("reserve loopback port")
            .local_addr()
            .unwrap()
            .port();
        let contributor = Self {
            home: root.join("home"),
            checkout: root.join("checkout"),
            port,
            child: None,
            rid: None,
        };
        fs::create_dir(&contributor.home).unwrap();
        fs::create_dir(&contributor.checkout).unwrap();
        assert_success(
            &contributor.rad(&["auth", "--alias", "contributor", "--stdin"], b"\n"),
            "contributor rad auth",
        );
        let path = contributor.home.join("config.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        config["preferredSeeds"] = Value::Array(Vec::new());
        config["node"]["connect"] = Value::Array(Vec::new());
        config["node"]["peers"] = serde_json::json!({"type": "static"});
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        contributor
    }

    fn environment(&self) -> [(&'static str, &OsStr); 3] {
        [
            ("RAD_HOME", self.home.as_os_str()),
            ("RAD_PASSPHRASE", OsStr::new("")),
            ("PATH", OsStr::new("/opt/radicle/bin:/usr/bin")),
        ]
    }

    fn rad(&self, arguments: &[&str], input: &[u8]) -> Output {
        let mut child = Command::new(RAD)
            .args(arguments)
            .current_dir(&self.checkout)
            .envs(self.environment())
            .env_remove("RAD_SOCKET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn contributor rad");
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().expect("contributor rad")
    }

    fn git(&self, arguments: &[&str]) {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&self.checkout)
            .envs(self.environment())
            .output()
            .expect("run git");
        assert_success(&output, &format!("git {}", arguments.join(" ")));
    }

    fn id(&self) -> String {
        stdout_line(
            &self.rad(&["self", "--nid"], b""),
            "contributor rad self --nid",
        )
    }

    fn head(&self) -> String {
        let output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&self.checkout)
            .output()
            .unwrap();
        stdout_line(&output, "git rev-parse HEAD")
    }

    /// Commit a file, creating the public repository on the first call and
    /// pushing to it after that.
    fn commit(&mut self, name: &str) -> String {
        if self.rid.is_none() {
            self.git(&["init", "-q", "-b", "master"]);
            self.git(&["config", "user.name", "Installation Test"]);
            self.git(&["config", "user.email", "test@example.com"]);
        }
        fs::write(self.checkout.join(name), format!("{name}\n")).unwrap();
        self.git(&["add", name]);
        self.git(&["commit", "-qm", name]);
        if self.rid.is_none() {
            let initialized = self.rad(
                &[
                    "init",
                    "--public",
                    "--name",
                    "httpd-installation",
                    "--description",
                    "Disposable installation-test repository",
                    "--no-confirm",
                ],
                b"",
            );
            assert_success(&initialized, "contributor rad init");
            self.rid = Some(stdout_line(
                &self.rad(&["inspect", "--rid"], b""),
                "rad inspect",
            ));
        } else {
            self.git(&["push", "-q", "rad", "master"]);
        }
        self.head()
    }

    fn start(&mut self) {
        let mut command = Command::new(NODE);
        command
            .args(["--listen", &format!("127.0.0.1:{}", self.port)])
            .envs(self.environment())
            .env_remove("RAD_SOCKET")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        self.child = Some(command.spawn().expect("start contributor node"));
        let socket = self.home.join("node/control.sock");
        wait_for("contributor node did not start", || {
            socket.exists().then_some(())
        });
    }
}

impl Drop for Contributor {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(rid) = &self.rid {
            let _ = rad_as_node(&["unseed", rid]);
            let stored = Path::new(PROFILE)
                .join("storage")
                .join(rid.trim_start_matches("rad:"));
            let _ = fs::remove_dir_all(stored);
        }
        if let Some(root) = self.home.parent() {
            let _ = fs::remove_dir_all(root);
        }
    }
}

/// The installed node fetches the contributor's repository, as the registry
/// has it fetch: seed without fetching, then sync.
fn node_fetches(contributor: &Contributor) {
    let rid = contributor.rid.as_deref().unwrap();
    let address = format!("{}@127.0.0.1:{}", contributor.id(), contributor.port);
    assert_success(
        &rad_as_node(&["node", "connect", &address, "--timeout", "10s"]),
        "rad node connect",
    );
    assert_success(
        &rad_as_node(&["seed", "--scope", "all", "--no-fetch", rid]),
        "rad seed",
    );
    assert_success(
        &rad_as_node(&[
            "sync",
            "--fetch",
            "--seed",
            &contributor.id(),
            "--timeout",
            "20s",
            rid,
        ]),
        "rad sync --fetch",
    );
}

fn require_installation_host() {
    assert_eq!(
        std::env::var(SELECT).ok().as_deref(),
        Some("1"),
        "set {SELECT}=1 and run as root in a disposable systemd VM"
    );
    let uid = stdout_line(&run_strings("id", &["-u"]), "query effective uid");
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
}

#[test]
#[ignore = "set WEFORGE_INSTALL_TEST=1 and run as root in a disposable systemd VM"]
fn documented_installation_runs_httpd_as_part_of_the_node() {
    require_installation_host();

    // The installed units are the reviewed examples, unchanged.
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/systemd");
    for unit in [NODE_UNIT, HTTPD_UNIT] {
        let installed = Path::new("/etc/systemd/system").join(unit);
        assert_eq!(
            Path::new(&systemctl_value(unit, "FragmentPath")),
            installed,
            "systemd loads {unit} from somewhere else"
        );
        assert_eq!(
            fs::read(&installed).unwrap_or_else(|error| panic!("{unit} is not installed: {error}")),
            fs::read(examples.join(unit)).unwrap(),
            "installed {unit} differs from examples/systemd/{unit}"
        );
        assert_drop_ins(unit);
        assert_eq!(systemctl_value(unit, "ActiveState"), "active", "{unit}");
    }

    // HTTPD runs as the node runs, on the node's profile.
    for property in ["User", "Group"] {
        assert_eq!(
            systemctl_value(HTTPD_UNIT, property),
            systemctl_value(NODE_UNIT, property),
            "HTTPD must run with the node's {property}="
        );
    }
    assert_eq!(rad_home(HTTPD_UNIT), rad_home(NODE_UNIT));
    assert_eq!(rad_home(NODE_UNIT), PROFILE);

    // The sandbox keeps HTTPD read-only and away from the key file, and the
    // host keeps it out of the running node's memory. The node itself reads
    // the key file; HTTPD cannot.
    assert_success(
        &run_strings(
            "runuser",
            &["-u", NODE_USER, "--", "test", "-r", PRIVATE_KEY],
        ),
        "the node reads its key",
    );
    let pid = systemctl_value(HTTPD_UNIT, "MainPID");
    assert_ne!(pid, "0", "HTTPD has no main process");
    let uid = stdout_line(&run_strings("id", &["-u", NODE_USER]), "id -u");
    let gid = stdout_line(&run_strings("id", &["-g", NODE_USER]), "id -g");
    assert_refused(
        &inside_httpd(&pid, &uid, &gid, &["cat", PRIVATE_KEY]),
        "permission denied",
        "HTTPD reading the private key",
    );
    assert_success(
        &inside_httpd(&pid, &uid, &gid, &["cat", CONFIG]),
        "HTTPD reading the node configuration",
    );
    let probe = format!("{PROFILE}/storage/.httpd-write-probe");
    let written = inside_httpd(&pid, &uid, &gid, &["touch", &probe]);
    let _ = fs::remove_file(&probe);
    assert_refused(
        &written,
        "read-only file system",
        "HTTPD writing to storage",
    );
    let scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .expect("read kernel.yama.ptrace_scope");
    assert!(
        scope.trim().parse::<u8>().is_ok_and(|scope| scope >= 1),
        "kernel.yama.ptrace_scope is {}, not at least 1",
        scope.trim()
    );
    let node_process = systemctl_value(NODE_UNIT, "MainPID");
    assert_ne!(node_process, "0", "the node has no main process");
    let memory = format!("if=/proc/{node_process}/mem");
    assert_refused(
        &inside_httpd(&pid, &uid, &gid, &["dd", &memory, "bs=1", "count=0"]),
        "permission denied",
        "HTTPD opening the running node's memory",
    );

    // HTTPD reports the node it is part of.
    let node_id = stdout_line(&rad_as_node(&["self", "--nid"]), "rad self --nid");
    let node = wait_for("HTTPD did not report the running node", || {
        match http_get("/api/v1/node") {
            Ok((200, node)) if node["state"] == "running" => Some(node),
            _ => None,
        }
    });
    assert_eq!(node["id"], node_id.as_str());

    // HTTPD serves what the node fetches while HTTPD runs: the first fetch
    // of a repository and a later update.
    let mut contributor = Contributor::new();
    let first = contributor.commit("README.md");
    contributor.start();
    let rid = contributor.rid.clone().unwrap();
    assert_eq!(
        http_get(&format!("/api/v1/repos/{rid}")).map(|(status, _)| status),
        Ok(404),
        "the node does not hold the repository before fetching it"
    );
    node_fetches(&contributor);
    assert_eq!(served_head(&rid), Ok(first));
    let second = contributor.commit("NEWS.md");
    node_fetches(&contributor);
    assert_eq!(served_head(&rid), Ok(second));
}
