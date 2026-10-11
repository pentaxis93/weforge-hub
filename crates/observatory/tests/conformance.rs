//! `observatory` against `contracts/conventions.md`: help, usage failures,
//! a stdout it never needs, and a signal while it counts.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use radicle::cob::cache::{COBS_DB_FILE, StoreWriter};
use registry_core::Registry;
use rustix::process::{Pid, test_kill_process};
use test_fixture::conformance::{
    SIGNALS, assert_ended_by, assert_help, assert_lost_help_is_silent, assert_usage_diagnostic,
    assert_version, send, unwritable, wait_within,
};
use test_fixture::{TempDir, git, identity_storage, write_executable};

const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const ALICE: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
const LIMIT: Duration = Duration::from_secs(8);

fn observatory() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_observatory"));
    command.env_remove("RAD_HOME").stdin(Stdio::null());
    command
}

fn stats(ledger: &Path, home: &Path, output: &Path) -> Command {
    let mut command = observatory();
    command
        .arg("stats")
        .arg("--ledger")
        .arg(ledger)
        .arg("--rad-home")
        .arg(home)
        .arg("--output")
        .arg(output);
    command
}

/// A profile with an empty COB cache, an empty ledger, and a published file
/// alone in its directory.
struct Site {
    root: TempDir,
    home: PathBuf,
    ledger: PathBuf,
    output: PathBuf,
}

impl Site {
    fn new() -> Self {
        let root = TempDir::new();
        let home = root.0.join("home");
        fs::create_dir_all(home.join("storage")).unwrap();
        fs::create_dir(home.join("cobs")).unwrap();
        let mut cache = StoreWriter::open(home.join("cobs").join(COBS_DB_FILE)).unwrap();
        cache.migrate(radicle::cob::migrate::ignore).unwrap();
        let ledger = root.0.join("ledger.sqlite3");
        Registry::open(&ledger).unwrap();
        fs::create_dir(root.0.join("published")).unwrap();
        let output = root.0.join("published/stats.json");
        fs::write(&output, "previous\n").unwrap();
        Self {
            root,
            home,
            ledger,
            output,
        }
    }

    /// Register one repository whose storage can be counted.
    fn registered_repository(&self) {
        let commit = identity_storage(&self.root.0, &self.home, RID, &[ALICE]);
        let storage = self
            .home
            .join("storage")
            .join(RID.trim_start_matches("rad:"));
        git(
            &storage,
            &[
                "update-ref",
                &format!("refs/namespaces/{ALICE}/refs/rad/sigrefs"),
                &commit,
            ],
        );
        sqlite::open(&self.ledger)
            .unwrap()
            .execute(format!(
                "INSERT INTO repositories VALUES ('{RID}', '2026-09-27T08:00:00Z')"
            ))
            .unwrap();
    }

    fn published(&self) -> Vec<String> {
        fs::read_dir(self.output.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}

#[test]
fn help_goes_to_stdout_and_exits_zero() {
    for arguments in [&["--help"][..], &["stats", "--help"]] {
        assert_help(&observatory().args(arguments).output().unwrap());
    }
    let mut help = observatory();
    help.arg("--help");
    assert_lost_help_is_silent(help);
}

#[test]
fn version_goes_to_stdout_and_exits_zero() {
    let output = observatory().arg("--version").output().unwrap();
    let commit = assert_version(&output, "observatory");
    assert!(
        commit.is_some(),
        "a build from this checkout names its commit"
    );
    let mut lost = observatory();
    lost.arg("--version");
    assert_lost_help_is_silent(lost);
}

#[test]
fn a_usage_failure_exits_two_with_a_diagnostic_and_an_empty_stdout() {
    for arguments in [
        &["almanac"][..],
        &["stats"],
        &["stats", "--no-such-option"],
        &[],
    ] {
        assert_usage_diagnostic(&observatory().args(arguments).output().unwrap());
    }
}

#[test]
fn stats_writes_nothing_to_stdout_and_succeeds_when_it_cannot_be_written() {
    let site = Site::new();
    let output = stats(&site.ledger, &site.home, &site.output)
        .stdout(unwritable())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_ne!(fs::read_to_string(&site.output).unwrap(), "previous\n");
}

#[test]
fn a_signal_while_it_counts_ends_it_by_that_signal_and_publishes_nothing() {
    for signal in SIGNALS {
        let site = Site::new();
        site.registered_repository();
        // Counting commits runs `git`, found on PATH: this one records its
        // process ID and hangs.
        let bin = site.root.0.join("bin");
        fs::create_dir(&bin).unwrap();
        write_executable(
            &bin.join("git"),
            "#!/bin/sh\necho \"$$\" > \"$0.pid\"\nexec sleep 30\n",
        );
        let path = std::env::join_paths(
            std::iter::once(bin.clone())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut child = stats(&site.ledger, &site.home, &site.output)
            .env("PATH", path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + LIMIT;
        let counting = loop {
            let pid = fs::read_to_string(bin.join("git.pid"))
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .and_then(Pid::from_raw);
            if let Some(pid) = pid {
                break pid;
            }
            assert!(Instant::now() < deadline, "the count never started");
            std::thread::sleep(Duration::from_millis(10));
        };

        let sent = Instant::now();
        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_ended_by(status, signal);
        assert!(
            sent.elapsed() < Duration::from_secs(2),
            "{:?}",
            sent.elapsed()
        );
        let mut stdout = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert_eq!(stdout, "");
        assert_eq!(stderr, "observatory: interrupted\n");
        assert_eq!(fs::read_to_string(&site.output).unwrap(), "previous\n");
        assert_eq!(site.published(), ["stats.json"]);
        assert!(test_kill_process(counting).is_err(), "git survived");
    }
}
