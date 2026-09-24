mod support;

use sha2::Digest;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use support::{Fixture, adoption_request, independent, request};
use weforge::{
    cli::Request,
    report::SetupError,
    scaffold,
    seed::{SeedConfig, parse_timeout},
    setup::{Boundary, run},
    state::{self, Operation, Policy, SeedBinding, SeedReceipt, SeedReceiptTarget, SeedTarget},
};

type Mutation = (&'static str, fn(&mut serde_json::Value));

fn public_request() -> Request {
    Request {
        private: Some(false),
        // These local-readiness fixtures deliberately have no service. Keep
        // their confirmation observation short; the real confirmation-loop
        // coverage below uses a controlled service instead.
        timeout: Some("1ms".into()),
        ..request()
    }
}

fn public_adoption_request(no_update_existing: bool, no_commit: bool) -> Request {
    let mut request = adoption_request();
    request.private = Some(false);
    request.no_update_existing = Some(no_update_existing);
    request.no_commit = Some(no_commit);
    request
}

fn fixture_seed() -> SeedConfig {
    SeedConfig {
        binding: SeedBinding {
            service_host: "127.0.0.1".into(),
            service_port: 8443,
            server_name: "localhost".into(),
            ca_file: "/tmp/fixture-ca.pem".into(),
            ca_hashes: vec!["00".repeat(32)],
            receiver_nid: "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj".into(),
            receiver_address: "127.0.0.1:8776".into(),
        },
    }
}

fn saved_public_adoption(
    f: &Fixture,
    no_update_existing: bool,
    no_commit: bool,
) -> (PathBuf, Operation) {
    let root = independent(f, true);
    let branch = String::from_utf8(f.git(&root, &["branch", "--show-current"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let head = String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let mut request = adoption_request();
    request.private = Some(false);
    request.no_update_existing = Some(no_update_existing);
    request.no_commit = Some(no_commit);
    let mut op = Operation::adopt(
        root.clone(),
        f.home.clone(),
        Policy::from_request(&request),
        branch,
        Some(head),
    )
    .unwrap();
    op.set_public_seed(state::PublicSeedState {
        binding: fixture_seed().binding,
        target: None,
        receipt: None,
    });
    state::private_dir(op.journal().parent().unwrap()).unwrap();
    op.save().unwrap();
    (root, op)
}

fn assert_load_rejects_without_rewrite(path: &std::path::Path, value: serde_json::Value) {
    let bytes = serde_json::to_vec_pretty(&value).unwrap();
    fs::write(path, &bytes).unwrap();
    assert_eq!(state::load(path).unwrap_err().code, "state_conflict");
    assert_eq!(fs::read(path).unwrap(), bytes);
}

fn certificate_hashes(path: &Path) -> Vec<String> {
    let der = std::process::Command::new("openssl")
        .args(["x509", "-in"])
        .arg(path)
        .args(["-outform", "DER"])
        .output()
        .unwrap();
    assert!(der.status.success());
    vec![format!("{:x}", sha2::Sha256::digest(der.stdout))]
}

fn local_receipt(f: &Fixture, target: &SeedTarget) -> SeedReceipt {
    let rid = ::radicle::identity::RepoId::from_str(&target.rid).unwrap();
    let storage = f.home.join(".radicle/storage").join(rid.canonical());
    let root = f.git(&storage, &["rev-list", "--max-parents=0", "refs/rad/id"]);
    assert!(root.status.success(), "{root:?}");
    SeedReceipt {
        schema_version: 1,
        rid: target.rid.clone(),
        target: SeedReceiptTarget {
            creator_nid: target.creator_nid.clone(),
            branch: target.branch.clone(),
            initial_commit: target.initial_commit.clone(),
        },
        receiver_nid: fixture_seed().binding.receiver_nid,
        identity_root_commit: String::from_utf8(root.stdout).unwrap().trim().to_owned(),
        identity_root_blob: format!("{}", *rid),
        identity_commit: "c".repeat(40),
        initial_tree: target.initial_tree.clone(),
        branch_tip: "d".repeat(40),
        sigrefs_commit: "e".repeat(40),
        visibility: "public".into(),
        verified_at: "2026-09-20T00:00:00Z".into(),
        native_version: "1.10.3".into(),
    }
}

fn adopted_env(f: &Fixture, root: &Path, config: &SeedConfig) -> weforge::setup::Environment {
    let mut env = f.env();
    env.cwd = root.to_owned();
    env.seed_config = Some(config.clone());
    env
}

fn assert_adopted_failure_guidance(error: &SetupError, root: &Path) {
    let report = error.report();
    assert_eq!(report.resume.as_ref().unwrap().cwd, root);
    assert_eq!(report.resume.as_ref().unwrap().argv, ["weforge", "init"]);
    assert!(!report.warnings.is_empty());

    let json: serde_json::Value =
        serde_json::from_str(&weforge::report::render(&report, true)).unwrap();
    assert_eq!(json["resume"]["cwd"], root.to_string_lossy().as_ref());
    assert_eq!(
        json["resume"]["argv"],
        serde_json::json!(["weforge", "init"])
    );
    assert_eq!(
        json["warnings"],
        serde_json::to_value(&report.warnings).unwrap()
    );
    assert!(
        !json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("weforge new")
    );

    let human = weforge::report::render(&report, false);
    assert!(human.contains("'weforge' 'init'"));
    assert!(
        report
            .warnings
            .iter()
            .all(|warning| human.contains(warning))
    );
    assert!(!human.contains("weforge new"));
}

#[test]
fn public_created_operation_records_local_readiness_but_not_remote_readiness() {
    let f = Fixture::new();
    let service = SeedService::new();
    let mut env = f.env();
    env.seed_config = Some(service.config.clone());

    let error = run(public_request(), &mut env).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    let first = f.state();
    assert_eq!(first["schema_version"], 3);
    assert_eq!(first["policy"]["private"], false);
    assert_eq!(first["public_seed"]["target"]["branch"], "refs/heads/main");
    assert_eq!(first["transitions"]["local_ready"], "complete");
    assert_eq!(first["transitions"]["seed_config"], "complete");
    let node_config = fs::read_to_string(f.home.join(".radicle/config.json")).unwrap();
    assert!(node_config.contains(&fixture_seed().binding.receiver_nid));
    assert!(first["public_seed"]["receipt"].is_null());
    assert!(first["transitions"].get("ready").is_none());
    assert_eq!(env.seed_timeout, std::time::Duration::from_millis(1));

    let target = first["public_seed"]["target"].clone();
    let op = state::load(&f.journal()).unwrap();
    let service_target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    let receipt = local_receipt(&f, &service_target);
    let service = service.start_with_response(service_target, receipt, "forbidden");
    let mut resume_env = f.env();
    resume_env.cwd = f.parent.join("my-project");
    resume_env.seed_config = Some(service.config.clone());
    let resumed = run(
        Request {
            json: true,
            timeout: Some("2s".into()),
            ..Default::default()
        },
        &mut resume_env,
    )
    .unwrap_err();
    assert_eq!(resumed.code, "tool_failed");
    assert!(resumed.message.contains("weforge new"));
    assert!(resumed.message.contains("weforge init"));
    assert_eq!(resume_env.seed_timeout, std::time::Duration::from_secs(2));
    assert_eq!(f.state()["public_seed"]["target"], target);
}

#[test]
fn public_confirmation_looks_up_before_one_accept_and_persists_first_receipt() {
    let f = Fixture::new();
    let service = SeedService::new();
    let mut initial = f.env();
    initial.seed_config = Some(service.config.clone());
    assert_eq!(
        run(public_request(), &mut initial).unwrap_err().code,
        "tool_failed"
    );

    let op = weforge::state::load(&f.journal()).unwrap();
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    let receipt = local_receipt(&f, &target);
    let expected_receipt = serde_json::to_value(&receipt).unwrap();
    let native = NativeControl::start(&f, &target);
    let service = service.start(target, receipt);

    let mut resume = f.env();
    resume.cwd = f.parent.join("my-project");
    resume.seed_config = Some(service.config.clone());
    resume.seed_timeout = Duration::from_secs(10);
    let ready = run(
        Request {
            json: true,
            timeout: Some("10s".into()),
            ..Default::default()
        },
        &mut resume,
    );
    let ready = ready.unwrap();

    assert_eq!(ready.status, "ready");
    assert_eq!(f.state()["transitions"]["ready"], "complete");
    assert_eq!(f.state()["public_seed"]["receipt"], expected_receipt);
    assert_eq!(
        service.wait_for_actions(&["get", "accept"]),
        ["get", "accept"]
    );
    assert_eq!(service.accept_count(), 1);
    assert_eq!(
        native.wait_for_commands(5),
        [
            "session",
            "connect",
            "session",
            "addInventory",
            "announceInventory"
        ]
    );
}

#[test]
fn public_confirmation_bounds_uncertain_recovery_without_replaying_accept() {
    let f = Fixture::new();
    let service = SeedService::new();
    let mut initial = f.env();
    initial.seed_config = Some(service.config.clone());
    assert_eq!(
        run(public_request(), &mut initial).unwrap_err().code,
        "tool_failed"
    );

    let op = weforge::state::load(&f.journal()).unwrap();
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    let receipt = local_receipt(&f, &target);
    let _native = NativeControl::start(&f, &target);
    let service = service.start_with_drop_and_stall(target, receipt);

    let mut resume = f.env();
    resume.cwd = f.parent.join("my-project");
    resume.seed_config = Some(service.config.clone());
    resume.seed_timeout = Duration::from_secs(20);
    let started = std::time::Instant::now();
    let error = run(
        Request {
            json: true,
            timeout: Some("1s".into()),
            ..Default::default()
        },
        &mut resume,
    )
    .unwrap_err();
    let elapsed = started.elapsed();

    assert_eq!(error.code, "tool_failed");
    assert!(
        elapsed >= Duration::from_millis(700),
        "recovery returned before its 1s deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "uncertain recovery exceeded its short deadline: {elapsed:?}"
    );
    assert_eq!(
        service.wait_for_actions(&["get", "accept", "get"]),
        ["get", "accept", "get"]
    );
    assert_eq!(service.accept_count(), 1);
    assert!(f.state()["public_seed"]["receipt"].is_null());
    assert!(f.state()["transitions"].get("seed_receipt").is_none());
}

#[test]
fn public_confirmation_retries_native_connection_lookup_first_and_preserves_later_work() {
    let f = Fixture::new();
    let service = SeedService::new();
    let mut initial = f.env();
    initial.seed_config = Some(service.config.clone());
    assert_eq!(
        run(public_request(), &mut initial).unwrap_err().code,
        "tool_failed"
    );

    let op = weforge::state::load(&f.journal()).unwrap();
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    let receipt = local_receipt(&f, &target);
    let expected_receipt = serde_json::to_value(&receipt).unwrap();
    let native = NativeControl::start_with_first_connection_failure(&f, &target);
    let service = service.start_with_native_retry(target, receipt);

    let later_work = f.parent.join("my-project/later.txt");
    fs::write(&later_work, "later user work\n").unwrap();
    assert!(
        f.git(&f.parent.join("my-project"), &["add", "later.txt"])
            .status
            .success()
    );

    let mut resume = f.env();
    resume.cwd = f.parent.join("my-project");
    resume.seed_config = Some(service.config.clone());
    resume.seed_timeout = Duration::from_secs(3);
    let started = std::time::Instant::now();
    let ready = run(
        Request {
            json: true,
            timeout: Some("3s".into()),
            ..Default::default()
        },
        &mut resume,
    )
    .unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed >= Duration::from_millis(200),
        "native retry did not wait within the bounded retry path: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "native retry exceeded the single confirmation deadline: {elapsed:?}"
    );
    assert_eq!(ready.status, "ready");
    assert_eq!(f.state()["public_seed"]["receipt"], expected_receipt);
    assert_eq!(f.state()["transitions"]["ready"], "complete");
    assert_eq!(fs::read_to_string(later_work).unwrap(), "later user work\n");
    assert!(
        String::from_utf8(
            f.git(&f.parent.join("my-project"), &["status", "--short"])
                .stdout
        )
        .unwrap()
        .contains("A  later.txt")
    );
    assert_eq!(
        service.wait_for_actions(&["get", "get", "accept"]),
        ["get", "get", "accept"]
    );
    assert_eq!(service.accept_count(), 1);
    assert_eq!(
        native.wait_for_commands(6),
        [
            "session",
            "session",
            "connect",
            "session",
            "addInventory",
            "announceInventory"
        ]
    );
}

const RECEIVER_NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

struct SeedService {
    _temp: tempfile::TempDir,
    config: SeedConfig,
    key: PathBuf,
    server_cert: PathBuf,
    listener: Option<TcpListener>,
    actions: Arc<(Mutex<Vec<String>>, Condvar)>,
    accepted: Arc<Mutex<usize>>,
    drop_accept: bool,
    stall_recovery: bool,
    repeat_not_found: bool,
    response_kind: &'static str,
    child: Option<std::process::Child>,
    worker: Option<JoinHandle<()>>,
}

impl SeedService {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let cert = temp.path().join("ca.pem");
        let server_cert = temp.path().join("server-cert.pem");
        let key = temp.path().join("key.pem");
        make_public_certificate(&cert, &server_cert, &key, temp.path());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = SeedConfig {
            binding: SeedBinding {
                service_host: "127.0.0.1".into(),
                service_port: port,
                server_name: "localhost".into(),
                ca_file: cert.clone(),
                ca_hashes: certificate_hashes(&cert),
                receiver_nid: RECEIVER_NID.into(),
                receiver_address: "127.0.0.1:8776".into(),
            },
        };
        Self {
            _temp: temp,
            config,
            key,
            server_cert,
            listener: Some(listener),
            actions: Arc::new((Mutex::new(Vec::new()), Condvar::new())),
            accepted: Arc::new(Mutex::new(0)),
            drop_accept: false,
            stall_recovery: false,
            repeat_not_found: false,
            response_kind: "normal",
            child: None,
            worker: None,
        }
    }

    fn start(mut self, target: SeedTarget, receipt: SeedReceipt) -> Self {
        self.spawn(target, receipt);
        self
    }

    fn start_with_drop_and_stall(mut self, target: SeedTarget, receipt: SeedReceipt) -> Self {
        self.drop_accept = true;
        self.stall_recovery = true;
        self.spawn(target, receipt);
        self
    }

    fn start_with_native_retry(mut self, target: SeedTarget, receipt: SeedReceipt) -> Self {
        self.repeat_not_found = true;
        self.spawn(target, receipt);
        self
    }

    fn start_with_response(
        mut self,
        target: SeedTarget,
        receipt: SeedReceipt,
        response_kind: &'static str,
    ) -> Self {
        self.response_kind = response_kind;
        self.spawn(target, receipt);
        self
    }

    fn start_untrusted(mut self, target: SeedTarget, receipt: SeedReceipt) -> Self {
        let rogue = self._temp.path().join("rogue");
        fs::create_dir(&rogue).unwrap();
        let ca = rogue.join("ca.pem");
        let cert = rogue.join("server-cert.pem");
        let key = rogue.join("key.pem");
        make_public_certificate(&ca, &cert, &key, &rogue);
        self.server_cert = cert;
        self.key = key;
        self.spawn(target, receipt);
        self
    }

    fn spawn(&mut self, target: SeedTarget, receipt: SeedReceipt) {
        drop(self.listener.take());
        let port = self.config.binding.service_port;
        let cert = self.server_cert.clone();
        let key = self.key.clone();
        let actions = Arc::clone(&self.actions);
        let accepted = Arc::clone(&self.accepted);
        let drop_accept = self.drop_accept;
        let stall_recovery = self.stall_recovery;
        let repeat_not_found = self.repeat_not_found;
        let response_kind = self.response_kind;
        let target = serde_json::to_string(&target).unwrap();
        let receipt = serde_json::to_string(&receipt).unwrap();
        let script = r#"
import base64, json, socket, ssl, sys, time
port, cert, key, target, receipt, drop_accept, stall_recovery, repeat_not_found, response_kind = sys.argv[1:]
target, receipt = json.loads(target), json.loads(receipt)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(cert, key)
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", int(port)))
server.listen(8)
gets = 0
while True:
    raw, _ = server.accept()
    conn = context.wrap_socket(raw, server_side=True)
    conn.sendall(b'{"version":1,"nonce":"0000000000000000000000000000000000000000000000000000000000000000","expires_in":15}\n')
    data = b""
    while not data.endswith(b"\n"):
        data += conn.recv(65536)
    payload = json.loads(base64.b64decode(json.loads(data)["payload"]))
    action = payload["action"]
    expected_target = {"creator_nid": target["creator_nid"], "branch": target["branch"], "initial_commit": target["initial_commit"]}
    if payload.get("version") != 1 or payload.get("rid") != target["rid"]:
        raise AssertionError(f"request binding mismatch: {payload!r}")
    if payload.get("action") == "accept":
        if payload.get("target") != expected_target:
            raise AssertionError(f"accept target mismatch: {payload!r}")
    elif "target" in payload:
        raise AssertionError(f"lookup unexpectedly carried target: {payload!r}")
    if action == "get":
        gets += 1
    if response_kind == "malformed":
        conn.sendall(b'not-json\n')
        conn.close()
        print(action, flush=True)
        continue
    if response_kind == "forbidden":
        response = {"version":1,"action":action,"rid":target["rid"],"ok":False,"record":None,"verification":"not-run","error":{"code":"forbidden","message":"not admitted"},"recovery":{"action":"correct-request","retryable":False,"after_seconds":0}}
        conn.sendall((json.dumps(response,separators=(",",":"))+"\n").encode())
        conn.close()
        print(action, flush=True)
        continue
    if response_kind == "mismatched":
        mismatched = dict(receipt)
        mismatched["initial_tree"] = "f" * 40
        response = {"version":1,"action":action,"rid":target["rid"],"ok":True,"record":{"rid":target["rid"],"receiver_nid":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","target":{"creator_nid":target["creator_nid"],"branch":target["branch"],"initial_commit":target["initial_commit"]},"accepted_at":"2026-09-20T12:00:00Z","receipt":mismatched},"verification":"not-run","error":None,"recovery":None}
        conn.sendall((json.dumps(response,separators=(",",":"))+"\n").encode())
        conn.close()
        print(action, flush=True)
        continue
    if drop_accept == "1" and action == "accept":
        conn.close()
        print(action, flush=True)
        continue
    if stall_recovery == "1" and action == "get" and gets > 1:
        print(action, flush=True)
        while True:
            time.sleep(1)
    if action == "get" and (gets == 1 or (repeat_not_found == "1" and gets == 2)):
        response = {"version":1,"action":"get","rid":target["rid"],"ok":False,"record":None,"verification":"not-run","error":{"code":"not-found","message":"missing"},"recovery":{"action":"accept","retryable":False,"after_seconds":0}}
    else:
        response = {"version":1,"action":action,"rid":target["rid"],"ok":True,"record":{"rid":target["rid"],"receiver_nid":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","target":{"creator_nid":target["creator_nid"],"branch":target["branch"],"initial_commit":target["initial_commit"]},"accepted_at":"2026-09-20T12:00:00Z","receipt":receipt},"verification":"not-run","error":None,"recovery":None}
    conn.sendall((json.dumps(response,separators=(",",":"))+"\n").encode())
    conn.close()
    print(action, flush=True)
"#;
        let mut child = std::process::Command::new("python3")
            .args([
                "-c",
                script,
                &port.to_string(),
                cert.to_str().unwrap(),
                key.to_str().unwrap(),
                &target,
                &receipt,
                if drop_accept { "1" } else { "0" },
                if stall_recovery { "1" } else { "0" },
                if repeat_not_found { "1" } else { "0" },
                response_kind,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let worker = thread::spawn(move || {
            let mut line = String::new();
            while output.read_line(&mut line).unwrap_or(0) != 0 {
                let action = line.trim().to_owned();
                let (log, wake) = &*actions;
                log.lock().unwrap().push(action.clone());
                wake.notify_all();
                if action == "accept" {
                    *accepted.lock().unwrap() += 1;
                }
                line.clear();
            }
        });
        self.child = Some(child);
        self.worker = Some(worker);
    }

    fn wait_for_actions(&self, expected: &[&str]) -> Vec<String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let (log, wake) = &*self.actions;
        let mut actions = log.lock().unwrap();
        while actions.len() < expected.len() {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!remaining.is_zero(), "timed out observing seed actions");
            let (next, timeout) = wake.wait_timeout(actions, remaining).unwrap();
            actions = next;
            assert!(!timeout.timed_out() || actions.len() >= expected.len());
        }
        let expected = expected
            .iter()
            .map(|action| (*action).to_owned())
            .collect::<Vec<_>>();
        assert_eq!(&actions[..expected.len()], expected.as_slice());
        actions.clone()
    }

    fn accept_count(&self) -> usize {
        *self.accepted.lock().unwrap()
    }
}

impl Drop for SeedService {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct NativeControl {
    path: PathBuf,
    commands: Arc<(Mutex<Vec<serde_json::Value>>, Condvar)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl NativeControl {
    fn start(f: &Fixture, target: &SeedTarget) -> Self {
        Self::start_with_options(f, target, false)
    }

    fn start_with_first_connection_failure(f: &Fixture, target: &SeedTarget) -> Self {
        Self::start_with_options(f, target, true)
    }

    fn start_with_options(f: &Fixture, target: &SeedTarget, fail_first_session: bool) -> Self {
        let profile = ::radicle::profile::Home::load(f.home.join(".radicle")).unwrap();
        let path = profile.socket_default();
        let _ = fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let commands = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let command_log = Arc::clone(&commands);
        let stop_flag = Arc::clone(&stop);
        let expected_rid = target.rid.clone();
        let fail_first_session_flag = fail_first_session;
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
                        if fail_first_session_flag && name == "session" && sessions == 0 {
                            sessions += 1;
                            continue;
                        }
                        let response = match name.as_str() {
                            "session" if sessions == 0 => {
                                sessions += 1;
                                "null".to_owned()
                            }
                            "session" if fail_first_session_flag && sessions == 1 => {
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
                                assert_eq!(command["rid"], expected_rid);
                                "{}".to_owned()
                            }
                            "announceInventory" => {
                                assert_eq!(
                                    command,
                                    serde_json::json!({"command":"announceInventory"})
                                );
                                "{}".to_owned()
                            }
                            other => panic!("unexpected native control command: {other}"),
                        };
                        stream.write_all(response.as_bytes()).unwrap();
                        stream.write_all(b"\n").unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            path,
            commands,
            stop,
            worker: Some(worker),
        }
    }

    fn wait_for_commands(&self, expected: usize) -> Vec<String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let (log, wake) = &*self.commands;
        let mut commands = log.lock().unwrap();
        while commands.len() < expected {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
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

fn make_public_certificate(ca: &Path, cert: &Path, key: &Path, dir: &Path) {
    let ca_key = dir.join("ca-key.pem");
    let csr = dir.join("server.csr");
    let extensions = dir.join("extensions.txt");
    fs::write(
        &extensions,
        "subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-subj",
                "/CN=WeForge test CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout",
            ])
            .arg(&ca_key)
            .args(["-out"])
            .arg(ca)
            .args(["-days", "1"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        std::process::Command::new("openssl")
            .args([
                "req",
                "-new",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-subj",
                "/CN=localhost",
                "-keyout"
            ])
            .arg(key)
            .args(["-out"])
            .arg(&csr)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        std::process::Command::new("openssl")
            .args(["x509", "-req", "-in"])
            .arg(&csr)
            .args(["-CA"])
            .arg(ca)
            .args(["-CAkey"])
            .arg(&ca_key)
            .args(["-CAcreateserial", "-out"])
            .arg(cert)
            .args(["-days", "1", "-extfile"])
            .arg(extensions)
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn timeout_accepts_units_and_rejects_invalid_values() {
    assert_eq!(parse_timeout("180s").unwrap().as_secs(), 180);
    assert_eq!(parse_timeout("10m").unwrap().as_secs(), 600);
    assert_eq!(parse_timeout("1h").unwrap().as_secs(), 3600);
    assert_eq!(parse_timeout("250ms").unwrap().as_millis(), 250);
    for value in ["0s", "-1s", "1", "1.5s", "1d", "999999999999999999999h"] {
        assert_eq!(
            parse_timeout(value).unwrap_err().code,
            "invalid_input",
            "{value}"
        );
    }
}

#[test]
fn private_creation_ignores_seed_configuration() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config_path = Some(f.home.join("missing-seed.json"));
    let ready = run(request(), &mut env).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(f.state()["schema_version"], 1);
    assert!(f.state().get("public_seed").is_none());
}

#[test]
fn public_resume_rejects_a_changed_binding_without_rewriting_the_journal() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let before = fs::read(f.journal()).unwrap();
    let mut changed = fixture_seed();
    changed.binding.service_port += 1;
    let mut resume_env = f.env();
    resume_env.cwd = f.parent.join("my-project");
    resume_env.seed_config = Some(changed);
    let error = run(
        Request {
            json: true,
            ..Default::default()
        },
        &mut resume_env,
    )
    .unwrap_err();
    assert_eq!(error.code, "choice_conflict");
    assert_eq!(fs::read(f.journal()).unwrap(), before);
}

#[test]
fn completed_public_operation_reuses_its_first_receipt_offline() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let mut op = weforge::state::load(&f.journal()).unwrap();
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    op.public_seed.as_mut().unwrap().receipt = Some(local_receipt(&f, &target));
    op.transition("seed_receipt", weforge::state::Transition::Complete)
        .unwrap();
    let mut resume = f.env();
    resume.cwd = f.parent.join("my-project");
    let ready = run(
        Request {
            json: true,
            ..Default::default()
        },
        &mut resume,
    )
    .unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(ready.visibility.as_deref(), Some("public"));
    assert!(
        ready
            .next_steps
            .iter()
            .any(|step| step.contains("historical receipt"))
    );
    assert!(f.state()["transitions"]["ready"] == "complete");
}

#[test]
fn public_journal_rejects_wrong_tree_and_identity_receipt_bindings() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let mut op = weforge::state::load(&f.journal()).unwrap();
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();

    let mut wrong_tree = local_receipt(&f, &target);
    wrong_tree.initial_tree = "f".repeat(40);
    op.public_seed.as_mut().unwrap().receipt = Some(wrong_tree);
    op.save().unwrap();
    assert_eq!(
        weforge::state::load(&f.journal()).unwrap_err().code,
        "state_conflict"
    );

    let mut wrong_identity = local_receipt(&f, &target);
    wrong_identity.identity_root_blob = "a".repeat(40);
    op.public_seed.as_mut().unwrap().receipt = Some(wrong_identity);
    op.save().unwrap();
    assert_eq!(
        weforge::state::load(&f.journal()).unwrap_err().code,
        "state_conflict"
    );
}

#[test]
fn development_seed_configuration_is_closed_and_bounded() {
    let f = Fixture::new();
    let path = f.home.join("seed.json");
    fs::write(
        &path,
        r#"{"version":1,"version":1,"service":{"host":"127.0.0.1","port":8443,"server_name":"localhost","ca_file":"/tmp/ca.pem"},"seed":{"nid":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","address":"127.0.0.1:8776"}}"#,
    )
    .unwrap();
    assert_eq!(
        SeedConfig::from_path(&path).unwrap_err().code,
        "invalid_input"
    );
    fs::write(&path, vec![b'x'; 16 * 1024 + 1]).unwrap();
    assert_eq!(
        SeedConfig::from_path(&path).unwrap_err().code,
        "invalid_input"
    );
}

#[test]
fn development_seed_configuration_rejects_non_certificate_der() {
    let f = Fixture::new();
    let ca = f.home.join("ca.pem");
    fs::write(
        &ca,
        "-----BEGIN CERTIFICATE-----\nMAE=\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let config = f.home.join("seed.json");
    fs::write(
        &config,
        format!(
            r#"{{"version":1,"service":{{"host":"127.0.0.1","port":8443,"server_name":"localhost","ca_file":"{}"}},"seed":{{"nid":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","address":"127.0.0.1:8776"}}}}"#,
            ca.display()
        ),
    )
    .unwrap();
    assert_eq!(
        SeedConfig::from_path(&config).unwrap_err().code,
        "invalid_input"
    );
}

#[test]
fn public_journal_dispatch_fails_closed_for_old_and_inconsistent_shapes() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap();

    let mutations: [Mutation; 5] = [
        ("schema-one-public", |value: &mut serde_json::Value| {
            value["schema_version"] = 1.into();
            value["policy"]["private"] = false.into();
            value.as_object_mut().unwrap().remove("public_seed");
        }),
        (
            "schema-two-public-field",
            |value: &mut serde_json::Value| {
                value["schema_version"] = 2.into();
            },
        ),
        ("unknown-schema", |value: &mut serde_json::Value| {
            value["schema_version"] = 99.into()
        }),
        ("missing-target", |value: &mut serde_json::Value| {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("local_ready");
        }),
        ("forged-binding", |value: &mut serde_json::Value| {
            value["public_seed"]["binding"]["service_port"] = 0.into()
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        fs::write(f.journal(), &bytes).unwrap();
        let error = weforge::state::load(&f.journal()).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{name}: {error}");
        assert_eq!(fs::read(f.journal()).unwrap(), bytes);
    }
    fs::write(f.journal(), serde_json::to_vec_pretty(&original).unwrap()).unwrap();
}

#[test]
fn public_incomplete_seed_transitions_require_an_immutable_target() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap();

    for transition in ["local_ready", "seed_receipt", "ready"] {
        let mut value = original.clone();
        value["transitions"][transition] = "intent".into();
        if transition != "local_ready" {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("local_ready");
        }
        value["public_seed"]
            .as_object_mut()
            .unwrap()
            .remove("target");
        let bytes = serde_json::to_vec(&value).unwrap();
        fs::write(f.journal(), &bytes).unwrap();
        let error = weforge::state::load(&f.journal()).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{transition}: {error}");
    }
}

#[test]
fn public_receipt_rejects_nested_duplicate_and_unknown_fields() {
    let f = Fixture::new();
    let mut env = f.env();
    env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap();
    let target = value["public_seed"]["target"].clone();
    value["public_seed"]["receipt"] = serde_json::json!({
        "schema_version": 1,
        "rid": value["rid"].clone(),
        "target": {
            "creator_nid": target["creator_nid"].clone(),
            "branch": target["branch"].clone(),
            "initial_commit": target["initial_commit"].clone()
        },
        "receiver_nid": fixture_seed().binding.receiver_nid,
        "identity_root_commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "identity_root_blob": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "identity_commit": "cccccccccccccccccccccccccccccccccccccccc",
        "initial_tree": "dddddddddddddddddddddddddddddddddddddddd",
        "branch_tip": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        "sigrefs_commit": "ffffffffffffffffffffffffffffffffffffffff",
        "visibility": "public",
        "verified_at": "2026-09-20T00:00:00Z",
        "native_version": "1.10.3"
    });
    let compact = String::from_utf8(serde_json::to_vec(&value).unwrap()).unwrap();
    let creator = target["creator_nid"].as_str().unwrap();
    let duplicate_marker = format!(r#""creator_nid":"{}","branch""#, creator);
    let duplicate = compact.replace(
        &duplicate_marker,
        &format!(
            r#""creator_nid":"{}","creator_nid":"{}","branch""#,
            creator, creator
        ),
    );
    assert_ne!(duplicate, compact);
    fs::write(f.journal(), duplicate).unwrap();
    assert_eq!(
        weforge::state::load(&f.journal()).unwrap_err().code,
        "state_conflict"
    );

    let initial_commit = target["initial_commit"].as_str().unwrap();
    let unknown_marker = format!(r#""initial_commit":"{}"}}"#, initial_commit);
    let unknown = compact.replace(
        &unknown_marker,
        &format!(
            r#""initial_commit":"{}","unexpected":"x"}}"#,
            initial_commit
        ),
    );
    assert_ne!(unknown, compact);
    fs::write(f.journal(), unknown).unwrap();
    assert_eq!(
        weforge::state::load(&f.journal()).unwrap_err().code,
        "state_conflict"
    );

    let duplicate_outer = compact.replace("\"receipt\":{", "\"receipt\":null,\"receipt\":{");
    assert_ne!(duplicate_outer, compact);
    fs::write(f.journal(), duplicate_outer).unwrap();
    assert_eq!(
        weforge::state::load(&f.journal()).unwrap_err().code,
        "state_conflict"
    );
}

#[test]
fn public_adoption_schema_four_selects_the_existing_scaffold_representation() {
    for (no_update_existing, no_commit) in [(false, false), (false, true), (true, false)] {
        let f = Fixture::new();
        let (root, mut op) = saved_public_adoption(&f, no_update_existing, no_commit);
        assert_eq!(op.schema_version, 4);
        assert_eq!(state::load(&op.journal()).unwrap().schema_version, 4);

        let mut env = f.env();
        env.cwd = root;
        scaffold::ensure(&mut op, &mut env).unwrap();
        let saved = state::load(&op.journal()).unwrap();
        assert_eq!(saved.schema_version, 4);
        if no_update_existing {
            assert!(
                saved
                    .scaffold
                    .values()
                    .all(|record| record.action.is_none() && record.append.is_none())
            );
        } else {
            assert!(
                saved
                    .scaffold
                    .values()
                    .all(|record| record.action.is_some())
            );
        }
    }
}

#[test]
fn public_adoption_schema_four_allows_only_early_and_valid_public_states() {
    let f = Fixture::new();
    let (root, mut op) = saved_public_adoption(&f, true, false);
    op.initial_commit = None;
    op.rid = None;
    op.transitions
        .insert("pointer".into(), state::Transition::Complete);
    op.save().unwrap();
    assert_eq!(state::load(&op.journal()).unwrap().schema_version, 4);

    let mut env = f.env();
    env.cwd = root;
    scaffold::ensure(&mut op, &mut env).unwrap();
    assert_eq!(state::load(&op.journal()).unwrap().schema_version, 4);

    let created = Fixture::new();
    let mut created_env = created.env();
    created_env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut created_env).unwrap_err().code,
        "tool_failed"
    );
    let project = created.parent.join("my-project");
    let mut adopted = state::load(&created.journal()).unwrap();
    let seed = adopted.public_seed.clone().unwrap();
    adopted.origin = state::Origin::Adopted;
    adopted.starting_head = adopted.initial_commit.clone();
    adopted.policy.no_update_existing = true;
    adopted.directory = Some(state::FileIdentity::read(&project).unwrap());
    adopted.git_directory = Some(state::FileIdentity::read(&project.join(".git")).unwrap());
    adopted.prepared_directory = None;
    adopted.transitions.remove("publication");
    adopted
        .transitions
        .insert("adoption".into(), state::Transition::Intent);
    adopted.set_public_seed(seed);
    adopted.save().unwrap();
    assert_eq!(state::load(&adopted.journal()).unwrap().schema_version, 4);

    let target = adopted
        .public_seed
        .as_ref()
        .unwrap()
        .target
        .clone()
        .unwrap();
    adopted.public_seed.as_mut().unwrap().receipt = Some(local_receipt(&created, &target));
    adopted
        .transitions
        .insert("seed_receipt".into(), state::Transition::Complete);
    adopted.save().unwrap();
    assert_eq!(state::load(&adopted.journal()).unwrap().schema_version, 4);
}

#[test]
fn public_adoption_schema_four_tampering_is_rejected_without_rewriting_the_journal() {
    let f = Fixture::new();
    let (_root, op) = saved_public_adoption(&f, true, false);
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(op.journal()).unwrap()).unwrap();
    let mutations: [fn(&mut serde_json::Value); 7] = [
        |value| value["origin"] = "created".into(),
        |value| value["policy"]["private"] = true.into(),
        |value| value["directory"] = serde_json::Value::Null,
        |value| {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("adoption");
        },
        |value| value["transitions"]["publication"] = "intent".into(),
        |value| value["public_seed"] = serde_json::Value::Null,
        |value| value["schema_version"] = 2.into(),
    ];
    for mutate in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        assert_load_rejects_without_rewrite(&op.journal(), value);
    }
    fs::write(op.journal(), serde_json::to_vec_pretty(&original).unwrap()).unwrap();

    let f = Fixture::new();
    let (root, mut default_op) = saved_public_adoption(&f, false, false);
    let mut env = f.env();
    env.cwd = root;
    scaffold::ensure(&mut default_op, &mut env).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(default_op.journal()).unwrap()).unwrap();
    value["scaffold"]["CONTRIBUTING.md"]["append"]["suffix_digest"] = "wrong".into();
    assert_load_rejects_without_rewrite(&default_op.journal(), value);
}

#[test]
fn public_adoption_schema_four_rejects_cross_schema_and_public_state_tampering() {
    // An override journal must never be reinterpreted as the action-record
    // representation used by default adoption.
    let f = Fixture::new();
    let (_root, override_op) = saved_public_adoption(&f, true, false);
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(override_op.journal()).unwrap()).unwrap();
    let mut override_with_action = original.clone();
    override_with_action["scaffold"]["CONTRIBUTING.md"]["action"] = "append".into();
    override_with_action["scaffold"]["CONTRIBUTING.md"]["append"] = serde_json::json!({});

    let mut mutations: Vec<(&str, serde_json::Value)> = vec![
        ("override-action-and-append", override_with_action),
        ("missing-public-seed", {
            let mut value = original.clone();
            value.as_object_mut().unwrap().remove("public_seed");
            value
        }),
        ("schema-one-downgrade", {
            let mut value = original.clone();
            value["schema_version"] = 1.into();
            value
        }),
        ("schema-three-downgrade", {
            let mut value = original.clone();
            value["schema_version"] = 3.into();
            value
        }),
        ("local-ready-without-target", {
            let mut value = original.clone();
            value["transitions"]["local_ready"] = "complete".into();
            value
        }),
    ];
    for (name, value) in mutations.drain(..) {
        assert_load_rejects_without_rewrite(&override_op.journal(), value);
        assert_eq!(
            state::load(&override_op.journal()).unwrap_err().code,
            "state_conflict",
            "{name}"
        );
    }

    // Start from the existing saved schema-4 fixture with a complete target
    // and receipt, then make each binding inconsistent without invoking setup.
    let f = Fixture::new();
    let mut created_env = f.env();
    created_env.seed_config = Some(fixture_seed());
    assert_eq!(
        run(public_request(), &mut created_env).unwrap_err().code,
        "tool_failed"
    );
    let project = f.parent.join("my-project");
    let mut ready = state::load(&f.journal()).unwrap();
    let seed = ready.public_seed.clone().unwrap();
    ready.origin = state::Origin::Adopted;
    ready.starting_head = ready.initial_commit.clone();
    ready.policy.no_update_existing = true;
    ready.directory = Some(state::FileIdentity::read(&project).unwrap());
    ready.git_directory = Some(state::FileIdentity::read(&project.join(".git")).unwrap());
    ready.prepared_directory = None;
    ready.transitions.remove("publication");
    ready
        .transitions
        .insert("adoption".into(), state::Transition::Intent);
    ready.set_public_seed(seed);
    let target = ready.public_seed.as_ref().unwrap().target.clone().unwrap();
    ready.public_seed.as_mut().unwrap().receipt = Some(local_receipt(&f, &target));
    ready
        .transitions
        .insert("seed_receipt".into(), state::Transition::Complete);
    ready.save().unwrap();
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(ready.journal()).unwrap()).unwrap();

    let mutations: [Mutation; 2] = [
        ("mismatched-target", |value: &mut serde_json::Value| {
            value["public_seed"]["target"]["branch"] = "refs/heads/other".into();
        }),
        ("mismatched-receipt", |value: &mut serde_json::Value| {
            value["public_seed"]["receipt"]["target"]["branch"] = "refs/heads/other".into();
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        assert_load_rejects_without_rewrite(&ready.journal(), value);
        assert_eq!(
            state::load(&ready.journal()).unwrap_err().code,
            "state_conflict",
            "{name}"
        );
    }
}

#[test]
fn public_adoption_saves_its_binding_before_any_pointer_or_native_effect() {
    let f = Fixture::new();
    let root = support::independent(&f, true);
    let git_config = fs::read(root.join(".git/config")).unwrap();
    let mut env = f.env();
    env.cwd = root.clone();
    env.seed_config = Some(fixture_seed());
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::AdoptionIntentSaved {
            Err(SetupError::interrupted())
        } else {
            Ok(())
        }
    }));
    let error = run(public_adoption_request(true, false), &mut env).unwrap_err();
    assert_eq!(error.code, "interrupted");
    assert_eq!(fs::read(root.join(".git/config")).unwrap(), git_config);
    let operation = f.state();
    assert_eq!(operation["schema_version"], 4);
    assert_eq!(operation["origin"], "adopted");
    assert_eq!(operation["policy"]["private"], false);
    assert_eq!(
        operation["public_seed"]["binding"],
        serde_json::to_value(fixture_seed().binding).unwrap()
    );
    assert!(operation["public_seed"]["target"].is_null());
    assert!(!root.join(".weforge-owner").exists());
    assert!(!f.home.join(".radicle").exists());
}

#[test]
fn public_init_adopts_existing_work_and_confirms_through_lookup_first() {
    let f = Fixture::new();
    let root = support::independent(&f, true);
    fs::write(root.join("README.md"), "owner readme\n").unwrap();
    fs::write(root.join("CONTRIBUTING.md"), "contributing head\n").unwrap();
    fs::write(root.join("deleted.txt"), "delete me\n").unwrap();
    assert!(
        f.git(
            &root,
            &["add", "README.md", "CONTRIBUTING.md", "deleted.txt"],
        )
        .status
        .success()
    );
    assert!(
        f.git(&root, &["commit", "-m", "Owner readme"])
            .status
            .success()
    );
    let readme = fs::read(root.join("README.md")).unwrap();
    fs::write(root.join("CONTRIBUTING.md"), "contributing staged\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    fs::write(root.join("CONTRIBUTING.md"), "contributing working\n").unwrap();
    fs::write(root.join("user.txt"), "user staged\n").unwrap();
    assert!(f.git(&root, &["add", "user.txt"]).status.success());
    fs::write(root.join("user.txt"), "user working\n").unwrap();
    assert!(f.git(&root, &["rm", "deleted.txt"]).status.success());
    fs::write(root.join("untracked.txt"), "untracked\n").unwrap();
    let service = SeedService::new();
    let mut initial = f.env();
    initial.cwd = root.clone();
    initial.seed_config = Some(service.config.clone());
    let mut initial_request = public_adoption_request(false, false);
    initial_request.timeout = Some("1ms".into());
    assert_eq!(
        run(initial_request, &mut initial).unwrap_err().code,
        "tool_failed"
    );
    assert!(f.state()["public_seed"]["receipt"].is_null());
    assert!(f.state()["transitions"].get("ready").is_none());

    let op = weforge::state::load(&f.journal()).unwrap();
    assert_eq!(op.schema_version, 4);
    assert_eq!(op.origin, weforge::state::Origin::Adopted);
    assert!(!op.policy.private);
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    assert_eq!(
        target.initial_commit,
        String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
    );
    let suffix = format!(
        "\n\n{}",
        include_str!("../assets/scaffold/append/CONTRIBUTING.md")
    );
    assert_eq!(
        f.git(&root, &["show", "HEAD:CONTRIBUTING.md"]).stdout,
        [b"contributing head\n".as_slice(), suffix.as_bytes()].concat()
    );
    assert_eq!(
        f.git(&root, &["show", ":CONTRIBUTING.md"]).stdout,
        [b"contributing staged\n".as_slice(), suffix.as_bytes()].concat()
    );
    assert_eq!(
        fs::read(root.join("CONTRIBUTING.md")).unwrap(),
        [b"contributing working\n".as_slice(), suffix.as_bytes()].concat()
    );
    assert_eq!(
        f.git(&root, &["show", "HEAD:user.txt"]).stdout,
        b"original\n"
    );
    assert_eq!(
        f.git(&root, &["show", ":user.txt"]).stdout,
        b"user staged\n"
    );
    assert_eq!(fs::read(root.join("user.txt")).unwrap(), b"user working\n");
    assert!(!root.join("deleted.txt").exists());
    assert!(
        String::from_utf8(f.git(&root, &["diff", "--cached", "--name-only"]).stdout)
            .unwrap()
            .contains("deleted.txt")
    );
    assert_eq!(
        fs::read(root.join("untracked.txt")).unwrap(),
        b"untracked\n"
    );
    let receipt = local_receipt(&f, &target);
    let expected_receipt = serde_json::to_value(&receipt).unwrap();
    let native = NativeControl::start(&f, &target);
    let service = service.start(target, receipt);

    let mut resume = f.env();
    resume.cwd = root.join("sub");
    resume.seed_config = Some(service.config.clone());
    let ready = run(
        Request {
            json: true,
            timeout: Some("10s".into()),
            ..Default::default()
        },
        &mut resume,
    )
    .unwrap();

    assert_eq!(ready.status, "ready");
    assert_eq!(ready.visibility.as_deref(), Some("public"));
    assert_eq!(fs::read(root.join("README.md")).unwrap(), readme);
    assert_eq!(f.state()["schema_version"], 4);
    assert_eq!(f.state()["public_seed"]["receipt"], expected_receipt);
    assert_eq!(f.state()["transitions"]["ready"], "complete");
    assert_eq!(
        service.wait_for_actions(&["get", "accept"]),
        ["get", "accept"]
    );
    assert_eq!(service.accept_count(), 1);
    assert_eq!(
        native.wait_for_commands(5),
        [
            "session",
            "connect",
            "session",
            "addInventory",
            "announceInventory"
        ]
    );
}

#[test]
fn public_adoption_timeout_and_forbidden_guidance_only_resume_with_init() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Owner guidance"])
            .status
            .success()
    );
    let service = SeedService::new();
    let mut request = public_adoption_request(true, false);
    request.timeout = Some("1ms".into());
    let timeout = run(request, &mut adopted_env(&f, &root, &service.config)).unwrap_err();
    assert_eq!(timeout.code, "tool_failed");
    assert!(timeout.message.contains("timed out"));
    assert_adopted_failure_guidance(&timeout, &root);

    let op = state::load(&f.journal()).unwrap();
    let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
    let receipt = local_receipt(&f, &target);
    let service = service.start_with_response(target, receipt, "forbidden");
    let mut request = Request {
        json: true,
        timeout: Some("2s".into()),
        ..Default::default()
    };
    request.no_update_existing = None;
    let forbidden = run(request, &mut adopted_env(&f, &root, &service.config)).unwrap_err();
    assert_eq!(forbidden.code, "tool_failed");
    assert!(forbidden.message.contains("(forbidden)"));
    assert_adopted_failure_guidance(&forbidden, &root);
    assert_eq!(service.wait_for_actions(&["get"])[0], "get");
    assert!(f.state()["public_seed"]["receipt"].is_null());
    assert!(f.state()["transitions"].get("ready").is_none());
}

#[test]
fn public_adoption_override_preserves_occupied_guidance_and_binding_choices() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Owner guidance"])
            .status
            .success()
    );
    let original = fs::read(root.join("CONTRIBUTING.md")).unwrap();
    let mut request = public_adoption_request(true, false);
    request.timeout = Some("1ms".into());
    let error = run(request, &mut adopted_env(&f, &root, &fixture_seed())).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), original);
    assert!(
        root.join(".agents/skills/weforge-radicle/SKILL.md")
            .is_file()
    );
    assert_eq!(f.state()["schema_version"], 4);
    assert_eq!(f.state()["scaffold"]["CONTRIBUTING.md"]["skipped"], true);
    assert!(
        error
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains("CONTRIBUTING.md") && warning.contains("Skipped") })
    );
    assert!(f.state()["public_seed"]["target"].is_object());

    let before = fs::read(f.journal()).unwrap();
    let conflict = run(
        public_adoption_request(false, false),
        &mut adopted_env(&f, &root, &fixture_seed()),
    )
    .unwrap_err();
    assert_eq!(conflict.code, "choice_conflict");
    assert_eq!(fs::read(f.journal()).unwrap(), before);
    assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), original);
}

#[test]
fn public_manual_adoption_uses_existing_or_user_created_head_without_staging_guidance() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "committed guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing guidance"])
            .status
            .success()
    );
    fs::write(root.join("CONTRIBUTING.md"), "staged guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    fs::write(root.join("CONTRIBUTING.md"), "working guidance\n").unwrap();
    let head = String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut request = public_adoption_request(false, true);
    request.timeout = Some("1ms".into());
    let error = run(request, &mut adopted_env(&f, &root, &fixture_seed())).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    let op = state::load(&f.journal()).unwrap();
    assert_eq!(op.schema_version, 4);
    assert_eq!(op.initial_commit.as_deref(), Some(head.as_str()));
    assert_eq!(
        op.public_seed
            .as_ref()
            .unwrap()
            .target
            .as_ref()
            .unwrap()
            .initial_commit,
        head
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert!(
        error
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains("uncommitted") && warning.contains("push") })
    );

    let f = Fixture::new();
    let root = independent(&f, false);
    fs::write(root.join("CONTRIBUTING.md"), "unborn guidance\n").unwrap();
    let mut request = public_adoption_request(false, true);
    request.timeout = Some("1ms".into());
    let prerequisite = run(
        request.clone(),
        &mut adopted_env(&f, &root, &fixture_seed()),
    )
    .unwrap_err();
    assert_eq!(prerequisite.code, "initial_commit_required");
    assert_eq!(f.state()["schema_version"], 4);
    assert!(f.state()["rid"].is_null());
    assert!(f.state()["public_seed"]["target"].is_null());
    assert!(
        f.git(&root, &["commit", "-m", "Owner initial commit"])
            .status
            .success()
    );
    let chosen = String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let index = fs::read(root.join(".git/index")).unwrap();
    let resumed = run(request, &mut adopted_env(&f, &root, &fixture_seed())).unwrap_err();
    assert_eq!(resumed.code, "tool_failed");
    let op = state::load(&f.journal()).unwrap();
    assert_eq!(op.initial_commit.as_deref(), Some(chosen.as_str()));
    assert_eq!(
        op.public_seed
            .as_ref()
            .unwrap()
            .target
            .as_ref()
            .unwrap()
            .initial_commit,
        chosen
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert!(
        resumed
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains("uncommitted") && warning.contains("push") })
    );
}

#[test]
fn public_adoption_unsafe_and_changed_guidance_fail_closed() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let external = f.temp.path().join("external");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("precious"), "external\n").unwrap();
    std::os::unix::fs::symlink(&external, root.join(".agents")).unwrap();
    let external_before = support::snapshot(&external);
    let mut request = public_adoption_request(true, false);
    request.timeout = Some("1ms".into());
    let error = run(request, &mut adopted_env(&f, &root, &fixture_seed())).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    assert_eq!(support::snapshot(&external), external_before);
    assert_eq!(
        f.state()["scaffold"][".agents/skills/weforge-radicle/SKILL.md"]["skipped"],
        true
    );
    assert!(
        error
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains(".agents/skills/weforge-radicle/SKILL.md") })
    );

    let f = Fixture::new();
    let root = independent(&f, true);
    let mut env = adopted_env(&f, &root, &fixture_seed());
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::ScaffoldIntent {
            Err(SetupError::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(public_adoption_request(false, false), &mut env)
            .unwrap_err()
            .code,
        "interrupted"
    );
    fs::write(root.join("README.md"), "intervening staged guidance\n").unwrap();
    assert!(f.git(&root, &["add", "README.md"]).status.success());
    fs::remove_file(root.join("README.md")).unwrap();
    let before = support::snapshot(f.temp.path());
    let conflict = run(
        public_adoption_request(false, false),
        &mut adopted_env(&f, &root, &fixture_seed()),
    )
    .unwrap_err();
    assert_eq!(conflict.code, "state_conflict");
    assert_eq!(support::snapshot(f.temp.path()), before);
    assert!(f.state()["public_seed"]["target"].is_null());
    assert!(f.state()["transitions"].get("ready").is_none());
}

#[test]
fn public_adoption_hostile_service_results_never_create_false_readiness() {
    for behavior in ["untrusted", "malformed", "mismatched"] {
        let f = Fixture::new();
        let root = independent(&f, true);
        let service = SeedService::new();
        let mut request = public_adoption_request(true, false);
        request.timeout = Some("1ms".into());
        assert_eq!(
            run(request, &mut adopted_env(&f, &root, &service.config))
                .unwrap_err()
                .code,
            "tool_failed"
        );
        let op = state::load(&f.journal()).unwrap();
        let target = op.public_seed.as_ref().unwrap().target.clone().unwrap();
        let receipt = local_receipt(&f, &target);
        let service = if behavior == "untrusted" {
            service.start_untrusted(target, receipt)
        } else {
            service.start_with_response(target, receipt, behavior)
        };
        let request = Request {
            json: true,
            timeout: Some("400ms".into()),
            ..Default::default()
        };
        let error = run(request, &mut adopted_env(&f, &root, &service.config)).unwrap_err();
        assert!(
            matches!(
                error.code.as_str(),
                "tool_failed" | "tool_verification_failed" | "state_conflict"
            ),
            "{behavior}: {error}"
        );
        if behavior != "untrusted" {
            assert_eq!(service.wait_for_actions(&["get"])[0], "get");
        }
        let state = f.state();
        assert!(state["public_seed"]["receipt"].is_null(), "{behavior}");
        assert!(
            state["transitions"].get("seed_receipt").is_none(),
            "{behavior}"
        );
        assert!(state["transitions"].get("ready").is_none(), "{behavior}");
    }
}

#[test]
fn public_adoption_interruption_resume_preserves_target_and_three_git_views() {
    for boundary in [
        Boundary::ScaffoldWritten,
        Boundary::RefPublished,
        Boundary::ReadySaved,
    ] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "head guidance\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guidance"])
                .status
                .success()
        );
        fs::write(root.join("CONTRIBUTING.md"), "index guidance\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        fs::write(root.join("CONTRIBUTING.md"), "worktree guidance\n").unwrap();
        let mut env = adopted_env(&f, &root, &fixture_seed());
        env.fault_hook = Some(Box::new(move |seen, _| {
            if seen == boundary {
                Err(SetupError::interrupted())
            } else {
                Ok(())
            }
        }));
        let interrupted = run(public_adoption_request(false, false), &mut env).unwrap_err();
        assert_eq!(interrupted.code, "interrupted", "{boundary:?}");
        let operation_id = f.state()["id"].clone();

        let mut resume = public_adoption_request(false, false);
        resume.timeout = Some("1ms".into());
        let incomplete =
            run(resume.clone(), &mut adopted_env(&f, &root, &fixture_seed())).unwrap_err();
        assert_eq!(incomplete.code, "tool_failed", "{boundary:?}");
        let first = state::load(&f.journal()).unwrap();
        let target = first.public_seed.as_ref().unwrap().target.clone().unwrap();
        let suffix = format!(
            "\n\n{}",
            include_str!("../assets/scaffold/append/CONTRIBUTING.md")
        );
        assert_eq!(
            f.git(&root, &["show", "HEAD:CONTRIBUTING.md"]).stdout,
            [b"head guidance\n".as_slice(), suffix.as_bytes()].concat(),
            "{boundary:?} HEAD"
        );
        assert_eq!(
            f.git(&root, &["show", ":CONTRIBUTING.md"]).stdout,
            [b"index guidance\n".as_slice(), suffix.as_bytes()].concat(),
            "{boundary:?} index"
        );
        assert_eq!(
            fs::read(root.join("CONTRIBUTING.md")).unwrap(),
            [b"worktree guidance\n".as_slice(), suffix.as_bytes()].concat(),
            "{boundary:?} worktree"
        );

        let head = f.git(&root, &["rev-parse", "HEAD"]).stdout;
        let index = fs::read(root.join(".git/index")).unwrap();
        let worktree = fs::read(root.join("CONTRIBUTING.md")).unwrap();
        let rerun = run(resume, &mut adopted_env(&f, &root, &fixture_seed())).unwrap_err();
        assert_eq!(rerun.code, "tool_failed", "{boundary:?}");
        let final_op = state::load(&f.journal()).unwrap();
        assert_eq!(final_op.id, operation_id.as_str().unwrap());
        assert_eq!(final_op.public_seed.as_ref().unwrap().target, Some(target));
        assert_eq!(f.git(&root, &["rev-parse", "HEAD"]).stdout, head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), worktree);
    }
}
