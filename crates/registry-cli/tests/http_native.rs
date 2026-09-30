//! The registry and worker against real Radicle 1.10.3 nodes, with the
//! registry's profile mounted read-only as in its deployed sandbox.

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use registry::{Error, Registry, ResultKind, Timeout, WorkOptions};
use registry_cli::http::message::NAMESPACE;
use seed_radicle::{CancellationToken, Profile};
use serde_json::Value;
use test_fixture::{TempDir, auth, connect, http, named_repository, nid, rad, run};

const HOST: &str = "seed.example.com";
static NEXT_MESSAGE: AtomicU64 = AtomicU64::new(0);

/// Run `registry serve` with `seed` bind-mounted read-only in a private mount
/// namespace, so every read works as it will under the deployed sandbox.
const READ_ONLY: &str = "mount --bind \"$1\" \"$1\" && mount -o remount,bind,ro \"$1\" && \
exec \"$2\" --ledger \"$3\" --rad-home \"$1\" serve --listen 127.0.0.1:0 --public-host seed.example.com \
--explorer-url https://explorer.example.com";

struct Service {
    child: Child,
    address: SocketAddr,
    stderr: Receiver<String>,
}

impl Service {
    fn start(seed: &Path, ledger: &Path) -> Self {
        let mut child = Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--mount",
                "--",
                "sh",
                "-c",
                READ_ONLY,
                "sh",
            ])
            .arg(seed)
            .arg(env!("CARGO_BIN_EXE_registry"))
            .arg(ledger)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("util-linux unshare with user namespaces is required");
        let (sender, stderr) = mpsc::channel();
        let pipe = child.stderr.take().expect("stderr");
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let first = stderr
            .recv_timeout(Duration::from_secs(30))
            .expect("registry startup line");
        let line: Value = serde_json::from_str(&first).expect("startup JSON");
        assert_eq!(line["event"], "registry-listening", "{first}");
        let address = line["address"]
            .as_str()
            .expect("address")
            .parse()
            .expect("socket address");
        Self {
            child,
            address,
            stderr,
        }
    }

    /// Stop with SIGTERM and return the audit lines it wrote.
    fn stop(mut self) -> Vec<Value> {
        let killed = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(killed.success());
        assert!(self.child.wait().expect("wait for registry").success());
        self.stderr
            .iter()
            .map(|line| serde_json::from_str(&line).expect("stderr JSON"))
            .filter(|line: &Value| line["event"] == "registry-request")
            .collect()
    }

    fn challenge(&self) -> String {
        let response = http(self.address, "POST", "/registry/v1/challenges", &[]);
        assert_eq!(response.status, 201, "{}", response.body);
        response.json()["challenge"]
            .as_str()
            .expect("challenge")
            .to_owned()
    }

    /// Sign `action` on `rid` with `key` through `ssh-keygen`, returning the
    /// `Authorization` value built by hand from the contract's grammar.
    fn authorization(&self, root: &Path, key: &Path, action: &str, rid: &str) -> String {
        let challenge = self.challenge();
        let serial = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
        let message = root.join(format!("message-{serial}"));
        fs::write(
            &message,
            format!("weforge-registry-v1\nhost {HOST}\naction {action}\nrid {rid}\nchallenge {challenge}\n"),
        )
        .expect("write signed text");
        let output = Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(key)
            .args(["-n", NAMESPACE])
            .arg(&message)
            .output()
            .expect("OpenSSH ssh-keygen is required");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pem = fs::read_to_string(message.with_extension("sig")).expect("read signature");
        let signature: String = pem
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        format!("WeForge-SSHSIG challenge=\"{challenge}\", signature=\"{signature}\"")
    }

    fn change(
        &self,
        method: &str,
        rid: &str,
        authorization: &str,
        extra: &[(&str, &str)],
    ) -> (u16, Value) {
        let mut headers = vec![("Authorization", authorization)];
        headers.extend_from_slice(extra);
        let response = http(
            self.address,
            method,
            &format!("/registry/v1/repositories/{rid}"),
            &headers,
        );
        (response.status, response.json())
    }

    fn status(&self, rid: &str, query: &str) -> Value {
        let response = http(
            self.address,
            "GET",
            &format!("/registry/v1/repositories/{rid}{query}"),
            &[],
        );
        assert_eq!(response.status, 200, "{}", response.body);
        response.json()
    }
}

struct Worker {
    cancel: CancellationToken,
    outcomes: Receiver<(String, ResultKind)>,
    handle: JoinHandle<Result<(), Error>>,
}

impl Worker {
    fn start(ledger: &Path, seed: &Path, rad: &Path) -> Self {
        let cancel = CancellationToken::new();
        let (sender, outcomes) = mpsc::channel();
        let (ledger, seed, rad, token) = (
            ledger.to_owned(),
            seed.to_owned(),
            rad.to_owned(),
            cancel.clone(),
        );
        let handle = thread::spawn(move || {
            let registry =
                Registry::open_for_reconcile(&ledger)?.expect("no other reconciler holds the lock");
            let profile = Profile::open(&seed, &rad).expect("seed profile");
            let options = WorkOptions {
                timeout: Timeout::from_secs(60).expect("timeout"),
                idle: Duration::from_millis(200),
                retry_after: Duration::from_secs(2),
            };
            registry.work(&profile, options, &token, |outcome| {
                let _ = sender.send((outcome.rid.to_string(), outcome.result));
            })
        });
        Self {
            cancel,
            outcomes,
            handle,
        }
    }

    fn next(&self) -> (String, ResultKind) {
        self.outcomes
            .recv_timeout(Duration::from_secs(180))
            .expect("worker outcome")
    }

    fn stop(self) {
        self.cancel.cancel();
        self.handle
            .join()
            .expect("worker thread")
            .expect("worker stops cleanly");
    }
}

struct Seed {
    rad: PathBuf,
    root: TempDir,
    profile: PathBuf,
    creator: PathBuf,
    creator_nid: String,
    ledger: PathBuf,
}

impl Seed {
    fn new() -> Self {
        let rad = rad();
        let root = TempDir::new();
        let profile = root.0.join("seed");
        let creator = root.0.join("creator");
        auth(&rad, &profile, "seed");
        auth(&rad, &creator, "creator");
        let creator_nid = nid(&rad, &creator);
        let ledger = root.0.join("ledger").join("ledger.sqlite3");
        fs::create_dir(ledger.parent().expect("ledger parent")).expect("create ledger directory");
        Registry::open(&ledger).expect("create ledger");
        Self {
            rad,
            root,
            profile,
            creator,
            creator_nid,
            ledger,
        }
    }

    /// A public repository the creator serves; returns its RID and first commit.
    fn repository(&self, name: &str) -> (String, String) {
        let parent = self.root.0.join(name);
        fs::create_dir(&parent).expect("create repository parent");
        let (rid, commit) = named_repository(&self.rad, &parent, &self.creator, "public", name);
        run(
            &self.rad,
            ["seed", "--scope", "all", "--no-fetch", &rid],
            &self.creator,
            None,
            None,
            true,
        );
        (rid, commit)
    }

    fn creator_key(&self) -> PathBuf {
        self.creator.join("keys").join("radicle")
    }
}

fn wait_settled(registry: &Service, rid: &str, query: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let status = registry.status(rid, query);
        if status["pending"].is_null() {
            return status;
        }
        assert!(Instant::now() < deadline, "still pending: {status}");
        thread::sleep(Duration::from_millis(500));
    }
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
#[allow(clippy::too_many_lines)]
fn a_delegate_adds_and_removes_through_a_read_only_registry() {
    let site = Seed::new();
    let outsider = site.root.0.join("outsider");
    auth(&site.rad, &outsider, "outsider");
    let (rid, commit) = site.repository("registry-main");
    let nodes = connect(&site.rad, &site.creator, &site.creator_nid, &site.profile);
    let worker = Worker::start(&site.ledger, &site.profile, &site.rad);
    let registry = Service::start(&site.profile, &site.ledger);

    let add = registry.authorization(&site.root.0, &site.creator_key(), "add", &rid);
    let (status, body) = registry.change("PUT", &rid, &add, &[("X-Forwarded-For", "203.0.113.9")]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["added"], true);
    assert_eq!(body["signer"], site.creator_nid.as_str());
    assert_eq!(worker.next(), (rid.clone(), ResultKind::Verified));

    let query = format!(
        "?creator_nid={}&branch=refs/heads/master&initial_commit={commit}",
        site.creator_nid
    );
    let settled = wait_settled(&registry, &rid, &query);
    assert_eq!(settled["registered"], true, "{settled}");
    assert_eq!(
        settled["seeding"],
        serde_json::json!({"policy": "allow", "scope": "all"})
    );
    assert_eq!(
        settled["target"],
        serde_json::json!({"verification": "verified", "error_code": null})
    );
    assert_eq!(
        settled["url"],
        format!("https://explorer.example.com/nodes/{HOST}/{rid}")
    );

    let (replayed, body) = registry.change("PUT", &rid, &add, &[]);
    assert_eq!(
        (replayed, body["error"]["code"].clone()),
        (401, Value::from("invalid-challenge"))
    );

    let outsider_remove =
        registry.authorization(&site.root.0, &outsider.join("keys/radicle"), "remove", &rid);
    let (refused, body) = registry.change("DELETE", &rid, &outsider_remove, &[]);
    assert_eq!(
        (refused, body["error"]["code"].clone()),
        (403, Value::from("not-delegate"))
    );

    let remove = registry.authorization(&site.root.0, &site.creator_key(), "remove", &rid);
    let (status, body) = registry.change("DELETE", &rid, &remove, &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["removed"], true);
    assert_eq!(worker.next(), (rid.clone(), ResultKind::Removed));
    let removed = wait_settled(&registry, &rid, "");
    assert_eq!(removed["registered"], false);
    assert!(
        !site
            .profile
            .join("storage")
            .join(rid.trim_start_matches("rad:"))
            .exists()
    );

    let audit = registry.stop();
    worker.stop();
    drop(nodes);
    assert_eq!(audit.len(), 4, "{audit:?}");
    assert_eq!(audit[0]["action"], "add");
    assert_eq!(audit[0]["ok"], true);
    assert_eq!(audit[0]["signer_nid"], site.creator_nid.as_str());
    assert_eq!(audit[0]["client"], "203.0.113.9");
    assert_eq!(audit[1]["error_code"], "invalid-challenge");
    assert_eq!(audit[2]["error_code"], "not-delegate");
    assert_eq!(audit[3]["action"], "remove");
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn simultaneous_adds_are_verified_in_arrival_order() {
    let site = Seed::new();
    let mut rids = [
        site.repository("registry-first").0,
        site.repository("registry-second").0,
    ];
    rids.sort();
    // Arrival order is the reverse of RID order, so only arrival order passes.
    let (arrives_first, arrives_second) = (rids[1].clone(), rids[0].clone());
    let nodes = connect(&site.rad, &site.creator, &site.creator_nid, &site.profile);
    let registry = Service::start(&site.profile, &site.ledger);
    for rid in [&arrives_first, &arrives_second] {
        let add = registry.authorization(&site.root.0, &site.creator_key(), "add", rid);
        let (status, body) = registry.change("PUT", rid, &add, &[]);
        assert_eq!(status, 200, "{body}");
    }

    let worker = Worker::start(&site.ledger, &site.profile, &site.rad);
    let order = [worker.next(), worker.next()];

    assert_eq!(
        order,
        [
            (arrives_first, ResultKind::Verified),
            (arrives_second, ResultKind::Verified),
        ]
    );
    registry.stop();
    worker.stop();
    drop(nodes);
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn a_non_delegates_add_is_rejected_and_its_storage_deleted() {
    let site = Seed::new();
    let outsider = site.root.0.join("outsider");
    auth(&site.rad, &outsider, "outsider");
    let outsider_nid = nid(&site.rad, &outsider);
    let (rid, _) = site.repository("registry-outsider");
    let nodes = connect(&site.rad, &site.creator, &site.creator_nid, &site.profile);
    let worker = Worker::start(&site.ledger, &site.profile, &site.rad);
    let registry = Service::start(&site.profile, &site.ledger);

    let add = registry.authorization(&site.root.0, &outsider.join("keys/radicle"), "add", &rid);
    let (status, body) = registry.change("PUT", &rid, &add, &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["added"], true);
    assert_eq!(body["signer"], outsider_nid.as_str());

    assert_eq!(worker.next(), (rid.clone(), ResultKind::Rejected));
    let rejected = wait_settled(&registry, &rid, "");
    assert_eq!(rejected["registered"], false, "{rejected}");
    assert_eq!(rejected["seeding"], Value::Null, "{rejected}");
    assert!(
        !site
            .profile
            .join("storage")
            .join(rid.trim_start_matches("rad:"))
            .exists()
    );

    let audit = registry.stop();
    worker.stop();
    drop(nodes);
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0]["ok"], true);
    assert_eq!(audit[0]["signer_nid"], outsider_nid.as_str());
}
