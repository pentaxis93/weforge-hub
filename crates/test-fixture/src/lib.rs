//! Test fixtures shared by the workspace's suites: disposable Radicle
//! profiles and loopback nodes, crafted identity storage, and a minimal HTTP
//! client. Nothing here is used outside tests.

#![allow(
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    reason = "test fixtures report failure by panicking"
)]

pub mod conformance;

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A short directory under `/tmp`, removed on drop. Short, because Radicle's
/// control socket path must fit a Unix socket address.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!("/tmp/wfl-native-{}-{serial}", std::process::id()));
        fs::create_dir(&path).expect("create short native directory");
        Self(path)
    }
}

impl Default for TempDir {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Create or replace the executable script at `path` with `contents`.
///
/// A short-lived `sh` writes the file, so no descriptor for it ever exists
/// in the test process. Test threads fork concurrently, and a child forked
/// while this process held the file open for writing keeps that descriptor
/// until it execs. Executing the file meanwhile fails with `ETXTBSY` ("Text
/// file busy"). Renaming a closed temporary file into place does not help,
/// because an inherited descriptor still refers to the renamed inode. The
/// writer's descriptor belongs to a child that has exited before this
/// returns, so no fork of the test process can inherit it.
pub fn write_executable(path: &Path, contents: &str) {
    let mut writer = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$1.tmp\" && chmod 755 \"$1.tmp\" && mv -f \"$1.tmp\" \"$1\"",
            "write-executable",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn executable writer");
    writer
        .stdin
        .take()
        .expect("writer stdin")
        .write_all(contents.as_bytes())
        .expect("send executable contents");
    let status = writer.wait().expect("wait for executable writer");
    assert!(status.success(), "write {}: {status}", path.display());
}

/// The programs `weforge` manages: its `RADICLE_TOOLS` other than Git and
/// OpenSSH, and its `ARTIFACT_TOOLS`. This crate cannot depend on `weforge`.
const RADICLE_PROGRAMS: [&str; 5] = [
    "rad",
    "radicle-node",
    "git-remote-rad",
    "rad-artifact",
    "rad-artifact-node",
];

/// The host's own tools, such as Git, OpenSSH and the shell utilities, with
/// no Radicle program among them: the absolute directories of the inherited
/// `PATH`, in order, each that holds a Radicle program replaced by a
/// directory under `scratch` linking to everything else it holds. Tests that
/// must not see an installed Radicle put these after their fixture
/// directories, rather than `/usr/bin` and `/bin`, which a host such as NixOS
/// does not populate.
pub fn system_dirs(scratch: &Path) -> Vec<PathBuf> {
    system_dirs_of(&std::env::var_os("PATH").unwrap_or_default(), scratch)
}

/// [`system_dirs`] as a `PATH` value.
pub fn system_path(scratch: &Path) -> OsString {
    std::env::join_paths(system_dirs(scratch)).expect("system directories join as a PATH")
}

/// The executable `name` that the inherited `PATH` finds first.
pub fn system_program(name: &str) -> PathBuf {
    assert!(
        !RADICLE_PROGRAMS.contains(&name),
        "{name} is a Radicle program, never a system tool"
    );
    program_on(&std::env::var_os("PATH").unwrap_or_default(), name)
        .unwrap_or_else(|| panic!("missing prerequisite: {name} on PATH"))
}

fn system_dirs_of(path: &OsStr, scratch: &Path) -> Vec<PathBuf> {
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .enumerate()
        .map(|(index, directory)| {
            if !RADICLE_PROGRAMS
                .iter()
                .any(|program| directory.join(program).is_file())
            {
                return directory;
            }
            let without = scratch.join("system-path").join(index.to_string());
            if !without.is_dir() {
                // Filled under a name of its own and renamed into place, so
                // a concurrent caller never sees it half made.
                let partial = scratch.join("system-path").join(format!(
                    "{index}.{}.{}",
                    std::process::id(),
                    NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
                ));
                fs::create_dir_all(&partial).expect("create a directory without Radicle");
                for entry in fs::read_dir(&directory).expect("read a PATH directory") {
                    let name = entry.expect("read a PATH entry").file_name();
                    if !RADICLE_PROGRAMS.iter().any(|program| name == *program) {
                        std::os::unix::fs::symlink(directory.join(&name), partial.join(&name))
                            .expect("link a system tool");
                    }
                }
                if fs::rename(&partial, &without).is_err() {
                    assert!(without.is_dir(), "place a directory without Radicle");
                    fs::remove_dir_all(&partial).expect("remove a duplicate directory");
                }
            }
            without
        })
        .collect()
}

fn program_on(path: &OsStr, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

pub fn rad() -> PathBuf {
    let rad = std::env::var_os("WEFORGE_RAD_BIN")
        .map(PathBuf::from)
        .expect("WEFORGE_RAD_BIN must select the pinned Radicle 1.10.3 binary");
    assert!(
        rad.is_file(),
        "Radicle binary is missing: {}",
        rad.display()
    );
    let node = rad.with_file_name("radicle-node");
    assert!(
        node.is_file(),
        "pinned sibling radicle-node is missing: {}",
        node.display()
    );
    let version = run(&rad, ["--version"], Path::new("/tmp"), None, None, true);
    assert!(
        String::from_utf8_lossy(&version.stdout).starts_with("rad 1.10.3 "),
        "unexpected Radicle version: {}",
        String::from_utf8_lossy(&version.stdout).trim()
    );
    rad
}

pub fn command(program: &Path, home: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env("RAD_HOME", home)
        .env("RAD_PASSPHRASE", "")
        .env_remove("RAD_SOCKET");
    command
}

pub fn run<I, S>(
    program: &Path,
    arguments: I,
    home: &Path,
    cwd: Option<&Path>,
    input: Option<&[u8]>,
    check: bool,
) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = command(program, home);
    command
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().expect("spawn native command");
    if let Some(input) = input {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(input)
            .expect("write native command input");
    }
    let output = child.wait_with_output().expect("wait for native command");
    if check {
        assert!(
            output.status.success(),
            "{} failed: {}{}",
            program.display(),
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
    }
    output
}

pub fn auth(rad: &Path, home: &Path, alias: &str) {
    run(
        rad,
        ["auth", "--alias", alias, "--stdin"],
        home,
        None,
        Some(b"\n"),
        true,
    );
}

pub fn nid(rad: &Path, home: &Path) -> String {
    String::from_utf8(run(rad, ["self", "--nid"], home, None, None, true).stdout)
        .expect("UTF-8 NID")
        .trim()
        .to_owned()
}

/// Create a public or private repository named `native-list` in
/// `root/<visibility>-repository`, returning its RID and first commit.
pub fn repository(rad: &Path, root: &Path, home: &Path, visibility: &str) -> (String, String) {
    named_repository(rad, root, home, visibility, "native-list")
}

pub fn named_repository(
    rad: &Path,
    root: &Path,
    home: &Path,
    visibility: &str,
    name: &str,
) -> (String, String) {
    let work = root.join(format!("{visibility}-repository"));
    fs::create_dir(&work).expect("create work repository");
    run(
        Path::new("git"),
        ["init", "-q", "-b", "master"],
        home,
        Some(&work),
        None,
        true,
    );
    run(
        Path::new("git"),
        ["config", "user.name", "Native Test"],
        home,
        Some(&work),
        None,
        true,
    );
    run(
        Path::new("git"),
        ["config", "user.email", "native@example.com"],
        home,
        Some(&work),
        None,
        true,
    );
    fs::write(work.join("README"), b"native\n").expect("write repository content");
    run(
        Path::new("git"),
        ["add", "README"],
        home,
        Some(&work),
        None,
        true,
    );
    run(
        Path::new("git"),
        ["commit", "-qm", "Initial"],
        home,
        Some(&work),
        None,
        true,
    );
    let visibility_flag = format!("--{visibility}");
    run(
        rad,
        [
            "init",
            visibility_flag.as_str(),
            "--name",
            name,
            "--no-confirm",
            "--no-seed",
        ],
        home,
        Some(&work),
        None,
        true,
    );
    let rid =
        String::from_utf8(run(rad, ["inspect", "--rid"], home, Some(&work), None, true).stdout)
            .expect("UTF-8 RID")
            .trim()
            .to_owned();
    let commit = String::from_utf8(
        run(
            Path::new("git"),
            ["rev-parse", "HEAD"],
            home,
            Some(&work),
            None,
            true,
        )
        .stdout,
    )
    .expect("UTF-8 commit")
    .trim()
    .to_owned();
    (rid, commit)
}

pub struct Node {
    child: Child,
}

impl Node {
    pub fn start(rad: &Path, home: &Path, connect: &[String]) -> (Self, u16) {
        let control_socket = home.join("node/control.sock");
        if control_socket.exists() {
            fs::remove_file(&control_socket).expect("remove stale node control socket");
        }
        let reservation = TcpListener::bind(("127.0.0.1", 0)).expect("reserve node port");
        let port = reservation.local_addr().expect("reserved address").port();
        drop(reservation);
        let config_path = home.join("config.json");
        let mut config: Value =
            serde_json::from_slice(&fs::read(&config_path).expect("read Radicle config"))
                .expect("parse Radicle config");
        config["preferredSeeds"] = json!([]);
        config["node"]["connect"] = json!(connect);
        config["node"]["peers"] = json!({"type": "static"});
        fs::write(
            &config_path,
            serde_json::to_vec(&config).expect("serialize Radicle config"),
        )
        .expect("write Radicle config");
        let child = command(&rad.with_file_name("radicle-node"), home)
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start Radicle node");
        let mut node = Self { child };
        for _ in 0..100 {
            if control_socket.exists() {
                return (node, port);
            }
            if let Some(status) = node.child.try_wait().expect("poll Radicle node") {
                let stderr = node
                    .child
                    .stderr
                    .take()
                    .map(|mut stream| {
                        let mut value = String::new();
                        std::io::Read::read_to_string(&mut stream, &mut value)
                            .expect("read node stderr");
                        value
                    })
                    .unwrap_or_default();
                panic!("Radicle node exited {status}: {stderr}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("Radicle node did not become ready");
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn connect(rad: &Path, creator: &Path, creator_nid: &str, seed: &Path) -> (Node, Node) {
    let (creator_node, port) = Node::start(rad, creator, &[]);
    let address = format!("{creator_nid}@127.0.0.1:{port}");
    let (seed_node, _) = Node::start(rad, seed, std::slice::from_ref(&address));
    run(
        rad,
        ["node", "connect", "--timeout", "10s", &address],
        seed,
        None,
        None,
        true,
    );
    (seed_node, creator_node)
}

/// Run Git without user or system configuration and return trimmed stdout.
///
/// Automatic maintenance is off: after a commit it would repack in the
/// background whenever two loose objects' IDs start with `17`, while a
/// local clone copies the loose object files.
pub fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "maintenance.auto=false"])
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "CLI")
        .env("GIT_AUTHOR_EMAIL", "cli@example.com")
        .env("GIT_COMMITTER_NAME", "CLI")
        .env("GIT_COMMITTER_EMAIL", "cli@example.com")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 git output")
        .trim()
        .to_owned()
}

/// Store an identity document naming `delegates` at `refs/rad/id` in
/// `home/storage/<rid>`, with a `main` branch in each delegate's namespace,
/// working in `root`. Returns the commit ID.
pub fn identity_storage(root: &Path, home: &Path, rid: &str, delegates: &[&str]) -> String {
    let work = root.join(format!("work-{}", rid.trim_start_matches("rad:")));
    git(
        root,
        &["init", "-q", "-b", "main", work.to_str().expect("UTF-8")],
    );
    fs::create_dir(work.join("embeds")).expect("create embeds");
    let delegates_json = delegates
        .iter()
        .map(|nid| format!("\"did:key:{nid}\""))
        .collect::<Vec<_>>()
        .join(",");
    fs::write(
        work.join("embeds/radicle.json"),
        format!(
            "{{\"delegates\":[{delegates_json}],\"payload\":{{\"xyz.radicle.project\":{{\"defaultBranch\":\"main\",\"description\":\"\",\"name\":\"cli\"}}}},\"threshold\":1}}"
        ),
    )
    .expect("write identity");
    git(&work, &["add", "."]);
    git(&work, &["commit", "-qm", "identity"]);
    let commit = git(&work, &["rev-parse", "HEAD"]);
    let storage = home.join("storage").join(rid.trim_start_matches("rad:"));
    git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().expect("UTF-8"),
            storage.to_str().expect("UTF-8"),
        ],
    );
    git(&storage, &["update-ref", "refs/rad/id", &commit]);
    for nid in delegates {
        git(
            &storage,
            &[
                "update-ref",
                &format!("refs/namespaces/{nid}/refs/heads/main"),
                &commit,
            ],
        );
    }
    commit
}

/// One HTTP/1.1 response read to the end of a `Connection: close` exchange.
pub struct HttpResponse {
    pub status: u16,
    /// Header names in lowercase, in the order received.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("JSON response body")
    }
}

/// Send one request with an empty body over a fresh loopback connection.
pub fn http(
    address: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> HttpResponse {
    let mut stream = TcpStream::connect(address).expect("connect to HTTP service");
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .expect("set read timeout");
    let mut request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: 0\r\n"
    );
    for (name, value) in headers {
        let _ = write!(request, "{name}: {value}\r\n");
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .expect("send HTTP request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read HTTP response");
    let text = String::from_utf8(response).expect("UTF-8 HTTP response");
    let (head, body) = text.split_once("\r\n\r\n").expect("HTTP header terminator");
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("HTTP status line");
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    HttpResponse {
        status,
        headers,
        body: body.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn program(directory: &Path, name: &str, mode: u32) {
        fs::create_dir_all(directory).expect("create a fixture directory");
        fs::write(directory.join(name), "").expect("write a fixture program");
        fs::set_permissions(directory.join(name), fs::Permissions::from_mode(mode))
            .expect("set a fixture program's mode");
    }

    #[test]
    fn system_dirs_keep_every_tool_but_radicle_in_the_inherited_order() {
        let temp = TempDir::new();
        let scratch = temp.0.join("scratch");
        let installed = temp.0.join("installed");
        let tools = temp.0.join("tools");
        let artifact = temp.0.join("artifact");
        program(&installed, "rad", 0o755);
        program(&installed, "git", 0o755);
        program(&tools, "git", 0o755);
        program(&tools, "ssh-keygen", 0o644);
        program(&artifact, "rad-artifact-node", 0o755);
        let absent = temp.0.join("absent");
        let path = std::env::join_paths([
            installed.as_path(),
            Path::new("relative"),
            tools.as_path(),
            artifact.as_path(),
            absent.as_path(),
        ])
        .expect("fixture directories join as a PATH");

        let dirs = system_dirs_of(&path, &scratch);
        assert_eq!(dirs.len(), 4, "{dirs:?}");
        assert!(dirs[0].starts_with(&scratch));
        assert_eq!(
            fs::read_link(dirs[0].join("git")).expect("git is linked"),
            installed.join("git")
        );
        assert!(!dirs[0].join("rad").exists());
        assert_eq!(dirs[1], tools);
        assert!(dirs[2].starts_with(&scratch));
        assert_eq!(fs::read_dir(&dirs[2]).expect("read").count(), 0);
        assert_eq!(dirs[3], absent);
        assert_eq!(
            system_dirs_of(&path, &scratch),
            dirs,
            "a second call reuses the links"
        );

        assert_eq!(program_on(&path, "git"), Some(installed.join("git")));
        assert_eq!(program_on(&path, "ssh-keygen"), None, "not executable");
        assert_eq!(program_on(&path, "cat"), None);
    }
}
