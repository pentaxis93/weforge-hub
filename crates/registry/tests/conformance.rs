//! `registry` against `contracts/conventions.md`: help, usage failures,
//! signals and undeliverable results for its commands, and the service
//! rules for `work` and `serve`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::process::{Pid, test_kill_process};
use serde_json::Value;
use test_fixture::conformance::{
    SIGNALS, Signal, Stream, assert_ended_by, assert_help, assert_lost_help_is_silent,
    assert_undelivered_result_fails, assert_usage_diagnostic, assert_version, send, spawn_blocked,
    unwritable, wait_within,
};
use test_fixture::{identity_storage, write_executable};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
/// Longer than a command's budget, and far shorter than a hung test.
const LIMIT: Duration = Duration::from_secs(8);
/// Long enough for a quick command to finish its work and block on a write.
const SETTLE: Duration = Duration::from_millis(500);

/// A profile, a ledger path and a `rad` stand-in that exits 0.
struct Site {
    root: PathBuf,
    home: PathBuf,
    ledger: PathBuf,
    rad: PathBuf,
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Site {
    fn new(name: &str) -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "registry-conformance-{name}-{}-{serial}",
            std::process::id()
        ));
        let home = root.join("profile");
        fs::create_dir_all(home.join("storage")).expect("create storage");
        fs::create_dir_all(home.join("node")).expect("create node directory");
        fs::create_dir(root.join("bin")).expect("create bin");
        let site = Self {
            ledger: root.join("ledger.sqlite3"),
            rad: root.join("bin/rad"),
            home,
            root,
        };
        write_executable(&site.rad, "#!/bin/sh\nexit 0\n");
        site
    }

    /// Make every `rad` call record its process ID and then hang.
    fn rad_hangs(&self) {
        write_executable(
            &self.rad,
            "#!/bin/sh\necho \"$$\" > \"$(dirname \"$0\")/rad.pid\"\nexec sleep 30\n",
        );
    }

    /// The process ID of the hanging `rad`, once it has started.
    fn hanging_rad(&self) -> Pid {
        let path = self.rad.with_file_name("rad.pid");
        let deadline = Instant::now() + LIMIT;
        loop {
            let pid = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .and_then(Pid::from_raw);
            if let Some(pid) = pid {
                return pid;
            }
            assert!(Instant::now() < deadline, "rad was never started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_registry"));
        command
            .args([
                "--ledger",
                self.ledger.to_str().expect("UTF-8 ledger"),
                "--rad-home",
                self.home.to_str().expect("UTF-8 profile"),
                "--rad",
                self.rad.to_str().expect("UTF-8 rad"),
            ])
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn sql(&self, sql: &str) {
        sqlite::open(&self.ledger)
            .expect("open ledger")
            .execute(sql)
            .expect("execute ledger SQL");
    }

    /// Register `RID` with no pending work, without running `rad`.
    fn registered(&self) {
        let added = self
            .command(&["add", RID, "--signer", NID, "--no-reconcile"])
            .output()
            .expect("run registry add");
        assert_eq!(added.status.code(), Some(0), "{added:?}");
        self.sql("DELETE FROM pending");
    }

    /// Prepare the site so that `command` runs `rad`, and return its
    /// arguments.
    fn interruptible(&self, command: &str) -> Vec<&'static str> {
        match command {
            "add" => vec!["add", RID, "--signer", NID],
            "remove" => {
                self.registered();
                identity_storage(&self.root, &self.home, RID, &[NID]);
                vec!["remove", RID, "--signer", NID]
            }
            "reconcile" => {
                self.registered();
                self.sql(&format!(
                    "DELETE FROM repositories; \
                     INSERT INTO pending VALUES ('{RID}', NULL, '2026-01-01T00:00:00Z')"
                ));
                vec!["reconcile"]
            }
            "restore" => {
                self.registered();
                vec!["restore"]
            }
            other => panic!("{other} runs no rad"),
        }
    }
}

fn envelope(stdout: &str) -> Value {
    assert_eq!(stdout.lines().count(), 1, "one result document: {stdout}");
    serde_json::from_str(stdout).expect("a JSON envelope")
}

fn read(stream: Option<impl std::io::Read>) -> String {
    let mut text = String::new();
    stream
        .expect("a piped stream")
        .read_to_string(&mut text)
        .expect("read the stream");
    text
}

/// The closed list: the program's codes, which the HTTP API shares, and the
/// API's own.
#[test]
fn every_code_is_kebab_case() {
    for code in registry_api::ErrorCode::ALL {
        assert!(
            conventions::code::is_kebab(code.as_str()),
            "{}",
            code.as_str()
        );
    }
}

#[test]
fn help_goes_to_stdout_and_exits_zero() {
    let site = Site::new("help");
    assert_help(&site.command(&["--help"]).output().expect("run registry"));
    for command in [
        "entitle",
        "revoke",
        "service",
        "migrate",
        "add",
        "remove",
        "status",
        "import",
        "reconcile",
        "restore",
        "work",
        "serve",
    ] {
        let output = site
            .command(&[command, "--help"])
            .output()
            .expect("run registry");
        assert_help(&output);
    }
    assert_lost_help_is_silent(site.command(&["--help"]));
    assert_lost_help_is_silent(site.command(&["status", "--help"]));
    assert!(!site.ledger.exists());
}

#[test]
fn version_goes_to_stdout_without_the_other_options() {
    let bare = Command::new(env!("CARGO_BIN_EXE_registry"))
        .arg("--version")
        .output()
        .expect("run registry");
    let commit = assert_version(&bare, "registry");
    assert!(
        commit.is_some(),
        "a build from this checkout names its commit"
    );

    // An operator who appends --version to a full command line gets the
    // same line, and nothing is touched.
    let site = Site::new("version");
    site.rad_hangs();
    let given = site.command(&["--version"]).output().expect("run registry");
    assert_version(&given, "registry");
    assert_eq!(given.stdout, bare.stdout);
    assert!(!site.ledger.exists());
    assert!(!site.rad.with_file_name("rad.pid").exists(), "rad was run");

    let mut lost = Command::new(env!("CARGO_BIN_EXE_registry"));
    lost.arg("--version");
    assert_lost_help_is_silent(lost);
}

#[test]
fn a_usage_failure_exits_two_in_the_commands_own_envelope() {
    let site = Site::new("usage");
    for command in [
        "entitle",
        "revoke",
        "migrate",
        "add",
        "remove",
        "status",
        "import",
        "reconcile",
        "restore",
        "work",
    ] {
        let output = site
            .command(&[command, "--no-such-option"])
            .output()
            .expect("run registry");
        assert_eq!(output.status.code(), Some(2), "{command}: {output:?}");
        let envelope = envelope(&String::from_utf8(output.stdout).expect("UTF-8 stdout"));
        assert_eq!(envelope["command"], command);
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], "invalid-option");
    }
    let output = site
        .command(&["service", "--no-such-option"])
        .output()
        .expect("run registry service");
    assert_eq!(output.status.code(), Some(2));
    let service = envelope_of(&output.stdout);
    assert_eq!(service["command"], "service-set");
    assert_eq!(service["error"]["code"], "invalid-option");
    // No command can be identified: the contract names the reconcile envelope.
    let output = Command::new(env!("CARGO_BIN_EXE_registry"))
        .arg("--no-such-option")
        .output()
        .expect("run registry");
    assert_eq!(output.status.code(), Some(2));
    let unidentified = envelope(&String::from_utf8(output.stdout).expect("UTF-8 stdout"));
    assert_eq!(unidentified["command"], "reconcile");
    assert_eq!(unidentified["error"]["code"], "invalid-option");
    // A service has no result document: a diagnostic, and nothing on stdout.
    let output = site
        .command(&["serve", "--no-such-option"])
        .output()
        .expect("run registry");
    assert_usage_diagnostic(&output);
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("error: "));
}

#[test]
fn each_signal_ends_an_interrupted_command_by_that_signal_and_leaves_no_child() {
    for command in ["add", "remove", "reconcile", "restore"] {
        for signal in SIGNALS {
            let site = Site::new("signal");
            let arguments = site.interruptible(command);
            site.rad_hangs();
            let mut child = site.command(&arguments).spawn().expect("start registry");
            let rad = site.hanging_rad();

            let sent = Instant::now();
            send(&child, signal);
            let status = wait_within(&mut child, LIMIT);

            assert_ended_by(status, signal);
            assert!(
                sent.elapsed() < Duration::from_secs(2),
                "{command} {signal:?}: {:?}",
                sent.elapsed()
            );
            let envelope = envelope(&read(child.stdout.take()));
            assert_eq!(envelope["command"], command, "{signal:?}");
            assert_eq!(envelope["ok"], false, "{command} {signal:?}");
            assert_eq!(
                envelope["error"]["code"], "interrupted",
                "{command} {signal:?}"
            );
            assert!(
                test_kill_process(rad).is_err(),
                "{command} {signal:?}: rad survived the command"
            );
        }
    }
}

/// A supervisor that stops a unit signals every process in it, so the
/// signal reaches `rad` as well as the command.
#[test]
fn a_signal_that_also_reaches_the_child_still_ends_the_command_by_that_signal() {
    for signal in SIGNALS {
        let site = Site::new("signal-unit");
        let arguments = site.interruptible("reconcile");
        site.rad_hangs();
        let mut child = site.command(&arguments).spawn().expect("start registry");
        let rad = site.hanging_rad();

        rustix::process::kill_process(rad, signal).expect("signal rad");
        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_ended_by(status, signal);
        // Whether the command saw its child fail or its own signal first,
        // it wrote one envelope and left no child.
        let envelope = envelope(&read(child.stdout.take()));
        assert_eq!(envelope["command"], "reconcile");
        assert!(test_kill_process(rad).is_err(), "{signal:?}: rad survived");
    }
}

/// A journal that has gone away: what goes to stderr is lost, and nothing
/// else changes.
#[test]
fn an_audit_line_or_event_that_cannot_be_written_changes_no_outcome() {
    let site = Site::new("stderr-lost");
    let added = site
        .command(&["add", RID, "--signer", NID, "--no-reconcile"])
        .stderr(unwritable())
        .output()
        .expect("run registry add");
    assert_eq!(added.status.code(), Some(0), "{added:?}");
    assert_eq!(envelope_of(&added.stdout)["added"], true);

    let failed = Site::new("stderr-lost-serve");
    let served = serve(&failed)
        .stderr(unwritable())
        .output()
        .expect("run registry serve");
    assert_eq!(served.status.code(), Some(1), "{served:?}");
}

#[test]
fn an_interrupted_add_still_reports_the_add_it_committed() {
    let site = Site::new("committed");
    site.rad_hangs();
    let mut child = site
        .command(&["add", RID, "--signer", NID])
        .spawn()
        .expect("start registry");
    site.hanging_rad();

    send(&child, Signal::TERM);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::TERM);
    let envelope = envelope(&read(child.stdout.take()));
    assert_eq!(envelope["added"], true);
    assert_eq!(envelope["reconcile"]["error"]["code"], "interrupted");
    let audit: Value = serde_json::from_str(&read(child.stderr.take())).expect("an audit line");
    assert_eq!(audit["action"], "add");
    assert_eq!(audit["error_code"], "interrupted");
    let status = site
        .command(&["status", RID])
        .output()
        .expect("run registry status");
    let status = envelope_of(&status.stdout);
    assert_eq!(status["status"]["pending"]["unverified"], true);
}

fn envelope_of(stdout: &[u8]) -> Value {
    envelope(std::str::from_utf8(stdout).expect("UTF-8 stdout"))
}

/// `status` and `import` run no child and finish at once, so the signal
/// finds them delivering their result. Without a node the site has no policy
/// store, so `import`'s ordinary result here is its `policy-read-failed`
/// envelope.
#[test]
fn a_finished_command_blocked_on_its_result_delivers_it_and_ends_by_the_signal() {
    for (arguments, code) in [
        (&["status", RID][..], Value::Null),
        (&["import"], Value::from("policy-read-failed")),
    ] {
        for signal in SIGNALS {
            let site = Site::new("finished");
            site.registered();
            let (mut child, unread) = spawn_blocked(site.command(arguments), Stream::Stdout);
            std::thread::sleep(SETTLE);

            send(&child, signal);
            std::thread::sleep(SETTLE);
            let envelope = envelope(&unread.drain());
            let status = wait_within(&mut child, LIMIT);

            assert_ended_by(status, signal);
            assert_eq!(envelope["command"], arguments[0]);
            assert_eq!(
                envelope["error"]["code"], code,
                "{arguments:?} {signal:?}: {envelope}"
            );
        }
    }
}

/// `import` is absent: it succeeds only against a node's policy store, which
/// the native suite has and this one does not.
#[test]
fn a_result_that_cannot_be_written_fails_a_command_that_succeeded() {
    for arguments in [
        &["add", RID, "--signer", NID, "--no-reconcile"][..],
        &["entitle", RID, "ci"],
        &["service", "set", "ci", "--node", DID],
        &["migrate"],
        &["status", RID],
        &["reconcile"],
        &["restore"],
        &["remove", RID, "--signer", NID, "--no-reconcile"],
    ] {
        let site = Site::new("undelivered");
        if arguments[0] != "add" {
            site.registered();
            identity_storage(&site.root, &site.home, RID, &[NID]);
        }
        let stderr = assert_undelivered_result_fails(site.command(arguments), "registry");
        if arguments[0] == "entitle" {
            let again = site
                .command(&["entitle", RID, "ci"])
                .output()
                .expect("run entitle again");
            assert_eq!(again.status.code(), Some(0));
            assert_eq!(envelope_of(&again.stdout)["entitled"], false);
        }
        if matches!(arguments[0], "add" | "remove") {
            let audit: Value = serde_json::from_str(stderr.lines().next().expect("an audit line"))
                .expect("audit JSON");
            assert_eq!(audit["ok"], true, "the work was done: {stderr}");
        }
    }
    // The work is not rolled back: the caller asks again and finds it done.
    let site = Site::new("undelivered-kept");
    assert_undelivered_result_fails(
        site.command(&["add", RID, "--signer", NID, "--no-reconcile"]),
        "registry",
    );
    let again = site
        .command(&["add", RID, "--signer", NID, "--no-reconcile"])
        .output()
        .expect("run registry add");
    assert_eq!(envelope_of(&again.stdout)["added"], false);
}

#[test]
fn a_command_that_was_already_failing_keeps_its_status_when_its_result_is_lost() {
    let site = Site::new("undelivered-failing");
    for (arguments, code) in [
        (&["status", "not-a-rid"][..], 2),
        (&["status", RID], 1),
        (&["import"], 1),
    ] {
        let output = site
            .command(arguments)
            .stdout(unwritable())
            .output()
            .expect("run registry");
        assert_eq!(output.status.code(), Some(code), "{arguments:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
    }
}

fn work(site: &Site) -> Command {
    site.command(&["work", "--timeout", "5"])
}

#[test]
fn each_signal_stops_work_with_exit_zero() {
    for signal in SIGNALS {
        let site = Site::new("work-stop");
        site.registered();
        let mut child = work(&site).spawn().expect("start registry work");
        std::thread::sleep(SETTLE);

        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(0), "{signal:?}: {status:?}");
        assert_eq!(read(child.stdout.take()), "");
        assert_eq!(read(child.stderr.take()), "");
    }
}

/// A worker whose stdout has closed fails only when it has an outcome to
/// write.
#[test]
fn an_idle_worker_with_an_unwritable_stdout_still_stops_with_exit_zero() {
    let site = Site::new("work-idle-unwritable");
    site.registered();
    let mut child = work(&site)
        .stdout(unwritable())
        .spawn()
        .expect("start registry work");
    std::thread::sleep(SETTLE);

    send(&child, Signal::TERM);
    let status = wait_within(&mut child, LIMIT);

    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_eq!(read(child.stderr.take()), "");
}

#[test]
fn work_stops_with_exit_one_when_an_outcome_cannot_be_written() {
    let site = Site::new("work-unwritable");
    site.registered();
    site.sql(&format!(
        "DELETE FROM repositories; \
         INSERT INTO pending VALUES ('{RID}', NULL, '2026-01-01T00:00:00Z')"
    ));
    let mut child = work(&site)
        .stdout(unwritable())
        .spawn()
        .expect("start registry work");

    let status = wait_within(&mut child, LIMIT);

    assert_eq!(status.code(), Some(1));
    let event: Value = serde_json::from_str(&read(child.stderr.take())).expect("one event");
    assert_eq!(event["event"], "work-failed");
    assert!(
        event["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("cannot write to stdout: ")),
        "{event}"
    );
}

#[test]
fn work_whose_stopping_failure_cannot_be_written_reports_it_as_an_event() {
    let site = Site::new("work-envelope-unwritable");
    let mut child = work(&site)
        .stdout(unwritable())
        .spawn()
        .expect("start registry work");

    let status = wait_within(&mut child, LIMIT);

    assert_eq!(status.code(), Some(1));
    let event: Value = serde_json::from_str(&read(child.stderr.take())).expect("one event");
    assert_eq!(event["event"], "work-failed");
}

#[test]
fn work_that_has_failed_exits_one_when_a_signal_follows() {
    for signal in SIGNALS {
        // No ledger: the worker fails at once, and blocks reporting it.
        let site = Site::new("work-failed-then-signal");
        let (mut child, unread) = spawn_blocked(work(&site), Stream::Stdout);
        std::thread::sleep(SETTLE);

        send(&child, signal);
        std::thread::sleep(SETTLE);
        let envelope = envelope(&unread.drain());
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(1), "{signal:?}: {status:?}");
        assert_eq!(envelope["command"], "work");
        assert_eq!(envelope["error"]["code"], "ledger-failed");
    }
}

#[test]
fn work_whose_shutdown_fails_exits_one_with_its_envelope() {
    let site = Site::new("work-shutdown-fails");
    site.registered();
    let mut child = work(&site).spawn().expect("start registry work");
    std::thread::sleep(SETTLE);
    // Another process holds the ledger: the worker's next look at it waits,
    // which no signal interrupts, and then fails.
    let holder = sqlite::open(&site.ledger).expect("open ledger");
    holder.execute("BEGIN EXCLUSIVE").expect("hold the ledger");
    std::thread::sleep(Duration::from_millis(1500));

    send(&child, Signal::TERM);
    let status = wait_within(&mut child, LIMIT);
    holder.execute("ROLLBACK").expect("release the ledger");

    assert_eq!(status.code(), Some(1), "{status:?}");
    let envelope = envelope(&read(child.stdout.take()));
    assert_eq!(envelope["command"], "work");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "ledger-contention");
}

fn serve(site: &Site) -> Command {
    site.command(&[
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--public-host",
        "seed.example.com",
    ])
}

#[test]
fn serve_that_has_failed_exits_one_when_a_signal_follows() {
    for signal in SIGNALS {
        // No ledger: the service fails before it listens, and blocks
        // reporting it.
        let site = Site::new("serve-failed-then-signal");
        let (mut child, unread) = spawn_blocked(serve(&site), Stream::Stderr);
        std::thread::sleep(SETTLE);

        send(&child, signal);
        std::thread::sleep(SETTLE);
        let stderr = unread.drain();
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(1), "{signal:?}: {status:?}");
        let event: Value = serde_json::from_str(&stderr).expect("one event");
        assert_eq!(event["event"], "registry-failed");
        assert_eq!(read(child.stdout.take()), "");
    }
}

#[test]
fn serve_whose_runtime_cannot_start_exits_one_when_a_signal_follows() {
    for signal in SIGNALS {
        // With four descriptors the Tokio runtime cannot be built, which is
        // before Tokio can handle a signal. The service still observes the
        // stop, so the signal does not end it before it reports the failure.
        let site = Site::new("serve-no-runtime-then-signal");
        let serve = serve(&site);
        let mut starved = Command::new("sh");
        starved
            .args(["-c", "ulimit -n 4 && exec \"$@\"", "sh"])
            .arg(serve.get_program())
            .args(serve.get_args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let (mut child, unread) = spawn_blocked(starved, Stream::Stderr);
        std::thread::sleep(SETTLE);

        send(&child, signal);
        std::thread::sleep(SETTLE);
        let stderr = unread.drain();
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(1), "{signal:?}: {status:?}");
        let event: Value = serde_json::from_str(&stderr).expect("one event");
        assert_eq!(event["event"], "registry-failed");
        let error = event["error"].as_str().expect("an error message");
        assert!(error.starts_with("cannot start the runtime: "), "{error}");
    }
}

#[test]
fn serve_that_fails_without_a_signal_exits_one_with_its_event() {
    // A service without a ledger fails before it listens. With a readable
    // stderr and no signal it ends with exit status 1 too: the event is the
    // failure report, signal or none.
    let site = Site::new("serve-failed");
    let output = serve(&site).output().expect("run registry serve");
    assert_eq!(output.status.code(), Some(1));
    let event: Value = serde_json::from_slice(&output.stderr).expect("one event");
    assert_eq!(event["event"], "registry-failed");
    assert!(Path::new(&site.root).exists());
}
