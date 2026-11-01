use std::fs;
use std::fs::OpenOptions;
use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use test_fixture::{identity_storage, write_executable};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const OTHER_DID: &str = "did:key:z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("registry-{name}-{}-{serial}", std::process::id()));
        fs::create_dir(&path).expect("create CLI test directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_registry"))
}

#[test]
fn invalid_add_has_closed_envelope_journal_and_exit_two() {
    let root = TempDir::new("invalid");
    let home = root.0.join("profile");
    fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    let output = Command::new(binary())
        .args([
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            home.to_str().expect("UTF-8 profile"),
            "add",
            "not-a-rid",
            "--signer",
            NID,
            "--no-reconcile",
        ])
        .output()
        .expect("run registry");

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(output.stdout).expect("UTF-8 stdout"),
        "{\"command\":\"add\",\"ok\":false,\"rid\":\"not-a-rid\",\"registered\":false,\"added\":false,\"reconcile\":null,\"error\":{\"code\":\"invalid-rid\",\"message\":\"invalid repository identifier: 'not-a-rid'\",\"retryable\":false}}\n"
    );
    assert_eq!(
        String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        format!(
            "{{\"event\":\"registry-request\",\"via\":\"cli\",\"action\":\"add\",\"rid\":\"not-a-rid\",\"signer_nid\":\"{NID}\",\"ok\":false,\"error_code\":\"invalid-rid\",\"client\":null,\"user_agent\":null}}\n"
        )
    );
    assert!(!ledger.exists());
}

#[test]
fn non_canonical_identifiers_are_refused_before_the_ledger_is_opened() {
    let root = TempDir::new("non-canonical");
    let home = root.0.join("profile");
    fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    let bare = RID.trim_start_matches("rad:");
    let did = format!("did:key:{NID}");
    for (rid, signer, code) in [
        (bare, NID, "invalid-rid"),
        (RID, did.as_str(), "invalid-nid"),
    ] {
        let output = Command::new(binary())
            .args([
                "--ledger",
                ledger.to_str().expect("UTF-8 ledger"),
                "--rad-home",
                home.to_str().expect("UTF-8 profile"),
                "add",
                rid,
                "--signer",
                signer,
                "--no-reconcile",
            ])
            .output()
            .expect("run registry");

        assert_eq!(output.status.code(), Some(2), "{rid} {signer}");
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("add JSON envelope");
        assert_eq!(value["error"]["code"], code);
        assert_eq!(value["rid"], rid);
        let journal: serde_json::Value =
            serde_json::from_slice(&output.stderr).expect("journal line");
        assert_eq!(journal["error_code"], code);
        assert_eq!(journal["signer_nid"], signer);
        assert!(!ledger.exists());
    }
}

#[test]
fn status_missing_ledger_is_read_only() {
    let root = TempDir::new("status-missing");
    let home = root.0.join("profile");
    fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    let output = Command::new(binary())
        .args([
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            home.to_str().expect("UTF-8 profile"),
            "status",
            RID,
        ])
        .output()
        .expect("run registry");

    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("status JSON envelope");
    assert_eq!(value["error"]["code"], "ledger-failed");
    assert!(!ledger.exists());
}

#[test]
fn reconcile_locks_before_opening_a_ledger_with_a_missing_parent() {
    let root = TempDir::new("reconcile-parent");
    let home = root.0.join("profile");
    fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("operator-must-create/ledger.sqlite3");
    let output = Command::new(binary())
        .args([
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            home.to_str().expect("UTF-8 profile"),
            "reconcile",
        ])
        .output()
        .expect("run registry");

    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("reconcile JSON envelope");
    assert_eq!(value["error"]["code"], "lock-failed");
    assert!(!ledger.parent().expect("ledger parent").exists());
}

#[test]
fn contended_import_does_not_create_the_ledger_or_open_the_profile() {
    let root = TempDir::new("import-lock");
    let home = root.0.join("not-a-profile");
    fs::create_dir(&home).expect("create profile directory");
    let ledger = root.0.join("ledger.sqlite3");
    let lock_path = root.0.join("ledger.sqlite3.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .expect("open reconcile lock");
    lock.try_lock().expect("hold reconcile lock");
    let output = Command::new(binary())
        .args([
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            home.to_str().expect("UTF-8 profile"),
            "import",
        ])
        .output()
        .expect("run registry");

    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("import JSON envelope");
    assert_eq!(value["error"]["code"], "lock-failed");
    assert_eq!(value["imported"], serde_json::json!([]));
    assert!(!ledger.exists());
}

const OTHER_RID: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
const OTHER_NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
/// Sorts after both `OTHER_RID` and `RID`.
const LAST_RID: &str = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";

type PendingRows = Vec<(String, Option<String>, String)>;

/// One CLI invocation's exit status, envelope and optional journal line.
struct Run {
    code: Option<i32>,
    stdout: String,
    envelope: serde_json::Value,
    stderr: String,
}

impl Run {
    fn journal(&self) -> serde_json::Value {
        assert_eq!(self.stderr.lines().count(), 1, "{}", self.stderr);
        serde_json::from_str(&self.stderr).expect("journal JSON")
    }
}

/// A caller directory holding a profile, a ledger path and a `rad` stand-in
/// that records every invocation, exits 21 for `seed`, 0 for `unseed` and
/// 70 for anything else.
struct Site {
    root: TempDir,
    home: PathBuf,
    ledger: PathBuf,
    rad: PathBuf,
}

impl Site {
    fn new(name: &str) -> Self {
        let root = TempDir::new(name);
        let home = root.0.join("profile");
        fs::create_dir_all(home.join("storage")).expect("create storage");
        fs::create_dir_all(home.join("node")).expect("create node directory");
        let bin = root.0.join("bin");
        fs::create_dir(&bin).expect("create bin");
        let rad = bin.join("rad");
        // Not `fs::write`: an in-process write races other tests' forks
        // into ETXTBSY when the stand-in runs; see `write_executable`.
        write_executable(
            &rad,
            "#!/bin/sh\nprintf '%s|%s\\n' \"$RAD_HOME\" \"$*\" >> \"$(dirname \"$0\")/rad.log\"\ncase \"$1\" in\n  seed) exit 21 ;;\n  unseed) exit 0 ;;\nesac\nexit 70\n",
        );
        let ledger = root.0.join("ledger.sqlite3");
        Self {
            root,
            home,
            ledger,
            rad,
        }
    }

    fn run(&self, arguments: &[&str]) -> Run {
        let mut command = Command::new(binary());
        command.args([
            "--ledger",
            self.ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            self.home.to_str().expect("UTF-8 profile"),
            "--rad",
            self.rad.to_str().expect("UTF-8 rad"),
        ]);
        run(command.args(arguments))
    }

    fn rad_calls(&self) -> Vec<String> {
        fs::read_to_string(self.rad.with_file_name("rad.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.split_once('|').expect("logged call").1.to_owned())
            .collect()
    }

    fn version1(&self) {
        registry_testing::version1_ledger(&self.ledger);
    }

    fn entitlements(&self) -> Vec<(String, String)> {
        let connection = sqlite::open(&self.ledger).expect("open ledger");
        let mut statement = connection
            .prepare("SELECT rid, service FROM entitlements ORDER BY rid, service")
            .expect("select entitlements");
        let mut rows = Vec::new();
        while statement.next().expect("read entitlement") == sqlite::State::Row {
            rows.push((
                statement.read(0).expect("rid"),
                statement.read(1).expect("service"),
            ));
        }
        rows
    }

    fn service_node(&self) -> Option<String> {
        let connection = sqlite::open(&self.ledger).expect("open ledger");
        let mut statement = connection
            .prepare("SELECT node FROM services WHERE service = 'ci'")
            .expect("select service node");
        match statement.next().expect("read service node") {
            sqlite::State::Row => Some(statement.read(0).expect("node")),
            sqlite::State::Done => None,
        }
    }

    fn user_version(&self) -> i64 {
        let connection = sqlite::open(&self.ledger).expect("open ledger");
        let mut statement = connection
            .prepare("PRAGMA user_version")
            .expect("select version");
        assert_eq!(statement.next().expect("read version"), sqlite::State::Row);
        statement.read(0).expect("version")
    }

    fn sql(&self, sql: &str) {
        sqlite::open(&self.ledger)
            .expect("open ledger")
            .execute(sql)
            .expect("execute ledger SQL");
    }

    /// RIDs with a ledger row and pending `(rid, requested_by, requested_at)` rows.
    fn rows(&self) -> (Vec<String>, PendingRows) {
        let connection = sqlite::open(&self.ledger).expect("open ledger");
        let mut recorded = Vec::new();
        let mut statement = connection
            .prepare("SELECT rid FROM repositories ORDER BY rid")
            .expect("select repositories");
        while statement.next().expect("read repository") == sqlite::State::Row {
            recorded.push(statement.read(0).expect("rid"));
        }
        let mut pending = Vec::new();
        let mut statement = connection
            .prepare("SELECT rid, requested_by, requested_at FROM pending ORDER BY rid")
            .expect("select pending");
        while statement.next().expect("read pending") == sqlite::State::Row {
            pending.push((
                statement.read(0).expect("rid"),
                statement.read(1).expect("requested_by"),
                statement.read(2).expect("requested_at"),
            ));
        }
        (recorded, pending)
    }

    /// List `rid` with no pending work, without running reconciliation.
    fn recorded(&self, rid: &str) {
        let added = self.run(&["add", rid, "--signer", NID, "--no-reconcile"]);
        assert_eq!(added.code, Some(0), "{}", added.stdout);
        self.sql(&format!("DELETE FROM pending WHERE rid = '{rid}'"));
    }

    /// Leave a RID without a ledger row and with pending removal work.
    fn pending_removal(&self, rid: &str) {
        let added = self.run(&["add", rid, "--signer", NID, "--no-reconcile"]);
        assert_eq!(added.code, Some(0), "{}", added.stdout);
        self.sql(&format!(
            "DELETE FROM repositories WHERE rid = '{rid}'; UPDATE pending SET requested_by = NULL WHERE rid = '{rid}'"
        ));
    }

    fn storage(&self, rid: &str) -> PathBuf {
        self.home
            .join("storage")
            .join(rid.trim_start_matches("rad:"))
    }

    /// Store an identity document naming `delegates` at `refs/rad/id`, with a
    /// `main` branch in each delegate namespace. Returns the commit ID.
    fn identity(&self, rid: &str, delegates: &[&str]) -> String {
        identity_storage(&self.root.0, &self.home, rid, delegates)
    }
}

fn run(command: &mut Command) -> Run {
    let output = command.output().expect("run registry");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let envelope = serde_json::from_str(&stdout).expect("JSON envelope");
    Run {
        code: output.status.code(),
        stdout,
        envelope,
        stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    }
}

fn error(code: &str, retryable: bool, run: &Run) {
    assert_eq!(run.envelope["ok"], false, "{}", run.stdout);
    assert_eq!(run.envelope["error"]["code"], code, "{}", run.stdout);
    assert_eq!(
        run.envelope["error"]["retryable"], retryable,
        "{}",
        run.stdout
    );
    let keys = run.envelope["error"]
        .as_object()
        .expect("error object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(keys, ["code", "message", "retryable"]);
}

#[test]
fn add_success_envelope_and_journal_are_exact_and_repeat_is_idempotent() {
    let site = Site::new("add-success");

    let first = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(first.code, Some(0));
    assert_eq!(
        first.stdout,
        format!(
            "{{\"command\":\"add\",\"ok\":true,\"rid\":\"{RID}\",\"registered\":false,\"added\":true,\"reconcile\":null,\"error\":null}}\n"
        )
    );
    assert_eq!(
        first.stderr,
        format!(
            "{{\"event\":\"registry-request\",\"via\":\"cli\",\"action\":\"add\",\"rid\":\"{RID}\",\"signer_nid\":\"{NID}\",\"ok\":true,\"error_code\":null,\"client\":null,\"user_agent\":null}}\n"
        )
    );
    let (recorded, pending) = site.rows();
    assert_eq!(recorded, [RID]);
    assert_eq!(
        (pending[0].0.as_str(), pending[0].1.as_deref()),
        (RID, Some(NID))
    );

    let repeated = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(repeated.code, Some(0));
    assert_eq!(repeated.envelope["added"], false);
    assert_eq!(repeated.envelope["registered"], false);
    assert_eq!(site.rows(), (recorded, pending));
    assert!(site.rad_calls().is_empty());
}

#[test]
fn add_during_another_signers_unverified_add_fails_retryably_without_reconciling() {
    let site = Site::new("add-other-signer");
    let first = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(first.code, Some(0), "{}", first.stdout);
    let before = site.rows();

    let refused = site.run(&["add", RID, "--signer", OTHER_NID]);

    assert_eq!(refused.code, Some(1));
    assert_eq!(
        refused.stdout,
        format!(
            "{{\"command\":\"add\",\"ok\":false,\"rid\":\"{RID}\",\"registered\":false,\"added\":false,\"reconcile\":null,\"error\":{{\"code\":\"unverified-add\",\"message\":\"another signer's add of this repository is not yet verified\",\"retryable\":true}}}}\n"
        )
    );
    assert_eq!(
        refused.stderr,
        format!(
            "{{\"event\":\"registry-request\",\"via\":\"cli\",\"action\":\"add\",\"rid\":\"{RID}\",\"signer_nid\":\"{OTHER_NID}\",\"ok\":false,\"error_code\":\"unverified-add\",\"client\":null,\"user_agent\":null}}\n"
        )
    );
    assert_eq!(site.rows(), before);
    assert!(site.rad_calls().is_empty());
}

#[test]
fn attached_reconcile_that_retains_work_leaves_add_successful() {
    let site = Site::new("add-retained");

    let added = site.run(&["add", RID, "--signer", NID]);

    assert_eq!(added.code, Some(0), "{}", added.stdout);
    assert_eq!(added.envelope["ok"], true);
    assert_eq!(added.envelope["error"], serde_json::Value::Null);
    let reconcile = &added.envelope["reconcile"];
    assert_eq!(reconcile["command"], "reconcile");
    assert_eq!(reconcile["ok"], true);
    assert_eq!(reconcile["outcomes"][0]["result"], "pending");
    assert_eq!(
        reconcile["outcomes"][0]["error"]["code"],
        "policy-apply-failed"
    );
    assert_eq!(
        reconcile["totals"],
        serde_json::json!({"selected": 1, "completed": 0, "pending": 1, "rejected": 0})
    );
    assert_eq!(added.journal()["ok"], true);
    assert_eq!(added.journal()["via"], "cli");
    assert_eq!(
        site.rad_calls(),
        [format!("seed --scope all --no-fetch {RID}")]
    );
    assert_eq!(site.rows().1.len(), 1);
}

#[test]
fn attached_reconcile_stopping_failure_fails_add_and_remove_but_keeps_their_facts() {
    let site = Site::new("attached-stop");
    site.pending_removal(OTHER_RID);
    fs::create_dir(site.storage(OTHER_RID)).expect("create removable storage");
    site.pending_removal(LAST_RID);
    let external = site.root.0.join("external");
    fs::create_dir(&external).expect("create external directory");
    std::os::unix::fs::symlink(&external, site.storage(LAST_RID)).expect("redirect storage");

    let added = site.run(&["add", RID, "--signer", NID]);

    assert_eq!(added.code, Some(1), "{}", added.stdout);
    error("unsafe-storage", false, &added);
    assert_eq!(added.envelope["registered"], false);
    assert_eq!(added.envelope["added"], true);
    assert_eq!(
        added.envelope["reconcile"],
        serde_json::json!({
            "command": "reconcile",
            "ok": false,
            "rid": null,
            "busy": false,
            "outcomes": [
                {"rid": OTHER_RID, "action": "remove", "result": "removed", "error": null},
                {"rid": RID, "action": "add", "result": "pending", "error": {
                    "code": "policy-apply-failed",
                    "message": "cannot establish allow/all native policy: Radicle command exited with exit status: 21: ",
                    "retryable": true,
                }},
            ],
            "totals": {"selected": 3, "completed": 1, "pending": 2, "rejected": 0},
            "error": added.envelope["error"],
        })
    );
    let journal = added.journal();
    assert_eq!(journal["ok"], false);
    assert_eq!(journal["via"], "cli");
    assert_eq!(journal["error_code"], "unsafe-storage");
    assert!(site.rows().0.contains(&RID.to_owned()));
    assert!(!site.storage(OTHER_RID).exists());

    site.sql(&format!("DELETE FROM pending WHERE rid = '{RID}'"));
    site.identity(RID, &[NID]);
    let removed = site.run(&["remove", RID, "--signer", NID]);

    assert_eq!(removed.code, Some(1), "{}", removed.stdout);
    error("unsafe-storage", false, &removed);
    assert_eq!(removed.envelope["registered"], false);
    assert_eq!(removed.envelope["removed"], true);
    assert_eq!(
        removed.envelope["reconcile"],
        serde_json::json!({
            "command": "reconcile",
            "ok": false,
            "rid": null,
            "busy": false,
            "outcomes": [
                {"rid": RID, "action": "remove", "result": "removed", "error": null},
            ],
            "totals": {"selected": 2, "completed": 1, "pending": 1, "rejected": 0},
            "error": removed.envelope["error"],
        })
    );
    assert_eq!(removed.journal()["error_code"], "unsafe-storage");
    assert!(!site.rows().0.contains(&RID.to_owned()));
    assert!(!site.storage(RID).exists());
    assert!(site.storage(LAST_RID).is_symlink());
}

#[test]
fn stopped_reconcile_reports_the_outcomes_it_completed() {
    let site = Site::new("stopped");
    site.pending_removal(OTHER_RID);
    fs::create_dir(site.storage(OTHER_RID)).expect("create removable storage");
    site.pending_removal(RID);
    let external = site.root.0.join("external");
    fs::create_dir(&external).expect("create external directory");
    std::os::unix::fs::symlink(&external, site.storage(RID)).expect("redirect storage");

    let reconciled = site.run(&["reconcile"]);

    assert_eq!(reconciled.code, Some(1), "{}", reconciled.stdout);
    assert_eq!(
        reconciled.stdout,
        format!(
            "{{\"command\":\"reconcile\",\"ok\":false,\"rid\":null,\"busy\":false,\"outcomes\":[{{\"rid\":\"{OTHER_RID}\",\"action\":\"remove\",\"result\":\"removed\",\"error\":null}}],\"totals\":{{\"selected\":2,\"completed\":1,\"pending\":1,\"rejected\":0}},\"error\":{{\"code\":\"unsafe-storage\",\"message\":\"RID storage is redirected or is not a directory\",\"retryable\":false}}}}\n"
        )
    );
    assert_eq!(
        site.rad_calls(),
        [format!("unseed {OTHER_RID}"), format!("unseed {RID}")]
    );
    assert!(!site.storage(OTHER_RID).exists());
    assert!(site.storage(RID).is_symlink());
    let pending = site.rows().1;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, RID);
}

#[test]
fn a_missing_profile_or_rad_leaves_work_pending() {
    let site = Site::new("misconfigured");
    let missing_home = site.root.0.join("missing-profile");
    let missing_rad = site.root.0.join("missing-bin/rad");
    let run = |home: &std::path::Path, rad: &std::path::Path, arguments: &[&str]| {
        let mut command = Command::new(binary());
        command.args([
            "--ledger",
            site.ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            home.to_str().expect("UTF-8 profile"),
            "--rad",
            rad.to_str().expect("UTF-8 rad"),
        ]);
        run(command.args(arguments))
    };

    let removed = run(&missing_home, &site.rad, &["remove", RID, "--signer", NID]);
    assert_eq!(removed.code, Some(0), "{}", removed.stdout);
    assert_eq!(
        removed.stdout,
        format!(
            "{{\"command\":\"remove\",\"ok\":true,\"rid\":\"{RID}\",\"registered\":false,\"removed\":false,\"reconcile\":{{\"command\":\"reconcile\",\"ok\":true,\"rid\":null,\"busy\":false,\"outcomes\":[],\"totals\":{{\"selected\":0,\"completed\":0,\"pending\":0,\"rejected\":0}},\"error\":null}},\"error\":null}}\n"
        )
    );

    for (home, rad) in [(&missing_home, &site.rad), (&site.home, &missing_rad)] {
        let added = run(home, rad, &["add", RID, "--signer", NID]);

        assert_eq!(added.code, Some(0), "{}", added.stdout);
        assert_eq!(added.envelope["ok"], true);
        assert_eq!(added.envelope["error"], serde_json::Value::Null);
        let reconcile = &added.envelope["reconcile"];
        assert_eq!(reconcile["ok"], true, "{}", added.stdout);
        assert_eq!(reconcile["outcomes"][0]["rid"], RID);
        assert_eq!(reconcile["outcomes"][0]["result"], "pending");
        assert_eq!(
            reconcile["outcomes"][0]["error"]["code"],
            "radicle-command-failed"
        );
        assert_eq!(reconcile["outcomes"][0]["error"]["retryable"], true);
        assert_eq!(
            reconcile["totals"],
            serde_json::json!({"selected": 1, "completed": 0, "pending": 1, "rejected": 0})
        );
        assert_eq!(added.journal()["ok"], true);
        assert_eq!(added.journal()["via"], "cli");
    }
    let status = run(&missing_home, &site.rad, &["status", RID]);
    assert_eq!(status.code, Some(1), "{}", status.stdout);
    assert_eq!(status.envelope["ok"], false);
    assert_eq!(status.envelope["status"], serde_json::Value::Null);
    assert_eq!(status.envelope["error"]["code"], "radicle-command-failed");
    assert_eq!(status.envelope["error"]["retryable"], true);

    assert!(site.rad_calls().is_empty());
    assert!(!missing_home.exists());
}

#[test]
fn an_unrepresentable_timeout_is_an_unbounded_row_budget() {
    let site = Site::new("huge-timeout");
    site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);

    let reconciled = site.run(&["reconcile", "--timeout", "18446744073709551615"]);

    assert_eq!(reconciled.code, Some(0), "{}", reconciled.stdout);
    assert_eq!(reconciled.envelope["ok"], true);
    assert_eq!(
        reconciled.envelope["outcomes"][0]["error"]["code"],
        "policy-apply-failed"
    );
    assert_eq!(
        site.rad_calls(),
        [format!("seed --scope all --no-fetch {RID}")]
    );
}

#[test]
fn remove_envelopes_distinguish_authorization_and_inspection_failures() {
    let site = Site::new("remove");
    let unregistered = site.run(&["remove", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(unregistered.code, Some(0));
    assert_eq!(
        unregistered.stdout,
        format!(
            "{{\"command\":\"remove\",\"ok\":true,\"rid\":\"{RID}\",\"registered\":false,\"removed\":false,\"reconcile\":null,\"error\":null}}\n"
        )
    );

    site.recorded(RID);
    let unavailable = site.run(&["remove", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(unavailable.code, Some(1));
    error("inspection-unavailable", true, &unavailable);
    assert_eq!(
        unavailable.journal()["error_code"],
        "inspection-unavailable"
    );

    site.identity(RID, &[OTHER_NID]);
    let refused = site.run(&["remove", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(refused.code, Some(1));
    error("not-delegate", false, &refused);
    assert_eq!(refused.envelope["removed"], false);
    assert_eq!(site.rows().0, [RID]);
    assert!(site.rows().1.is_empty());
    assert!(site.rad_calls().is_empty());
}

#[test]
fn remove_by_a_delegate_marks_pending_removal() {
    let site = Site::new("remove-delegate");
    site.recorded(RID);
    site.identity(RID, &[OTHER_NID, NID]);

    let removed = site.run(&["remove", RID, "--signer", NID, "--no-reconcile"]);

    assert_eq!(removed.code, Some(0), "{}", removed.stdout);
    assert_eq!(
        removed.stdout,
        format!(
            "{{\"command\":\"remove\",\"ok\":true,\"rid\":\"{RID}\",\"registered\":false,\"removed\":true,\"reconcile\":null,\"error\":null}}\n"
        )
    );
    assert_eq!(
        removed.stderr,
        format!(
            "{{\"event\":\"registry-request\",\"via\":\"cli\",\"action\":\"remove\",\"rid\":\"{RID}\",\"signer_nid\":\"{NID}\",\"ok\":true,\"error_code\":null,\"client\":null,\"user_agent\":null}}\n"
        )
    );
    let (recorded, pending) = site.rows();
    assert!(recorded.is_empty());
    assert_eq!((pending[0].0.as_str(), &pending[0].1), (RID, &None));
}

#[test]
fn busy_reconcile_and_restore_succeed_without_native_work() {
    let site = Site::new("busy");
    site.recorded(RID);
    site.run(&["add", OTHER_RID, "--signer", NID, "--no-reconcile"]);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(site.root.0.join("ledger.sqlite3.lock"))
        .expect("open reconcile lock");
    lock.try_lock().expect("hold reconcile lock");
    let before = site.rows();

    let reconciled = site.run(&["reconcile"]);
    assert_eq!(reconciled.code, Some(0));
    assert_eq!(
        reconciled.stdout,
        "{\"command\":\"reconcile\",\"ok\":true,\"rid\":null,\"busy\":true,\"outcomes\":[],\"totals\":{\"selected\":0,\"completed\":0,\"pending\":0,\"rejected\":0},\"error\":null}\n"
    );
    assert_eq!(site.rows(), before);

    let restored = site.run(&["restore"]);
    assert_eq!(restored.code, Some(0));
    assert_eq!(
        restored.stdout,
        "{\"command\":\"restore\",\"ok\":true,\"rid\":null,\"busy\":true,\"outcomes\":[],\"totals\":{\"selected\":0,\"completed\":0,\"pending\":0,\"rejected\":0},\"error\":null}\n"
    );
    let pending = site.rows().1;
    assert_eq!(pending.len(), 2);
    assert_eq!((pending[1].0.as_str(), &pending[1].1), (RID, &None));
    assert_eq!(pending[0].1.as_deref(), Some(NID));
    assert!(site.rad_calls().is_empty());
}

#[test]
fn unsafe_or_unavailable_storage_stops_removal_and_spares_external_data() {
    let redirected = Site::new("storage-link");
    redirected.pending_removal(RID);
    let external = redirected.root.0.join("external");
    fs::create_dir(&external).expect("create external directory");
    fs::write(external.join("keep"), b"do not delete").expect("write external data");
    std::os::unix::fs::symlink(&external, redirected.storage(RID)).expect("redirect storage");
    let reconciled = redirected.run(&["reconcile"]);
    assert_eq!(reconciled.code, Some(1), "{}", reconciled.stdout);
    error("unsafe-storage", false, &reconciled);
    assert_eq!(redirected.rows().1.len(), 1);
    assert_eq!(
        fs::read(external.join("keep")).expect("external data"),
        b"do not delete"
    );
    assert!(redirected.storage(RID).is_symlink());

    let missing = Site::new("storage-missing");
    missing.pending_removal(RID);
    fs::remove_dir(missing.home.join("storage")).expect("remove storage parent");
    let reconciled = missing.run(&["reconcile"]);
    assert_eq!(reconciled.code, Some(1), "{}", reconciled.stdout);
    error("storage-failed", true, &reconciled);
    assert_eq!(missing.rows().1.len(), 1);

    let parent = Site::new("storage-parent-link");
    parent.pending_removal(RID);
    let external = parent.root.0.join("external-parent");
    let repository = external.join(RID.trim_start_matches("rad:"));
    fs::create_dir_all(&repository).expect("create external repository");
    fs::write(repository.join("keep"), b"do not delete").expect("write external data");
    fs::remove_dir(parent.home.join("storage")).expect("remove storage parent");
    std::os::unix::fs::symlink(&external, parent.home.join("storage")).expect("redirect parent");
    let reconciled = parent.run(&["reconcile"]);
    assert_eq!(reconciled.code, Some(1), "{}", reconciled.stdout);
    error("unsafe-storage", false, &reconciled);
    assert_eq!(parent.rows().1.len(), 1);
    assert_eq!(
        fs::read(repository.join("keep")).expect("external data"),
        b"do not delete"
    );
}

#[test]
fn status_envelope_reports_pending_delegates_and_url_exactly() {
    let site = Site::new("status");
    site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    let commit = site.identity(RID, &[NID]);
    let (_, pending) = site.rows();
    let connection = sqlite::open(&site.ledger).expect("open ledger");
    let mut added_at = connection
        .prepare("SELECT added_at FROM repositories")
        .expect("select added_at");
    assert_eq!(added_at.next().expect("read added_at"), sqlite::State::Row);
    let added_at: String = added_at.read(0).expect("added_at");
    let before = fs::read(&site.ledger).expect("read ledger");

    let status = site.run(&["status", RID, "--public-host", "seed.example.com"]);

    assert_eq!(status.code, Some(0), "{}", status.stdout);
    assert_eq!(
        status.stdout,
        format!(
            "{{\"command\":\"status\",\"ok\":true,\"rid\":\"{RID}\",\"status\":{{\"registered\":false,\"added_at\":\"{added_at}\",\"pending\":{{\"requested_at\":\"{}\",\"unverified\":true}},\"seeding\":null,\"delegates\":[{{\"nid\":\"{NID}\",\"branches\":{{\"refs/heads/main\":\"{commit}\"}}}}],\"url\":\"https://seed.example.com/nodes/seed.example.com/{RID}\"}},\"error\":null}}\n",
            pending[0].2
        )
    );
    assert!(status.stderr.is_empty());
    assert_eq!(fs::read(&site.ledger).expect("read ledger"), before);
    assert!(!site.home.join("node/policies.db").exists());
    assert!(site.rad_calls().is_empty());
}

#[test]
fn status_links_the_explorer_page_for_the_public_host() {
    let site = Site::new("status-explorer");
    site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);

    let status = site.run(&[
        "status",
        RID,
        "--public-host",
        "seed.example.com",
        "--explorer-url",
        "https://explorer.example.com",
    ]);

    assert_eq!(status.code, Some(0), "{}", status.stdout);
    assert_eq!(
        status.envelope["status"]["url"],
        format!("https://explorer.example.com/nodes/seed.example.com/{RID}")
    );
}

#[test]
fn an_explorer_url_must_be_an_https_origin_given_with_the_public_host() {
    let site = Site::new("status-explorer-input");
    for explorer in [
        "explorer.example.com",
        "http://explorer.example.com",
        "https://Explorer.example.com",
        "https://explorer.example.com/",
        "https://explorer.example.com?page=1",
        "https://explorer.example.com#nodes",
        "https://explorer.example.com:8443",
    ] {
        let status = site.run(&[
            "status",
            RID,
            "--public-host",
            "seed.example.com",
            "--explorer-url",
            explorer,
        ]);
        assert_eq!(status.code, Some(2), "{explorer}");
        error("invalid-option", false, &status);
        assert_eq!(status.envelope["status"], serde_json::Value::Null);
    }
    let alone = site.run(&[
        "status",
        RID,
        "--explorer-url",
        "https://explorer.example.com",
    ]);
    assert_eq!(alone.code, Some(2), "{}", alone.stdout);
    error("invalid-option", false, &alone);
    assert!(!site.ledger.exists());
}

#[test]
fn status_input_errors_exit_two_before_the_ledger_is_read() {
    let site = Site::new("status-input");
    for host in [
        "Seed.Example",
        "https://seed.example.com",
        "seed.example.com:443",
        "user@seed.example.com",
        "seed.example.com/path",
    ] {
        let status = site.run(&["status", RID, "--public-host", host]);
        assert_eq!(status.code, Some(2), "{host}");
        error("invalid-host", false, &status);
        assert_eq!(status.envelope["status"], serde_json::Value::Null);
    }
    assert!(!site.ledger.exists());
}

#[test]
fn status_has_no_target_option() {
    let site = Site::new("status-target-option");

    let refused = site.run(&["status", RID, "--target", "target.json"]);

    assert_eq!(refused.code, Some(2), "{}", refused.stdout);
    assert_eq!(refused.envelope["command"], "status");
    error("invalid-option", false, &refused);
    let message = refused.envelope["error"]["message"]
        .as_str()
        .expect("message");
    assert!(message.contains("'--target'"), "{message}");
    assert!(refused.stderr.is_empty(), "{}", refused.stderr);
    assert!(!site.ledger.exists());
}

#[test]
fn status_refuses_unsupported_or_corrupt_ledgers_without_repair() {
    let site = Site::new("status-schema");
    site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    site.sql("PRAGMA user_version = 3");
    let newer = site.run(&["status", RID]);
    assert_eq!(newer.code, Some(1));
    error("unsupported-schema", false, &newer);
    let connection = sqlite::open(&site.ledger).expect("open ledger");
    let mut version = connection.prepare("PRAGMA user_version").expect("version");
    assert_eq!(version.next().expect("read version"), sqlite::State::Row);
    assert_eq!(version.read::<i64, _>(0).expect("version"), 3);
    drop(version);
    drop(connection);

    site.sql("PRAGMA user_version = 2; UPDATE repositories SET added_at = 'yesterday'");
    let corrupt = site.run(&["status", RID]);
    assert_eq!(corrupt.code, Some(1));
    error("corrupt-state", false, &corrupt);
    assert_eq!(site.rows().0, [RID]);

    let empty = Site::new("status-empty");
    fs::write(&empty.ledger, b"").expect("create empty ledger file");
    let status = empty.run(&["status", RID]);
    assert_eq!(status.code, Some(1), "{}", status.stdout);
    error("unsupported-schema", false, &status);
    assert_eq!(fs::metadata(&empty.ledger).expect("ledger").len(), 0);
    assert!(site.rad_calls().is_empty());
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table covers every command envelope"
)]
fn parser_failures_keep_each_recognizable_command_envelope() {
    let site = Site::new("parser");
    for (arguments, keys, command) in [
        (
            &["entitle", RID][..],
            &["command", "ok", "rid", "service", "entitled", "error"][..],
            "entitle",
        ),
        (
            &["revoke"],
            &["command", "ok", "rid", "service", "revoked", "error"],
            "revoke",
        ),
        (
            &["service", "set", "ci"],
            &["command", "ok", "rid", "service", "node", "set", "error"],
            "service-set",
        ),
        (
            &["service"],
            &["command", "ok", "rid", "service", "node", "set", "error"],
            "service-set",
        ),
        (
            &["migrate", "--unexpected"],
            &["command", "ok", "rid", "version", "migrated", "error"],
            "migrate",
        ),
        (
            &["add", RID][..],
            &[
                "command",
                "ok",
                "rid",
                "registered",
                "added",
                "reconcile",
                "error",
            ][..],
            "add",
        ),
        (
            &["remove", RID],
            &[
                "command",
                "ok",
                "rid",
                "registered",
                "removed",
                "reconcile",
                "error",
            ],
            "remove",
        ),
        (
            &["status"],
            &["command", "ok", "rid", "status", "error"],
            "status",
        ),
        (
            &["reconcile", "--unexpected"],
            &[
                "command", "ok", "rid", "busy", "outcomes", "totals", "error",
            ],
            "reconcile",
        ),
        (
            &["import", "--unexpected"],
            &[
                "command", "ok", "rid", "imported", "skipped", "pending", "error",
            ],
            "import",
        ),
        (
            &["restore", "--unexpected"],
            &[
                "command", "ok", "rid", "busy", "outcomes", "totals", "error",
            ],
            "restore",
        ),
        (
            &["reconcile", "--timeout", "0"],
            &[
                "command", "ok", "rid", "busy", "outcomes", "totals", "error",
            ],
            "reconcile",
        ),
        (
            &["work", "--unexpected"],
            &[
                "command", "ok", "rid", "busy", "outcomes", "totals", "error",
            ],
            "work",
        ),
    ] {
        let failed = site.run(arguments);
        assert_eq!(failed.code, Some(2), "{arguments:?}: {}", failed.stdout);
        let actual = failed
            .envelope
            .as_object()
            .expect("envelope object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut expected = keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>();
        expected.sort();
        let mut sorted = actual.clone();
        sorted.sort();
        assert_eq!(sorted, expected, "{arguments:?}");
        assert_eq!(failed.envelope["command"], command);
        error("invalid-option", false, &failed);
        if matches!(command, "add" | "remove") {
            let journal = failed.journal();
            assert_eq!(journal["action"], command);
            assert_eq!(journal["error_code"], "invalid-option");
        } else {
            assert!(failed.stderr.is_empty(), "{}", failed.stderr);
        }
    }
    assert!(!site.ledger.exists());
}

#[test]
fn a_command_word_given_as_an_option_value_is_not_the_command() {
    let root = TempDir::new("parser-option-value");
    let home = root.0.join("profile");
    fs::create_dir(&home).expect("create profile");
    let home = home.to_str().expect("UTF-8 profile");
    for (arguments, command) in [
        (
            &["--ledger", "add", "--rad-home", home, "status"][..],
            "status",
        ),
        (
            &[
                "--ledger",
                "remove",
                "--rad-home",
                home,
                "reconcile",
                "--unexpected",
            ],
            "reconcile",
        ),
        (
            &[
                "--ledger",
                "serve",
                "--rad-home",
                home,
                "work",
                "--unexpected",
            ],
            "work",
        ),
        (
            &["--ledger", "--rad", "status", "--rad-home", home, "restore"],
            "restore",
        ),
    ] {
        let failed = run(Command::new(binary()).current_dir(&root.0).args(arguments));

        assert_eq!(failed.code, Some(2), "{arguments:?}: {}", failed.stdout);
        assert_eq!(failed.envelope["command"], command, "{arguments:?}");
        error("invalid-option", false, &failed);
        assert!(failed.stderr.is_empty(), "{arguments:?}: {}", failed.stderr);
    }
    let created = fs::read_dir(&root.0).expect("read directory").count();
    assert_eq!(created, 1, "only the profile exists");
}

#[test]
fn help_prints_usage_without_an_envelope_or_journal() {
    let site = Site::new("help");
    for arguments in [
        &["service", "set", "--help"][..],
        &["migrate", "-h"],
        &["entitle", "--help"],
        &["revoke", "--help"],
        &["service", "--help"],
        &["--help"],
        &["-h"],
        &["add", "--help"],
        &["remove", "-h"],
        &["status", "--help"],
        &["import", "--help"],
        &["serve", "--help"],
    ] {
        let output = Command::new(binary())
            .args(arguments)
            .output()
            .expect("run registry");
        let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
        assert_eq!(output.status.code(), Some(0), "{arguments:?}: {stdout}");
        assert!(
            stdout.contains("Usage: registry"),
            "{arguments:?}: {stdout}"
        );
        assert!(serde_json::from_str::<serde_json::Value>(&stdout).is_err());
        assert!(output.stderr.is_empty(), "{arguments:?}");
    }
    let output = Command::new(binary())
        .arg("--help")
        .output()
        .expect("run registry");
    let usage = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    for command in [
        "entitle",
        "revoke",
        "service",
        "migrate",
        "add",
        "remove",
        "status",
        "reconcile",
        "import",
        "restore",
        "work",
        "serve",
    ] {
        assert!(usage.contains(command), "{command}: {usage}");
    }
    let output = Command::new(binary())
        .args([
            "--ledger",
            site.ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            site.home.to_str().expect("UTF-8 profile"),
            "add",
            RID,
            "--signer",
            NID,
            "--help",
        ])
        .output()
        .expect("run registry");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());

    for arguments in [&["help"][..], &["reconcile", "--version"]] {
        let failed = site.run(arguments);
        assert_eq!(failed.code, Some(2), "{arguments:?}: {}", failed.stdout);
        assert_eq!(failed.envelope["command"], "reconcile");
        error("invalid-option", false, &failed);
    }
    assert!(!site.ledger.exists());
    assert!(site.rad_calls().is_empty());
}

#[test]
fn relative_paths_resolve_from_the_callers_directory_and_rad_home_is_ignored() {
    let site = Site::new("relative");
    let caller = site.root.0.join("caller");
    fs::create_dir(&caller).expect("create caller directory");
    fs::rename(&site.home, caller.join("selected-profile")).expect("move profile");
    fs::rename(site.rad.parent().expect("bin"), caller.join("bin")).expect("move rad");
    let poisoned = site.root.0.join("poisoned-profile");
    fs::create_dir(&poisoned).expect("create poisoned profile");

    let added = run(Command::new(binary())
        .current_dir(&caller)
        .env("RAD_HOME", &poisoned)
        .args([
            "--ledger",
            "ledger.sqlite3",
            "--rad-home",
            "selected-profile",
            "--rad",
            "bin/rad",
            "add",
            RID,
            "--signer",
            NID,
        ]));

    assert_eq!(added.code, Some(0), "{}", added.stdout);
    assert!(caller.join("ledger.sqlite3").is_file());
    assert!(!site.ledger.exists());
    let log = fs::read_to_string(caller.join("bin/rad.log")).expect("rad log");
    let selected = fs::canonicalize(caller.join("selected-profile")).expect("profile path");
    assert_eq!(
        log,
        format!("{}|seed --scope all --no-fetch {RID}\n", selected.display())
    );
    assert!(
        fs::read_dir(&poisoned)
            .expect("poisoned profile")
            .next()
            .is_none()
    );
}

/// A running `registry work` whose stdout lines arrive on a channel.
struct Worker {
    child: std::process::Child,
    lines: mpsc::Receiver<String>,
}

impl Worker {
    fn line(&self) -> serde_json::Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(10))
            .expect("worker line");
        serde_json::from_str(&line).expect("worker JSON line")
    }

    fn quiet_for(&self, duration: Duration) {
        assert!(
            self.lines.recv_timeout(duration).is_err(),
            "worker printed a line while it should have been idle"
        );
    }

    /// Send SIGTERM and return the exit code, remaining stdout lines and stderr.
    fn terminate(self) -> (Option<i32>, Vec<String>, String) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success());
        self.finish()
    }

    fn finish(self) -> (Option<i32>, Vec<String>, String) {
        let output = self.child.wait_with_output().expect("wait for worker");
        let rest = self.lines.iter().collect();
        (
            output.status.code(),
            rest,
            String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        )
    }
}

impl Site {
    fn work(&self) -> Worker {
        let mut child = Command::new(binary())
            .args([
                "--ledger",
                self.ledger.to_str().expect("UTF-8 ledger"),
                "--rad-home",
                self.home.to_str().expect("UTF-8 profile"),
                "--rad",
                self.rad.to_str().expect("UTF-8 rad"),
                "work",
                "--timeout",
                "5",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start registry work");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Worker { child, lines }
    }
}

fn outcome(rid: &str, action: &str, result: &str) -> serde_json::Value {
    serde_json::json!({"rid": rid, "action": action, "result": result, "error": null})
}

#[test]
fn work_processes_rows_in_arrival_order_until_sigterm() {
    let site = Site::new("work-order");
    site.pending_removal(LAST_RID);
    site.pending_removal(RID);
    site.sql("UPDATE pending SET requested_at = '2026-01-01T00:00:00Z'");

    let worker = site.work();
    assert_eq!(worker.line(), outcome(LAST_RID, "remove", "removed"));
    assert_eq!(worker.line(), outcome(RID, "remove", "removed"));
    let (code, rest, stderr) = worker.terminate();

    assert_eq!(code, Some(0));
    assert!(rest.is_empty(), "{rest:?}");
    assert!(stderr.is_empty(), "{stderr}");
    assert!(site.rows().1.is_empty());
    assert_eq!(
        site.rad_calls(),
        [format!("unseed {LAST_RID}"), format!("unseed {RID}")]
    );
}

#[test]
fn work_retries_a_failing_row_only_after_it_cools_down() {
    let site = Site::new("work-cooling");
    let added = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(added.code, Some(0), "{}", added.stdout);

    let worker = site.work();
    let first = worker.line();
    assert_eq!(first["rid"], RID);
    assert_eq!(first["result"], "pending");
    assert_eq!(first["error"]["code"], "policy-apply-failed");
    worker.quiet_for(Duration::from_secs(2));
    let (code, _, _) = worker.terminate();

    assert_eq!(code, Some(0));
    assert_eq!(
        site.rad_calls()
            .iter()
            .filter(|call| call.starts_with("seed "))
            .count(),
        1
    );
    assert_eq!(site.rows().1.len(), 1);
}

#[test]
fn work_waits_for_a_reconcile_lock_held_elsewhere() {
    let site = Site::new("work-lock");
    site.pending_removal(RID);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(site.root.0.join("ledger.sqlite3.lock"))
        .expect("open reconcile lock");
    lock.try_lock().expect("hold reconcile lock");

    let worker = site.work();
    worker.quiet_for(Duration::from_millis(1500));
    assert!(site.rad_calls().is_empty());
    drop(lock);

    assert_eq!(worker.line(), outcome(RID, "remove", "removed"));
    let (code, _, _) = worker.terminate();
    assert_eq!(code, Some(0));
}

#[test]
fn work_stops_with_a_work_envelope_on_unsafe_storage() {
    let site = Site::new("work-unsafe");
    site.pending_removal(RID);
    let external = site.root.0.join("external");
    fs::create_dir(&external).expect("create external directory");
    std::os::unix::fs::symlink(&external, site.storage(RID)).expect("redirect storage");

    let worker = site.work();
    let envelope = worker.line();
    let (code, rest, _) = worker.finish();

    assert_eq!(code, Some(1));
    assert!(rest.is_empty(), "{rest:?}");
    assert_eq!(envelope["command"], "work");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "unsafe-storage");
    assert_eq!(site.rows().1.len(), 1);
    assert!(external.is_dir());
}

#[test]
fn sigterm_during_a_rad_child_exits_promptly_and_keeps_the_row() {
    let site = Site::new("work-sigterm");
    write_executable(&site.rad, "#!/bin/sh\nsleep 30\n");
    let added = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(added.code, Some(0), "{}", added.stdout);

    let worker = site.work();
    thread::sleep(Duration::from_secs(1));
    let started = Instant::now();
    let (code, rest, _) = worker.terminate();

    assert_eq!(code, Some(0));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(rest.is_empty(), "{rest:?}");
    assert_eq!(site.rows().1.len(), 1);
}

#[test]
fn work_refuses_a_missing_ledger_without_creating_it_or_its_lock() {
    let site = Site::new("work-missing");

    let worker = site.work();
    let envelope = worker.line();
    let (code, rest, _) = worker.finish();

    assert_eq!(code, Some(1));
    assert!(rest.is_empty(), "{rest:?}");
    assert_eq!(envelope["command"], "work");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["busy"], false);
    assert_eq!(envelope["error"]["code"], "ledger-failed");
    assert_eq!(envelope["error"]["retryable"], true);
    assert!(!site.ledger.exists());
    assert!(!site.root.0.join("ledger.sqlite3.lock").exists());
    assert!(site.rad_calls().is_empty());
}

#[test]
fn work_with_a_zero_timeout_is_invalid_option() {
    let site = Site::new("work-zero");
    let refused = site.run(&["work", "--timeout", "0"]);
    assert_eq!(refused.code, Some(2));
    assert_eq!(refused.envelope["command"], "work");
    error("invalid-option", false, &refused);
}

#[test]
fn registered_is_false_until_the_registration_is_complete() {
    let site = Site::new("registered");

    let added = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(added.code, Some(0), "{}", added.stdout);
    assert_eq!(added.envelope["registered"], false);
    assert_eq!(added.envelope["added"], true);
    let pending = site.run(&["status", RID]);
    assert_eq!(pending.envelope["status"]["registered"], false);
    assert_eq!(pending.envelope["status"]["pending"]["unverified"], true);

    site.sql(&format!("DELETE FROM pending WHERE rid = '{RID}'"));
    let complete = site.run(&["status", RID]);
    assert_eq!(complete.envelope["status"]["registered"], true);
    assert_eq!(
        complete.envelope["status"]["pending"],
        serde_json::Value::Null
    );
    let repeated = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(repeated.envelope["registered"], true);
    assert_eq!(repeated.envelope["added"], false);
}

#[test]
fn entitle_and_revoke_envelopes_are_exact_and_report_their_change() {
    let site = Site::new("entitle");
    site.recorded(RID);
    let granted = site.run(&["entitle", RID, "ci"]);
    assert_eq!(granted.code, Some(0), "{}", granted.stdout);
    assert_eq!(
        granted.stdout,
        format!(
            "{{\"command\":\"entitle\",\"ok\":true,\"rid\":\"{RID}\",\"service\":\"ci\",\"entitled\":true,\"error\":null}}\n"
        )
    );
    assert!(granted.stderr.is_empty());
    assert_eq!(site.entitlements(), [(RID.to_owned(), "ci".to_owned())]);
    let repeated = site.run(&["entitle", RID, "ci"]);
    assert_eq!(repeated.code, Some(0));
    assert_eq!(repeated.envelope["entitled"], false);
    assert!(repeated.stderr.is_empty());
    let revoked = site.run(&["revoke", RID, "ci"]);
    assert_eq!(revoked.code, Some(0));
    assert_eq!(
        revoked.stdout,
        format!(
            "{{\"command\":\"revoke\",\"ok\":true,\"rid\":\"{RID}\",\"service\":\"ci\",\"revoked\":true,\"error\":null}}\n"
        )
    );
    assert!(revoked.stderr.is_empty());
    assert!(site.entitlements().is_empty());
    let again = site.run(&["revoke", RID, "ci"]);
    assert_eq!(
        (again.code, &again.envelope["revoked"]),
        (Some(0), &serde_json::Value::Bool(false))
    );
    assert!(again.stderr.is_empty());
    assert!(site.rad_calls().is_empty());
}

#[test]
fn entitle_refuses_an_unregistered_repository_and_accepts_a_pending_one() {
    let site = Site::new("entitle-pending");
    let added = site.run(&["add", OTHER_RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(added.code, Some(0));
    let absent = site.run(&["entitle", RID, "ci"]);
    assert_eq!(absent.code, Some(1));
    error("unregistered", false, &absent);
    assert_eq!(absent.envelope["rid"], RID);
    assert_eq!(absent.envelope["service"], "ci");
    assert_eq!(absent.envelope["entitled"], false);
    assert!(absent.stderr.is_empty());
    let pending = site.run(&["entitle", OTHER_RID, "ci"]);
    assert_eq!(pending.code, Some(0), "{}", pending.stdout);
    assert_eq!(pending.envelope["entitled"], true);
    assert_eq!(
        site.entitlements(),
        [(OTHER_RID.to_owned(), "ci".to_owned())]
    );
    let revoked = site.run(&["revoke", RID, "ci"]);
    assert_eq!(revoked.code, Some(0));
    assert_eq!(revoked.envelope["revoked"], false);
    assert!(site.rad_calls().is_empty());
}

#[test]
fn entitle_revoke_and_service_set_input_errors_exit_two_before_the_ledger_is_opened() {
    let site = Site::new("entitle-input");
    let noncanonical = format!("did:key:{}", &NID[1..]);
    for (arguments, code, rid, service) in [
        (
            &["entitle", "not-a-rid", "ci"][..],
            "invalid-rid",
            Some("not-a-rid"),
            None,
        ),
        (
            &["entitle", RID, "pages"],
            "invalid-service",
            Some(RID),
            None,
        ),
        (&["revoke", RID, "CI"], "invalid-service", Some(RID), None),
        (
            &["service", "set", "ci", "--node", NID],
            "invalid-nid",
            None,
            Some("ci"),
        ),
        (
            &["service", "set", "ci", "--node", &noncanonical],
            "invalid-nid",
            None,
            Some("ci"),
        ),
        (
            &["service", "set", "pages", "--node", DID],
            "invalid-service",
            None,
            None,
        ),
        // Invalid inputs together show the validation order.
        (
            &["entitle", "not-a-rid", "pages"],
            "invalid-rid",
            Some("not-a-rid"),
            None,
        ),
        (
            &["revoke", "not-a-rid", "ci"],
            "invalid-rid",
            Some("not-a-rid"),
            None,
        ),
        (
            &["service", "set", "pages", "--node", NID],
            "invalid-service",
            None,
            None,
        ),
    ] {
        let refused = site.run(arguments);
        assert_eq!(refused.code, Some(2), "{arguments:?}: {}", refused.stdout);
        error(code, false, &refused);
        assert_eq!(refused.envelope["rid"], serde_json::json!(rid));
        assert_eq!(refused.envelope["service"], serde_json::json!(service));
        let flag = match arguments[0] {
            "entitle" => "entitled",
            "revoke" => "revoked",
            _ => {
                assert_eq!(refused.envelope["node"], serde_json::Value::Null);
                "set"
            }
        };
        assert_eq!(refused.envelope[flag], false);
        assert!(refused.stderr.is_empty());
        assert!(!site.ledger.exists());
    }
    assert!(site.rad_calls().is_empty());
}

#[test]
fn entitle_revoke_and_service_set_never_create_a_ledger() {
    let site = Site::new("entitle-missing");
    for arguments in [
        &["entitle", RID, "ci"][..],
        &["revoke", RID, "ci"],
        &["service", "set", "ci", "--node", DID],
    ] {
        let refused = site.run(arguments);
        assert_eq!(refused.code, Some(1), "{}", refused.stdout);
        error("ledger-failed", true, &refused);
        assert_eq!(refused.envelope["service"], "ci");
        if arguments[0] == "service" {
            assert_eq!(refused.envelope["node"], DID);
        } else {
            assert_eq!(refused.envelope["rid"], RID);
        }
        assert!(refused.stderr.is_empty());
        assert!(!site.ledger.exists());
    }
    assert!(site.rad_calls().is_empty());
}

#[test]
fn service_set_records_the_node_and_reports_whether_it_changed() {
    let site = Site::new("service-set");
    let added = site.run(&["add", RID, "--signer", NID, "--no-reconcile"]);
    assert_eq!(added.code, Some(0));
    assert_eq!(site.service_node(), None);
    let set = site.run(&["service", "set", "ci", "--node", DID]);
    assert_eq!(set.code, Some(0), "{}", set.stdout);
    assert_eq!(
        set.stdout,
        format!(
            "{{\"command\":\"service-set\",\"ok\":true,\"rid\":null,\"service\":\"ci\",\"node\":\"{DID}\",\"set\":true,\"error\":null}}\n"
        )
    );
    assert!(set.stderr.is_empty());
    assert_eq!(site.service_node().as_deref(), Some(DID));
    let repeated = site.run(&["service", "set", "ci", "--node", DID]);
    assert_eq!(repeated.code, Some(0));
    assert_eq!(repeated.envelope["set"], false);
    assert!(repeated.stderr.is_empty());
    let rotated = site.run(&["service", "set", "ci", "--node", OTHER_DID]);
    assert_eq!(rotated.code, Some(0));
    assert_eq!(rotated.envelope["set"], true);
    assert!(rotated.stderr.is_empty());
    assert_eq!(site.service_node().as_deref(), Some(OTHER_DID));
    assert!(site.rad_calls().is_empty());
}

#[test]
fn migrate_moves_a_version_1_ledger_to_2_and_is_idempotent() {
    let site = Site::new("migrate");
    site.version1();
    assert_eq!(site.user_version(), 1);
    let migrated = site.run(&["migrate"]);
    assert_eq!(migrated.code, Some(0), "{}", migrated.stdout);
    assert_eq!(
        migrated.stdout,
        "{\"command\":\"migrate\",\"ok\":true,\"rid\":null,\"version\":2,\"migrated\":true,\"error\":null}\n"
    );
    assert!(migrated.stderr.is_empty());
    let again = site.run(&["migrate"]);
    assert_eq!(again.code, Some(0));
    assert_eq!(again.envelope["ok"], true);
    assert_eq!(again.envelope["version"], 2);
    assert_eq!(again.envelope["migrated"], false);
    assert!(again.stderr.is_empty());
    assert_eq!(site.user_version(), 2);
    assert!(site.rad_calls().is_empty());

    let missing = Site::new("migrate-missing");
    let refused = missing.run(&["migrate"]);
    assert_eq!(refused.code, Some(1));
    error("ledger-failed", true, &refused);
    assert_eq!(refused.envelope["version"], serde_json::Value::Null);
    assert_eq!(refused.envelope["migrated"], false);
    assert!(refused.stderr.is_empty());
    assert!(!missing.ledger.exists());
    assert!(!missing.root.0.join("ledger.sqlite3.lock").exists());

    let mut missing = Site::new("migrate-missing-parent");
    let missing_parent = missing.root.0.join("missing-parent");
    missing.ledger = missing_parent.join("ledger.sqlite3");
    let refused = missing.run(&["migrate"]);
    assert_eq!(refused.code, Some(1));
    error("ledger-failed", true, &refused);
    assert_eq!(refused.envelope["version"], serde_json::Value::Null);
    assert_eq!(refused.envelope["migrated"], false);
    assert!(refused.stderr.is_empty());
    assert!(!missing.ledger.exists());
    assert!(!missing_parent.join("ledger.sqlite3.lock").exists());
    assert!(!missing_parent.exists());
}

#[test]
fn migrate_needs_the_reconcile_lock_only_to_move_a_version_1_ledger() {
    let site = Site::new("migrate-locked");
    site.version1();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(site.root.0.join("ledger.sqlite3.lock"))
        .expect("open reconcile lock");
    lock.try_lock().expect("hold reconcile lock");
    let refused = site.run(&["migrate"]);
    assert_eq!(refused.code, Some(1));
    error("lock-failed", true, &refused);
    assert_eq!(refused.envelope["version"], serde_json::Value::Null);
    assert_eq!(refused.envelope["migrated"], false);
    assert!(refused.stderr.is_empty());
    assert_eq!(site.user_version(), 1);
    drop(lock);

    // Once migrated, a running worker holds the lock for as long as it runs,
    // and migrate still confirms the ledger without it.
    let migrated = site.run(&["migrate"]);
    assert_eq!(migrated.code, Some(0), "{:?}", migrated.envelope);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(site.root.0.join("ledger.sqlite3.lock"))
        .expect("open reconcile lock");
    lock.try_lock().expect("hold reconcile lock");
    let confirmed = site.run(&["migrate"]);
    assert_eq!(confirmed.code, Some(0), "{:?}", confirmed.envelope);
    assert_eq!(confirmed.envelope["ok"], true);
    assert_eq!(confirmed.envelope["version"], 2);
    assert_eq!(confirmed.envelope["migrated"], false);
    assert_eq!(site.user_version(), 2);
}

#[test]
fn a_version_1_ledger_refuses_every_command_and_the_worker_until_migrated() {
    let site = Site::new("migration-pending");
    site.version1();
    for arguments in [
        &["add", RID, "--signer", NID, "--no-reconcile"][..],
        &["remove", RID, "--signer", NID, "--no-reconcile"],
        &["status", RID],
        &["reconcile"],
        &["restore"],
        &["import"],
        &["entitle", RID, "ci"],
        &["revoke", RID, "ci"],
        &["service", "set", "ci", "--node", DID],
    ] {
        let refused = site.run(arguments);
        assert_eq!(refused.code, Some(1), "{arguments:?}: {}", refused.stdout);
        error("migration-pending", true, &refused);
    }
    assert_eq!(site.user_version(), 1);
    let _ = fs::remove_file(site.root.0.join("ledger.sqlite3.lock"));
    let worker = site.work();
    let envelope = worker.line();
    let (code, rest, stderr) = worker.finish();
    assert_eq!(code, Some(1));
    assert!(rest.is_empty());
    assert!(stderr.is_empty());
    assert_eq!(envelope["command"], "work");
    assert_eq!(envelope["error"]["code"], "migration-pending");
    assert!(!site.root.0.join("ledger.sqlite3.lock").exists());
    assert!(site.rad_calls().is_empty());
}
