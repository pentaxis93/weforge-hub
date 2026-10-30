#![allow(clippy::unwrap_used)]

//! The built `weforge` against this workspace's own `registry` program
//! (`registry serve` and `registry work`), with disposable Radicle 1.10.3
//! nodes on loopback. The creator's node never listens: the only connection
//! between the creator and the seed is the one the CLI dials.
//!
//! Run it with `cargo xtask registry-native`, which builds the `registry`
//! binary from this tree and names it in `WEFORGE_REGISTRY_BIN`. It also needs
//! `WEFORGE_RAD_BIN` (the `rad` 1.10.3 executable, with `radicle-node` and
//! `git-remote-rad` beside it), `WEFORGE_RAD_ARTIFACT_BIN` (the `rad-artifact`
//! 0.20.0 executable, with `rad-artifact-node` beside it), `git` and
//! `ssh-keygen`.

mod support;
use support::pty;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use radicle::node::{Handle as _, Link};
use serde_json::{Value, json};

/// Every `weforge` run is killed past this bound; it exceeds the CLI's own
/// three-minute seed budget so the CLI's report, not the guard, ends a run.
const RUN_LIMIT: Duration = Duration::from_secs(240);
/// How long the relay keeps a withheld response's connection open.
const WITHHOLD: Duration = Duration::from_secs(8);
/// Bound on waiting for the registry's audit lines to reach the reader.
const AUDIT_WAIT: Duration = Duration::from_secs(30);
/// Settle period after the audit marker arrives; see `Site::audit`.
const AUDIT_SETTLE: Duration = Duration::from_millis(250);

/// The Explorer origin the production registry links status to. Nothing
/// here requests it; the CLI only shows the link.
const EXPLORER: &str = "https://weforge.build";

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

struct Tools {
    radicle: PathBuf,
    artifact: PathBuf,
    registry: PathBuf,
}

impl Tools {
    fn rad(&self) -> PathBuf {
        self.radicle.join("rad")
    }
}

/// The directory of the executable `program` that `variable` names. The
/// programs released with it are found beside it.
fn prerequisite(variable: &str, program: &str) -> PathBuf {
    let value = std::env::var_os(variable).unwrap_or_else(|| {
        panic!(
            "missing prerequisite: set {variable} (see docs/testing.md, \"Initialization against the registry\")"
        )
    });
    let path = PathBuf::from(value);
    assert!(
        path.is_absolute()
            && path.is_file()
            && path.file_name().is_some_and(|name| name == program),
        "missing prerequisite: {variable} must be the absolute path of the {program} executable, not {}",
        path.display()
    );
    path.parent()
        .expect("an absolute file path has a parent")
        .to_owned()
}

/// The `registry` binary that `cargo xtask registry-native` built from this
/// tree, named in `WEFORGE_REGISTRY_BIN`. That command lets Cargo decide
/// whether the executable matches this tree, so the suite never tests one
/// left from another tree.
fn registry_binary() -> PathBuf {
    let Some(path) = std::env::var_os("WEFORGE_REGISTRY_BIN") else {
        panic!(
            "missing prerequisite: run this suite with cargo xtask registry-native, which builds the registry from this tree and sets WEFORGE_REGISTRY_BIN (see docs/testing.md, \"Initialization against the registry\")"
        );
    };
    let path = PathBuf::from(path);
    assert!(
        path.is_absolute() && path.is_file(),
        "missing prerequisite: WEFORGE_REGISTRY_BIN must name the registry executable, not {}",
        path.display()
    );
    path
}

/// The guard every case starts with.
fn tools() -> Tools {
    let registry = registry_binary();
    let radicle = prerequisite("WEFORGE_RAD_BIN", "rad");
    let artifact = prerequisite("WEFORGE_RAD_ARTIFACT_BIN", "rad-artifact");
    for (directory, binary) in [
        (&radicle, "rad"),
        (&radicle, "radicle-node"),
        (&radicle, "git-remote-rad"),
        (&artifact, "rad-artifact"),
        (&artifact, "rad-artifact-node"),
    ] {
        assert!(
            directory.join(binary).is_file(),
            "missing prerequisite: {binary} in {}",
            directory.display()
        );
    }
    let version = Command::new(radicle.join("rad"))
        .arg("--version")
        .env_clear()
        .env("HOME", "/nonexistent")
        .output()
        .expect("run rad --version");
    let version = String::from_utf8_lossy(&version.stdout);
    assert!(
        version.starts_with("rad 1.10.3 (7e1cb406"),
        "missing prerequisite: Radicle 1.10.3 (7e1cb406), found {}",
        version.trim()
    );
    let artifact_version = Command::new(artifact.join("rad-artifact"))
        .arg("--version")
        .env_clear()
        .env("HOME", "/nonexistent")
        .output()
        .expect("run rad-artifact --version");
    let artifact_version = String::from_utf8_lossy(&artifact_version.stdout);
    assert!(
        artifact_version.contains("radicle-artifact 0.20.0"),
        "missing prerequisite: radicle-artifact 0.20.0, found {}",
        artifact_version.trim()
    );
    for program in ["git", "ssh-keygen"] {
        test_fixture::system_program(program);
    }
    Tools {
        radicle,
        artifact,
        registry,
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("reserve a loopback port")
        .port()
}

fn search_path(tools: &Tools, scratch: &Path) -> std::ffi::OsString {
    std::env::join_paths(
        [tools.radicle.clone(), tools.artifact.clone()]
            .into_iter()
            .chain(test_fixture::system_dirs(scratch)),
    )
    .expect("tool directories join as a PATH")
}

fn lines_from(stream: impl Read + Send + 'static) -> Arc<Mutex<Vec<String>>> {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            sink.lock().unwrap().push(line);
        }
    });
    lines
}

fn stop(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_child(child),
        rustix::process::Signal::TERM,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn tail(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

/// A Radicle profile with its own `HOME`, authenticated offline.
struct Profile {
    home: PathBuf,
    rad_home: PathBuf,
    nid: String,
}

struct Registry {
    child: Child,
    address: SocketAddr,
    stderr: Arc<Mutex<Vec<String>>>,
}

struct Worker {
    child: Child,
    stdout: Arc<Mutex<Vec<String>>>,
}

/// The result of one `weforge` invocation.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|_| panic!("one JSON object: {self}"))
    }

    fn expect(&self, code: i32, status: &str) -> Value {
        let value = self.json();
        assert_eq!(
            (self.code, value["status"].as_str()),
            (code, Some(status)),
            "{self}"
        );
        value
    }
}

impl std::fmt::Display for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exit {}\nstdout: {}\nstderr: {}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// The seed side (node, ledger, registry, worker) and the creator's profile,
/// all under one short root that is removed on drop, with every process
/// stopped, including when a case panics.
struct Site {
    tools: Tools,
    root: PathBuf,
    seed: Profile,
    seed_port: u16,
    seed_node: Option<Child>,
    ledger: PathBuf,
    registry: Option<Registry>,
    worker: Option<Worker>,
    creator: Profile,
    relays: Vec<Relay>,
    runs: AtomicU64,
    markers: AtomicU64,
}

impl Site {
    fn new() -> Self {
        let mut site = Self::without_worker();
        site.start_worker();
        site
    }

    /// Everything but the worker, so accepted adds stay pending.
    fn without_worker() -> Self {
        let tools = tools();
        let serial = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/wf-{}-{serial}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).expect("remove a stale native root");
        }
        fs::create_dir_all(root.join("log")).expect("create the native root");
        let seed_home = root.join("s");
        let mut site = Self {
            seed: Profile {
                home: seed_home.clone(),
                rad_home: seed_home,
                nid: String::new(),
            },
            creator: Profile {
                home: root.join("c"),
                rad_home: root.join("c/.radicle"),
                nid: String::new(),
            },
            tools,
            ledger: root.join("l/ledger.sqlite3"),
            root,
            seed_port: free_port(),
            seed_node: None,
            registry: None,
            worker: None,
            relays: Vec::new(),
            runs: AtomicU64::new(0),
            markers: AtomicU64::new(0),
        };
        site.seed.nid = site.authenticate(&site.seed, "seed", false);
        site.creator.nid = site.authenticate(&site.creator, "creator", true);
        site.start_seed_node();
        fs::create_dir(site.root.join("l")).expect("create the ledger directory");
        let import = site
            .registry_command(&["import"])
            .output()
            .expect("run registry import");
        assert!(import.status.success(), "registry import: {import:?}");
        site.start_registry();
        site.write_registry_config(site.registry().address.port());
        fs::create_dir(site.root.join("w")).expect("create the creator's work directory");
        site
    }

    fn rad(&self, profile: &Profile) -> Command {
        let mut command = Command::new(self.tools.rad());
        command
            .env_clear()
            .env("HOME", &profile.home)
            .env("RAD_HOME", &profile.rad_home)
            .env("RAD_PASSPHRASE", "")
            .env("PATH", search_path(&self.tools, &self.root))
            .stdin(Stdio::null());
        command
    }

    /// `rad auth` with an empty passphrase, then the offline configuration:
    /// no preferred seeds, no connections, static peers and, for a client
    /// profile, no listening socket. Returns the NID.
    fn authenticate(&self, profile: &Profile, alias: &str, client: bool) -> String {
        fs::create_dir_all(&profile.home).expect("create profile home");
        let mut auth = self
            .rad(profile)
            .args(["auth", "--alias", alias, "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run rad auth");
        auth.stdin.take().unwrap().write_all(b"\n").unwrap();
        let auth = auth.wait_with_output().expect("wait for rad auth");
        assert!(auth.status.success(), "rad auth {alias}: {auth:?}");
        let path = profile.rad_home.join("config.json");
        let mut config: Value =
            serde_json::from_slice(&fs::read(&path).expect("read Radicle config"))
                .expect("parse Radicle config");
        config["preferredSeeds"] = json!([]);
        config["node"]["connect"] = json!([]);
        config["node"]["peers"] = json!({"type": "static"});
        if client {
            config["node"]["listen"] = json!([]);
        }
        fs::write(&path, serde_json::to_vec_pretty(&config).unwrap())
            .expect("write Radicle config");
        let nid = self
            .rad(profile)
            .args(["self", "--nid"])
            .output()
            .expect("run rad self");
        assert!(nid.status.success(), "rad self --nid: {nid:?}");
        String::from_utf8(nid.stdout).unwrap().trim().to_owned()
    }

    fn start_seed_node(&mut self) {
        let socket = self.seed.rad_home.join("node/control.sock");
        let log = fs::File::create(self.root.join("log/seed-node.log")).unwrap();
        let child = Command::new(self.tools.radicle.join("radicle-node"))
            .args(["--listen", &format!("127.0.0.1:{}", self.seed_port)])
            // Debug level logs every outbound attempt ("Connecting to …").
            .args(["--log-level", "debug"])
            .env_clear()
            .env("HOME", &self.seed.home)
            .env("RAD_HOME", &self.seed.rad_home)
            .env("RAD_PASSPHRASE", "")
            .env("PATH", search_path(&self.tools, &self.root))
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start the seed node");
        self.seed_node = Some(child);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !socket.exists() {
            if let Some(status) = self.seed_node.as_mut().unwrap().try_wait().unwrap() {
                panic!(
                    "seed node exited {status}: {}",
                    tail(&self.root.join("log/seed-node.log"))
                );
            }
            assert!(Instant::now() < deadline, "seed node did not become ready");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// `registry --ledger <ledger> --rad-home <seed> <arguments>`.
    fn registry_command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.tools.registry);
        command
            .arg("--ledger")
            .arg(&self.ledger)
            .arg("--rad-home")
            .arg(&self.seed.rad_home)
            .args(arguments)
            .env_clear()
            .env("HOME", &self.seed.home)
            .env("PATH", search_path(&self.tools, &self.root))
            .stdin(Stdio::null());
        command
    }

    fn start_registry(&mut self) {
        let mut child = self
            .registry_command(&[
                "serve",
                "--listen",
                "127.0.0.1:0",
                "--public-host",
                "127.0.0.1",
                "--explorer-url",
                EXPLORER,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start registry serve");
        let stderr = lines_from(child.stderr.take().unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        let first = loop {
            if let Some(line) = stderr.lock().unwrap().first().cloned() {
                break line;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("registry serve exited {status}");
            }
            assert!(Instant::now() < deadline, "registry serve did not start");
            thread::sleep(Duration::from_millis(20));
        };
        let line: Value = serde_json::from_str(&first).expect("registry startup JSON");
        assert_eq!(line["event"], "registry-listening", "{first}");
        let address = line["address"]
            .as_str()
            .and_then(|address| address.parse().ok())
            .expect("registry address");
        self.registry = Some(Registry {
            child,
            address,
            stderr,
        });
    }

    fn registry(&self) -> &Registry {
        self.registry.as_ref().expect("registry running")
    }

    fn start_worker(&mut self) {
        assert!(self.worker.is_none(), "worker already running");
        let rad = self.tools.rad();
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("log/worker.log"))
            .unwrap();
        let mut child = self
            .registry_command(&["--rad", rad.to_str().unwrap(), "work", "--timeout", "60"])
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .expect("start registry work");
        let stdout = lines_from(child.stdout.take().unwrap());
        self.worker = Some(Worker { child, stdout });
    }

    fn registry_config(&self) -> PathBuf {
        self.root.join("registry.json")
    }

    /// Point `weforge` at `127.0.0.1:<port>`, the registry or a relay.
    fn write_registry_config(&self, port: u16) {
        let url = format!("http://127.0.0.1:{port}/registry/v1");
        fs::write(
            self.registry_config(),
            json!({
                "version": 1,
                "url": url,
                "seed_nid": self.seed.nid,
                "seed_address": format!("127.0.0.1:{}", self.seed_port),
            })
            .to_string(),
        )
        .unwrap();
    }

    /// Refuse to run `weforge` unless its registry is a loopback endpoint.
    fn assert_loopback_registry(&self) {
        let config: Value =
            serde_json::from_slice(&fs::read(self.registry_config()).unwrap()).unwrap();
        let url = config["url"].as_str().unwrap_or_default();
        let port = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|rest| rest.strip_suffix("/registry/v1"))
            .and_then(|port| port.parse::<u16>().ok());
        assert!(
            port.is_some_and(|port| port != 0),
            "registry URL is not a loopback test endpoint: {url}"
        );
    }

    fn weforge(&self, profile: &Profile, cwd: &Path, arguments: &[&str]) -> Run {
        self.assert_loopback_registry();
        let serial = self.runs.fetch_add(1, Ordering::Relaxed);
        let out = self.root.join(format!("log/weforge-{serial}.out"));
        let err = self.root.join(format!("log/weforge-{serial}.err"));
        let mut child = self
            .weforge_command(profile, cwd)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out).unwrap())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .expect("run weforge");
        let deadline = Instant::now() + RUN_LIMIT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "weforge {arguments:?} ran past {RUN_LIMIT:?}: {}",
                    tail(&err)
                );
            }
            thread::sleep(Duration::from_millis(50));
        };
        Run {
            code: status.code().expect("weforge exited normally"),
            stdout: fs::read_to_string(out).unwrap(),
            stderr: fs::read_to_string(err).unwrap(),
        }
    }

    fn weforge_command(&self, profile: &Profile, cwd: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_weforge"));
        command
            .env_clear()
            .env("HOME", &profile.home)
            .env("RAD_HOME", &profile.rad_home)
            .env("PATH", search_path(&self.tools, &self.root))
            .env("IROH_RELAYS", "127.0.0.1:9")
            .env("IROH_PKARR_URLS", "https://127.0.0.1:9/pkarr")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("WEFORGE_REGISTRY_CONFIG", self.registry_config())
            .current_dir(cwd);
        command
    }

    fn work(&self) -> PathBuf {
        self.root.join("w")
    }

    /// `weforge init <name> …` as the creator, in the work directory.
    fn init_project(&self, name: &str, extra: &[&str]) -> Run {
        self.committed(&self.work().join(name));
        let mut arguments = vec!["init", name];
        arguments.extend(SETUP_FLAGS);
        arguments.extend(extra);
        self.weforge(&self.creator, &self.work(), &arguments)
    }

    fn committed(&self, project: &Path) {
        fs::create_dir_all(project).unwrap();
        self.git(project, &["init", "-q", "-b", "main"]);
        self.git(project, &["config", "user.name", "Project Owner"]);
        self.git(project, &["config", "user.email", "owner@example.test"]);
        self.git(project, &["commit", "-q", "--allow-empty", "-m", "First"]);
    }

    fn resume(&self, report: &Value) -> Run {
        let resume = &report["resume"];
        let argv = resume["argv"].as_array().expect("resume argv");
        assert_eq!(argv[0], "weforge");
        let arguments: Vec<_> = argv
            .iter()
            .skip(1)
            .map(|arg| arg.as_str().unwrap())
            .collect();
        self.weforge(
            &self.creator,
            Path::new(resume["cwd"].as_str().unwrap()),
            &arguments,
        )
    }

    fn outsider(&self) -> Profile {
        let profile = Profile {
            home: self.root.join("o"),
            rad_home: self.root.join("o/.radicle"),
            nid: String::new(),
        };
        Profile {
            nid: self.authenticate(&profile, "outsider", true),
            ..profile
        }
    }

    fn rad_run(&self, profile: &Profile, cwd: &Path, arguments: &[&str]) {
        let output = self
            .rad(profile)
            .current_dir(cwd)
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "rad {arguments:?}: {output:?}");
    }

    fn project_rid(&self, project: &Path) -> String {
        let url = self.git(project, &["config", "--get", "remote.rad.url"]);
        format!("rad:{}", url.trim().trim_start_matches("rad://"))
    }

    /// A guarded native node for a second profile, or a creator not yet set up.
    fn client_node(&self, profile: &Profile, listen: Option<u16>) -> ClientNode {
        let mut command = Command::new(self.tools.radicle.join("radicle-node"));
        if let Some(port) = listen {
            command.args(["--listen", &format!("127.0.0.1:{port}")]);
        }
        let log = fs::File::create(self.root.join(format!("log/{}.log", profile.nid))).unwrap();
        let mut node = ClientNode {
            child: command
                .env_clear()
                .env("HOME", &profile.home)
                .env("RAD_HOME", &profile.rad_home)
                .env("RAD_PASSPHRASE", "")
                .env("PATH", search_path(&self.tools, &self.root))
                .stdin(Stdio::null())
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .unwrap(),
            artifact: self.tools.artifact.join("rad-artifact"),
            home: profile.home.clone(),
            rad_home: profile.rad_home.clone(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !profile.rad_home.join("node/control.sock").exists() {
            assert!(
                node.child.try_wait().unwrap().is_none(),
                "native client node exited"
            );
            assert!(
                Instant::now() < deadline,
                "native client node did not become ready"
            );
            thread::sleep(Duration::from_millis(50));
        }
        node
    }

    fn ready_project(&self, name: &str) -> Value {
        let ready = self.init_project(name, &[]).expect(0, "ready");
        assert_eq!(ready["status"], "ready");
        ready
    }

    fn status(&self, rid: &str) -> Value {
        let response = http(
            self.registry().address,
            "GET",
            &format!("/registry/v1/repositories/{rid}"),
        );
        assert_eq!(response.0, 200, "{}", response.1);
        serde_json::from_str(&response.1).expect("status JSON")
    }

    /// The ready report shows the repository's page on the Explorer, exactly
    /// as the registry's status links it.
    fn assert_explorer_link(&self, ready: &Value) {
        let rid = ready["rid"].as_str().expect("RID");
        let url = self.status(rid)["url"].clone();
        assert_eq!(url, format!("{EXPLORER}/nodes/127.0.0.1/{rid}"));
        let link = format!("View it at {}.", url.as_str().unwrap());
        assert!(
            ready["next_steps"]
                .as_array()
                .is_some_and(|steps| steps.iter().any(|step| step == link.as_str())),
            "{ready}"
        );
    }

    fn seed_storage(&self, rid: &str) -> PathBuf {
        self.seed
            .rad_home
            .join("storage")
            .join(rid.strip_prefix("rad:").unwrap())
    }

    fn seed_has_commit(&self, rid: &str, commit: &str) -> bool {
        Command::new("git")
            .arg("--git-dir")
            .arg(self.seed_storage(rid))
            .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .env_clear()
            .env("PATH", test_fixture::system_path(&self.root))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &self.seed.home)
            .status()
            .expect("run git cat-file")
            .success()
    }

    /// The seed node never dialled anyone: not the creator, not a public
    /// seed from the bootstrap list it records in its address book.
    fn assert_seed_never_dialled(&self) {
        let log = fs::read_to_string(self.root.join("log/seed-node.log")).unwrap();
        let dials: Vec<_> = log
            .lines()
            .filter(|line| line.contains("Connecting to"))
            .collect();
        assert!(dials.is_empty(), "the seed node dialled out: {dials:?}");
    }

    fn seed_sessions(&self) -> Vec<radicle::node::Session> {
        radicle::node::Node::new(self.seed.rad_home.join("node/control.sock"))
            .sessions()
            .expect("seed node sessions")
    }

    /// Every `registry-request` line the reader has copied so far, markers
    /// included.
    fn audit_lines(&self) -> Vec<Value> {
        self.registry()
            .stderr
            .lock()
            .unwrap()
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["event"] == "registry-request")
            .collect()
    }

    /// The audit lines of every signed request the registry handled before
    /// this call. The registry audits a request once it has handled it, and
    /// the reader copies its stderr asynchronously, so a count taken right
    /// after a command can be short. This sends a marker, a `PUT` for an
    /// invalid RID that the registry rejects before any challenge, slot or
    /// ledger access and audits with that RID. Once the reader has copied the
    /// marker's line (and a short settle period has passed, for a handler
    /// that answered before the marker but wrote after it), every earlier
    /// request's line is present. Markers are left out of the result.
    fn audit(&self) -> Vec<Value> {
        let marker = format!("marker-{}", self.markers.fetch_add(1, Ordering::Relaxed));
        let (status, body) = http(
            self.registry().address,
            "PUT",
            &format!("/registry/v1/repositories/{marker}"),
        );
        assert_eq!(status, 400, "marker request: {body}");
        let deadline = Instant::now() + AUDIT_WAIT;
        while !self.audit_lines().iter().any(|line| line["rid"] == marker) {
            assert!(
                Instant::now() < deadline,
                "the registry did not audit {marker}"
            );
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(AUDIT_SETTLE);
        self.audit_lines()
            .into_iter()
            .filter(|line| {
                !line["rid"]
                    .as_str()
                    .is_some_and(|rid| rid.starts_with("marker-"))
            })
            .collect()
    }

    /// Wait, within `AUDIT_WAIT`, until the audit satisfies `expected`, then
    /// return the settled audit, so assertions also see any extra line.
    fn audit_until(&self, what: &str, expected: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let deadline = Instant::now() + AUDIT_WAIT;
        loop {
            let audit = self.audit();
            if expected(&audit) {
                return audit;
            }
            assert!(
                Instant::now() < deadline,
                "the audit never showed {what}: {audit:?}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The settled `add` lines, including an empty result when no add ran.
    fn adds(&self) -> Vec<Value> {
        self.audit()
            .into_iter()
            .filter(|line| line["action"] == "add")
            .collect()
    }

    fn assert_unregistered(&self, rid: &str) {
        let status = self.status(rid);
        assert_eq!(
            (&status["registered"], &status["pending"]),
            (&json!(false), &Value::Null),
            "{status}"
        );
        assert!(
            !self.seed_storage(rid).exists(),
            "seed storage for {rid} remains"
        );
    }

    fn git(&self, cwd: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", test_fixture::system_path(&self.root))
            .env("HOME", &self.creator.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn print_logs(&self) {
        let mut logs = vec![
            self.root.join("log/seed-node.log"),
            self.root.join("log/worker.log"),
            self.creator.rad_home.join("node/node.log"),
        ];
        let mut runs: Vec<_> = fs::read_dir(self.root.join("log"))
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.to_string_lossy().contains("weforge-"))
            .collect();
        runs.sort();
        logs.extend(runs);
        for log in logs {
            eprintln!("--- {} ---\n{}", log.display(), tail(&log));
        }
        if let Some(registry) = &self.registry {
            eprintln!(
                "--- registry serve stderr ---\n{}",
                registry.stderr.lock().unwrap().join("\n")
            );
        }
        if let Some(worker) = &self.worker {
            eprintln!(
                "--- registry work stdout ---\n{}",
                worker.stdout.lock().unwrap().join("\n")
            );
        }
    }
}

const SETUP_FLAGS: [&str; 5] = [
    "--alias",
    "creator",
    "--no-startup",
    "--no-install",
    "--json",
];

impl Drop for Site {
    fn drop(&mut self) {
        if thread::panicking() {
            self.print_logs();
        }
        let _ = Command::new(self.tools.artifact.join("rad-artifact"))
            .args(["node", "stop"])
            .env_clear()
            .env("HOME", &self.creator.home)
            .env("RAD_HOME", &self.creator.rad_home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // The node `weforge` started for the creator.
        if self.creator.rad_home.join("node/control.sock").exists() {
            let _ = self
                .rad(&self.creator)
                .args(["node", "stop"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for relay in &mut self.relays {
            relay.stop();
        }
        if let Some(mut worker) = self.worker.take() {
            stop(&mut worker.child);
        }
        if let Some(mut registry) = self.registry.take() {
            stop(&mut registry.child);
        }
        if let Some(mut node) = self.seed_node.take() {
            stop(&mut node);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct ClientNode {
    child: Child,
    artifact: PathBuf,
    home: PathBuf,
    rad_home: PathBuf,
}

impl Drop for ClientNode {
    fn drop(&mut self) {
        let _ = Command::new(&self.artifact)
            .args(["node", "stop"])
            .env_clear()
            .env("HOME", &self.home)
            .env("RAD_HOME", &self.rad_home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        stop(&mut self.child);
    }
}

/// One bodiless request over a fresh `Connection: close` exchange: status and
/// body.
fn http(address: SocketAddr, method: &str, target: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).expect("connect to the registry");
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .unwrap();
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the registry response");
    let (head, body) = response.split_once("\r\n\r\n").expect("HTTP response");
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("HTTP status");
    (status, body.to_owned())
}

/// Read one HTTP/1.1 message (head and `Content-Length` body); `None` at a
/// clean end of stream.
fn read_message(stream: &mut impl BufRead) -> Option<(String, Vec<u8>)> {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).ok()? == 0 {
            return None;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| {
            value.trim().parse().expect("Content-Length")
        });
    let mut body = vec![0; length];
    stream.read_exact(&mut body).ok()?;
    Some((head, body))
}

/// A loopback relay in front of the registry. It forwards every request and
/// relays the registry's response, except that it withholds the response to
/// the first `PUT` (which the registry has handled) and keeps that client
/// connection open for `WITHHOLD` before closing it.
struct Relay {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    withheld: Arc<AtomicUsize>,
    acceptor: Option<JoinHandle<()>>,
}

impl Relay {
    fn start(upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the relay");
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let withheld = Arc::new(AtomicUsize::new(0));
        let (stop, taken) = (stopped.clone(), withheld.clone());
        let acceptor = thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((client, _)) => {
                        let taken = taken.clone();
                        thread::spawn(move || relay(client, upstream, &taken));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        Self {
            address,
            stopped,
            withheld,
            acceptor: Some(acceptor),
        }
    }

    fn withheld(&self) -> usize {
        self.withheld.load(Ordering::SeqCst)
    }

    fn stop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
    }
}

fn relay(client: TcpStream, upstream: SocketAddr, withheld: &AtomicUsize) {
    client.set_nonblocking(false).unwrap();
    let mut writer = client.try_clone().unwrap();
    let mut reader = BufReader::new(client);
    while let Some((head, body)) = read_message(&mut reader) {
        let mut registry = TcpStream::connect(upstream).expect("connect to the registry");
        registry.write_all(head.as_bytes()).unwrap();
        registry.write_all(&body).unwrap();
        let Some((response, response_body)) = read_message(&mut BufReader::new(registry)) else {
            return;
        };
        if head.starts_with("PUT ")
            && withheld
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            thread::sleep(WITHHOLD);
            return;
        }
        if writer.write_all(response.as_bytes()).is_err()
            || writer.write_all(&response_body).is_err()
        {
            return;
        }
    }
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn init_registers_over_the_creators_outbound_connection() {
    let site = Site::new();

    let ready = site.ready_project("my-project");

    site.assert_explorer_link(&ready);
    let rid = ready["rid"].as_str().expect("RID");
    let registered = site.status(rid);
    assert_eq!(
        (&registered["registered"], &registered["pending"]),
        (&json!(true), &Value::Null),
        "{registered}"
    );
    assert_eq!(site.status(rid)["registered"], true);
    let commit = site.git(&site.work().join("my-project"), &["rev-parse", "HEAD"]);
    assert!(site.seed_has_commit(rid, commit.trim()));
    let sessions = site.seed_sessions();
    let connected: Vec<_> = sessions.iter().filter(|s| s.is_connected()).collect();
    assert_eq!(connected.len(), 1, "{sessions:?}");
    assert_eq!(
        connected[0].nid.to_string(),
        site.creator.nid,
        "{sessions:?}"
    );
    assert_eq!(connected[0].link, Link::Inbound, "{sessions:?}");
    assert!(
        sessions.iter().all(|s| s.link == Link::Inbound),
        "the seed dialled out: {sessions:?}"
    );
    site.assert_seed_never_dialled();
    let adds = site.adds();
    assert_eq!(adds.len(), 1, "{adds:?}");
    assert_eq!(adds[0]["ok"], true, "{adds:?}");
    assert_eq!(adds[0]["signer_nid"], site.creator.nid.as_str(), "{adds:?}");
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn init_keeps_history_and_work_in_progress_and_registers() {
    let site = Site::new();
    let project = site.work().join("adopted");
    fs::create_dir(&project).unwrap();
    site.git(&project, &["init", "-q", "-b", "main"]);
    site.git(&project, &["config", "user.name", "Project Owner"]);
    site.git(&project, &["config", "user.email", "owner@example.test"]);
    fs::write(project.join("app.txt"), "first\n").unwrap();
    site.git(&project, &["add", "app.txt"]);
    site.git(&project, &["commit", "-qm", "First"]);
    let first = site.git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    fs::write(project.join("notes.txt"), "second\n").unwrap();
    site.git(&project, &["add", "notes.txt"]);
    site.git(&project, &["commit", "-qm", "Second"]);
    let second = site.git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    fs::write(project.join("app.txt"), "staged change\n").unwrap();
    site.git(&project, &["add", "app.txt"]);
    fs::write(project.join("notes.txt"), "unstaged change\n").unwrap();
    let original_history = site.git(&project, &["rev-list", "HEAD"]);
    let porcelain = site.git(&project, &["status", "--porcelain"]);
    let files: Vec<_> = fs::read_dir(&project)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect();
    let staged = site.git(&project, &["diff", "--cached"]);
    let unstaged = site.git(&project, &["diff"]);
    assert!(!staged.is_empty() && !unstaged.is_empty());

    let mut arguments = vec!["init"];
    arguments.extend(SETUP_FLAGS);
    let ready = site
        .weforge(&site.creator, &project, &arguments)
        .expect(0, "ready");

    site.assert_explorer_link(&ready);
    let history = site.git(&project, &["rev-list", "HEAD"]);
    assert_eq!(history, original_history);
    assert!(
        history.lines().any(|c| c == first) && history.lines().any(|c| c == second),
        "{history}"
    );
    assert_eq!(site.git(&project, &["diff", "--cached"]), staged);
    assert_eq!(site.git(&project, &["diff"]), unstaged);
    // The one addition is the declaration, untracked until a delegate
    // commits it.
    assert_eq!(
        site.git(&project, &["status", "--porcelain"]),
        format!("{porcelain}?? .weforge/\n")
    );
    assert_eq!(
        fs::read_to_string(project.join(".weforge/config.toml")).unwrap(),
        "[forge]\nseed = \"127.0.0.1\"\n"
    );
    assert!(
        ready["next_steps"].as_array().is_some_and(|steps| steps
            .iter()
            .any(|step| step == "Wrote .weforge/config.toml (seed: 127.0.0.1).")),
        "{ready}"
    );
    let after_files: Vec<_> = fs::read_dir(&project)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect();
    assert_eq!(after_files.len(), files.len());
    for (path, bytes) in files {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    let rid = ready["rid"].as_str().unwrap();
    assert_eq!(site.status(rid)["registered"], true);
    site.assert_seed_never_dialled();
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_lost_add_response_is_resumed_without_a_second_add() {
    let mut site = Site::new();
    let relay = Relay::start(site.registry().address);
    site.write_registry_config(relay.address.port());
    site.relays.push(relay);

    let lost = site.init_project("my-project", &["--timeout", "4s"]);

    let lost_report = lost.expect(1, "incomplete");
    assert_eq!(lost_report["error"]["code"], "tool-failed", "{lost}");
    assert_eq!(site.relays[0].withheld(), 1, "no PUT reached the relay");
    let ready = site.resume(&lost_report).expect(0, "ready");
    assert_eq!(ready["rid"], lost_report["rid"]);
    let adds = site.adds();
    assert_eq!(adds.len(), 1, "{adds:?}");
    assert_eq!(adds[0]["ok"], true, "{adds:?}");
    site.assert_seed_never_dialled();
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_timeout_leaves_local_work_usable_and_a_rerun_completes() {
    let mut site = Site::without_worker();

    let timed_out = site.init_project("my-project", &["--timeout", "2s"]);

    let report = timed_out.expect(1, "incomplete");
    assert_eq!(report["error"]["code"], "tool-failed", "{timed_out}");
    let project = site.work().join("my-project");
    site.git(&project, &["log", "--oneline"]);
    let inspect = site
        .rad(&site.creator)
        .args(["inspect", "--rid"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(inspect.status.success(), "rad inspect: {inspect:?}");
    assert_eq!(
        String::from_utf8_lossy(&inspect.stdout).trim(),
        report["rid"].as_str().unwrap()
    );
    site.start_worker();
    let ready = site.resume(&report).expect(0, "ready");
    assert_eq!(ready["rid"], report["rid"]);
    let adds = site.adds();
    assert_eq!(adds.len(), 1, "{adds:?}");
    site.assert_seed_never_dialled();
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn remove_confirms_by_prompt_or_yes_and_deletes_the_seed_copy() {
    let site = Site::new();
    let ready = site.ready_project("my-project");
    let rid = ready["rid"].as_str().unwrap();
    let project = site.work().join("my-project");
    let audited = site.audit().len();

    // No --json and stdin not a terminal: the missing terminal alone refuses,
    // before any prompt. The report is still JSON, because weforge renders
    // JSON whenever stdin or stdout is not a terminal.
    let refused = site.weforge(&site.creator, &project, &["remove"]);
    assert_eq!(refused.code, 2, "{refused}");
    let error = &refused.json()["error"];
    assert_eq!(error["code"], "invalid-input", "{refused}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("needs confirmation; rerun with --yes")),
        "{refused}"
    );
    assert_eq!(site.audit().len(), audited);

    let prompt = "Remove it from the seed? [y/N]";
    let terminal = |answer: &'static [u8]| {
        site.assert_loopback_registry();
        let mut command = site.weforge_command(&site.creator, &project);
        command.arg("remove");
        pty::run(command, &[(prompt, answer)], RUN_LIMIT)
    };
    let (exit, output) = terminal(b"\n");
    assert_eq!(exit, 1, "{output}");
    assert!(output.contains("Status: cancelled"), "{output}");
    assert_eq!(site.audit().len(), audited);

    let (exit, output) = terminal(b"y\n");
    assert_eq!(exit, 0, "{output}");
    assert!(output.contains("Status: removed"), "{output}");
    site.assert_unregistered(rid);

    let other = site.ready_project("other");
    let other_rid = other["rid"].as_str().unwrap();
    let removed = site.weforge(
        &site.creator,
        &site.work().join("other"),
        &["remove", "--yes", "--json"],
    );
    let report = removed.expect(0, "removed");
    assert_eq!(report["rid"], other_rid);
    site.assert_unregistered(other_rid);
    site.assert_seed_never_dialled();
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_non_delegate_cannot_remove() {
    let site = Site::new();
    let outsider = Profile {
        home: site.root.join("o"),
        rad_home: site.root.join("o/.radicle"),
        nid: String::new(),
    };
    let outsider = Profile {
        nid: site.authenticate(&outsider, "outsider", true),
        ..outsider
    };
    let ready = site.ready_project("my-project");
    let rid = ready["rid"].as_str().unwrap();

    let refused = site.weforge(
        &outsider,
        &outsider.home,
        &["remove", "--yes", rid, "--json"],
    );

    assert_eq!(refused.code, 1, "{refused}");
    let error = &refused.json()["error"];
    assert_eq!(error["code"], "public-unavailable", "{refused}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(&outsider.nid) && message.contains("delegate"),
        "{message}"
    );
    let status = site.status(rid);
    assert_eq!(status["registered"], true, "{status}");
    let audit = site.audit_until("a remove", |audit| {
        audit.iter().any(|line| line["action"] == "remove")
    });
    let last = audit.last().expect("an audit line");
    assert_eq!(last["action"], "remove", "{audit:?}");
    assert_eq!(last["error_code"], "not-delegate", "{audit:?}");
    site.assert_seed_never_dialled();
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_rerun_of_a_registered_project_is_reinitialized() {
    let site = Site::new();
    let first = site.ready_project("my-project");
    let project = site.work().join("my-project");
    let ready = site
        .weforge(&site.creator, &project, &["init", "--no-startup", "--json"])
        .expect(0, "ready");
    assert_eq!(ready["rid"], first["rid"]);
    assert_eq!(site.adds().len(), 1);
    let mut command = site.weforge_command(&site.creator, &project);
    command.args(["init", "--no-startup"]);
    let (exit, output) = pty::run(command, &[], RUN_LIMIT);
    assert_eq!(exit, 0, "{output}");
    assert!(
        output.contains("Reinitialized existing WeForge project in"),
        "{output}"
    );
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_non_delegate_cannot_register_another_identitys_repository() {
    let site = Site::new();
    let project = site.work().join("original");
    site.committed(&project);
    site.rad_run(
        &site.creator,
        &project,
        &[
            "init",
            "--public",
            "--no-confirm",
            "--name",
            "original",
            "--description",
            "",
        ],
    );
    let rid = site.project_rid(&project);
    let outsider = site.outsider();
    let port = free_port();
    let _outsider_node = site.client_node(&outsider, Some(port));
    let _creator_node = site.client_node(&site.creator, None);
    site.rad_run(
        &site.creator,
        &project,
        &[
            "node",
            "connect",
            &format!("{}@127.0.0.1:{port}", outsider.nid),
        ],
    );
    site.rad_run(
        &outsider,
        &outsider.home,
        &["seed", &rid, "--from", &site.creator.nid],
    );
    let clone = outsider.home.join("clone");
    site.rad_run(
        &outsider,
        &outsider.home,
        &[
            "clone",
            &rid,
            clone.to_str().unwrap(),
            "--seed",
            &site.creator.nid,
        ],
    );
    let refused = site.weforge(&outsider, &clone, &["init", "--no-startup", "--json"]);
    let report = refused.expect(1, "error");
    assert_eq!(report["error"]["code"], "permission-denied", "{refused}");
    assert!(site.adds().is_empty());
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_non_delegate_attaches_a_registered_repository_with_existing() {
    let site = Site::new();
    let first = site.ready_project("my-project");
    let rid = first["rid"].as_str().unwrap();
    let outsider = site.outsider();
    let _node = site.client_node(&outsider, None);
    site.rad_run(
        &outsider,
        &outsider.home,
        &[
            "node",
            "connect",
            &format!("{}@127.0.0.1:{}", site.seed.nid, site.seed_port),
        ],
    );
    site.rad_run(
        &outsider,
        &outsider.home,
        &["seed", rid, "--from", &site.seed.nid],
    );
    let clone = outsider.home.join("clone");
    site.git(
        &outsider.home,
        &[
            "clone",
            "-q",
            site.work().join("my-project").to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let ready = site
        .weforge(
            &outsider,
            &clone,
            &["init", "--existing", rid, "--no-startup", "--json"],
        )
        .expect(0, "ready");
    assert_eq!(ready["rid"], first["rid"]);
    assert_eq!(
        site.git(&clone, &["config", "--get", "remote.rad.url"])
            .trim(),
        format!("rad://{}", rid.trim_start_matches("rad:"))
    );
    assert_eq!(site.adds().len(), 1);
}

/// Reduce a completed native `rad init` to unsigned storage with and without
/// a readable identity document, each with and without the remote, and to the
/// state after repair's `rad clean`. All repairs keep the predicted RID.
#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn an_interrupted_rad_init_is_repaired_by_init() {
    for (readable, remote, cleaned) in [
        (true, true, false),
        (true, false, false),
        (true, true, true),
        (false, true, false),
        (false, false, false),
    ] {
        let site = Site::new();
        let project = site.work().join("garden");
        site.committed(&project);
        site.rad_run(
            &site.creator,
            &project,
            &[
                "init",
                "--public",
                "--no-confirm",
                "--name",
                "orchard",
                "--description",
                "",
            ],
        );
        let rid = site.project_rid(&project);
        assert_eq!(
            weforge::radicle::would_be_rid(
                "orchard",
                "",
                "main",
                &format!("did:key:{}", site.creator.nid)
            )
            .unwrap(),
            rid
        );
        if readable {
            support::remove_signed_refs(&site.creator.rad_home, &rid, &site.creator.nid);
        } else {
            support::empty_storage_directory(&site.creator.rad_home, &rid);
            assert!(matches!(
                weforge::radicle::stored_repository(&site.creator.rad_home, &rid).unwrap(),
                weforge::radicle::StorageState::Unreadable { signed: false, .. }
            ));
        }
        if cleaned {
            fs::remove_dir_all(
                site.creator
                    .rad_home
                    .join("storage")
                    .join(rid.trim_start_matches("rad:")),
            )
            .unwrap();
        }
        if !remote {
            site.git(&project, &["remote", "remove", "rad"]);
        }
        let arguments = if readable && remote && !cleaned {
            vec!["init", "--no-startup", "--json"]
        } else {
            vec![
                "init",
                "--name=orchard",
                "--description=",
                "--no-startup",
                "--json",
            ]
        };
        let ready = site
            .weforge(&site.creator, &project, &arguments)
            .expect(0, "ready");
        assert_eq!(
            ready["rid"], rid,
            "readable={readable} remote={remote} cleaned={cleaned}"
        );
        let adds = site.adds();
        assert_eq!(adds.len(), 1, "{adds:?}");
        assert_eq!(adds[0]["rid"], rid, "{adds:?}");
        assert_eq!(site.status(&rid)["registered"], true);
    }
}

#[test]
#[ignore = "run through cargo xtask registry-native; needs Radicle 1.10.3 and radicle-artifact 0.20.0"]
fn a_signed_repository_without_a_readable_document_is_left_alone() {
    let site = Site::new();
    let first = site.ready_project("my-project");
    let rid = first["rid"].as_str().unwrap();
    let project = site.work().join("my-project");
    support::remove_identity_refs(&site.creator.rad_home, rid, &site.creator.nid);
    let storage = site
        .creator
        .rad_home
        .join("storage")
        .join(rid.trim_start_matches("rad:"));
    let config = fs::read(project.join(".git/config")).unwrap();
    let refs = support::snapshot(&storage.join("refs"));
    let packed = fs::read(storage.join("packed-refs")).ok();
    let refused = site.weforge(&site.creator, &project, &["init", "--no-startup", "--json"]);
    let report = refused.expect(1, "error");
    assert_eq!(report["error"]["code"], "state-conflict", "{refused}");
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .contains("rad inspect"),
        "{refused}"
    );
    assert_eq!(fs::read(project.join(".git/config")).unwrap(), config);
    assert_eq!(support::snapshot(&storage.join("refs")), refs);
    assert_eq!(fs::read(storage.join("packed-refs")).ok(), packed);
}
