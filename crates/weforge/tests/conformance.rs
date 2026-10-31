//! `weforge` against `contracts/conventions.md`: help, usage failures,
//! signals and undeliverable reports for its commands, and the service rules
//! for the node runner until it becomes the node.

#![allow(clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use support::seed::{self, NativeControl, Seed};
use support::*;
use test_fixture::conformance::{
    SIGNALS, Signal, Stream, assert_ended_by, assert_help, assert_lost_help_is_silent,
    assert_undelivered_result_fails, assert_version, send, spawn_blocked, unwritable, wait_within,
};

/// Longer than a command's budget, and far shorter than a hung test.
const LIMIT: Duration = Duration::from_secs(8);
/// Long enough for a command that fails in its checks to block on a write.
const SETTLE: Duration = Duration::from_millis(500);

fn read(stream: Option<impl std::io::Read>) -> String {
    let mut text = String::new();
    stream.unwrap().read_to_string(&mut text).unwrap();
    text
}

/// The one report on `stdout`.
fn report(stdout: &str) -> Value {
    assert_eq!(stdout.lines().count(), 1, "one result document: {stdout}");
    serde_json::from_str(stdout).unwrap()
}

fn piped(f: &Fixture, arguments: &[&str]) -> Command {
    let mut command = f.command();
    command
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + LIMIT;
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn help_and_version_go_to_stdout_and_exit_zero() {
    let f = Fixture::new();
    for arguments in [
        &["--help"][..],
        &["init", "--help"],
        &["remove", "--help"],
        &["status", "--help"],
        &["tools", "--help"],
    ] {
        assert_help(&f.cli(arguments));
    }
    let commit = assert_version(&f.cli(&["--version"]), "weforge");
    assert!(
        commit.is_some(),
        "a build from this checkout names its commit"
    );
    assert_lost_help_is_silent(piped(&f, &["--help"]));
    assert_lost_help_is_silent(piped(&f, &["--version"]));
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
}

#[test]
fn a_usage_failure_exits_two_with_an_invalid_input_report() {
    let f = Fixture::new();
    for arguments in [
        &["init", "--no-such-option"][..],
        &["remove", "--no-such-option"],
        &["status", "--no-such-option"],
        &["tools", "--no-such-option"],
        &["node-runner"],
        &["no-such-command"],
        &[],
    ] {
        let out = f.cli(arguments);
        let report = json(&out, 2, "invalid-input");
        assert_eq!(report["status"], "error", "{arguments:?}");
        assert!(out.stderr.is_empty(), "{arguments:?}: {out:?}");
    }
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
}

/// Each command, invoked so that it fails in its first checks: the signal
/// finds it delivering its ordinary result, which is that failure.
const FAILING_AT_ONCE: [(&[&str], &str); 6] = [
    (
        &["init", "--existing", "not-a-rid", "--json"],
        "invalid-input",
    ),
    (&["remove", "--json"], "not-git"),
    (&["remove", "not-a-rid", "--json"], "invalid-input"),
    (&["status", "--json"], "not-git"),
    (&["status", "not-a-rid", "--json"], "invalid-input"),
    (&["tools", "--json"], "missing-prerequisite"),
];

#[test]
fn a_command_blocked_on_its_report_delivers_it_and_ends_by_the_signal() {
    for signal in SIGNALS {
        for (arguments, code) in FAILING_AT_ONCE {
            let f = Fixture::new();
            let mut command = piped(&f, arguments);
            if arguments[0] == "tools" {
                // `tools` fails at once only where it finds no Git.
                command.env("PATH", f.temp.path().join("weforge-tools"));
            }
            let (mut child, unread) = spawn_blocked(command, Stream::Stdout);
            std::thread::sleep(SETTLE);

            send(&child, signal);
            std::thread::sleep(SETTLE);
            let report = report(&unread.drain());
            let status = wait_within(&mut child, LIMIT);

            assert_ended_by(status, signal);
            assert_eq!(report["error"]["code"], code, "{arguments:?}: {report}");
        }
    }
}

#[test]
fn a_report_nobody_reads_does_not_outlast_the_budget() {
    let f = Fixture::new();
    let (mut child, _unread) = spawn_blocked(
        piped(&f, &["init", "--existing", "not-a-rid", "--json"]),
        Stream::Stdout,
    );
    std::thread::sleep(SETTLE);

    let sent = Instant::now();
    send(&child, Signal::TERM);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::TERM);
    assert!(
        sent.elapsed() >= Duration::from_secs(4),
        "{:?}",
        sent.elapsed()
    );
}

#[test]
fn a_report_that_cannot_be_written_fails_a_command_that_succeeded() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let nid = alice.did.trim_start_matches("did:key:").to_owned();
    let seed = Seed::start();
    seed.script(seed::registering(&nid));
    f.use_registry(&seed.config());
    let _native = NativeControl::start(&profile, &nid);
    let arguments = ["init", "--alias", "alice", "--json"];
    assert_undelivered_result_fails(
        {
            let mut command = piped(&f, &arguments);
            command.current_dir(&root);
            command
        },
        "weforge",
    );

    // Nothing is rolled back: the same command finds the setup complete.
    assert!(f.parent.join("my-project/.git").is_dir());
    let again = f
        .command()
        .current_dir(&root)
        .args(arguments)
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(0), "{again:?}");
    assert_eq!(
        report(&String::from_utf8(again.stdout).unwrap())["status"],
        "ready"
    );
}

#[test]
fn a_command_that_was_already_failing_keeps_its_status_when_its_report_is_lost() {
    let f = Fixture::new();
    for (arguments, code) in [
        (&["init", "--existing", "not-a-rid", "--json"][..], 2),
        (&["remove", "--json"], 1),
        (&["status", "--json"], 1),
        (&["status", "rad:not-a-rid"], 2),
    ] {
        let out = piped(&f, arguments).stdout(unwritable()).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{arguments:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
    }
}

/// A profile whose node the fixture's `rad` reports as running or stopped.
fn runner_profile(f: &Fixture, node_running: bool) -> PathBuf {
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    if node_running {
        fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    }
    profile
}

fn runner(f: &Fixture, profile: &Path) -> Command {
    piped(f, &["node-runner", "--profile", profile.to_str().unwrap()])
}

/// Replace the fixture's `radicle-node` with one that records the process
/// it runs in and then stays.
fn node_that_stays(f: &Fixture) {
    script(
        &f.temp.path().join("weforge-tools/radicle-node"),
        "if [ \"$1\" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi\n\
         echo \"$$\" > \"$RAD_HOME/.node-pid\"\nexec sleep 30",
    );
}

#[test]
fn each_signal_stops_a_watching_runner_with_exit_zero_and_launches_no_node() {
    for signal in SIGNALS {
        let f = Fixture::new();
        let profile = runner_profile(&f, true);
        node_that_stays(&f);
        let mut child = runner(&f, &profile).spawn().unwrap();
        // The runner starts the artifact daemon once it has seen the node.
        wait_for(&profile.join(ARTIFACT_RUNNING));

        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(0), "{signal:?}: {status:?}");
        assert_eq!(read(child.stderr.take()), "");
        assert_eq!(read(child.stdout.take()), "");
        assert!(!profile.join(".node-pid").exists(), "a node was launched");
        assert!(
            profile.join(ARTIFACT_RUNNING).exists(),
            "the artifact daemon stays with the service manager"
        );
    }
}

#[test]
fn a_stop_request_before_the_final_check_launches_no_node() {
    for signal in SIGNALS {
        let f = Fixture::new();
        let profile = runner_profile(&f, false);
        node_that_stays(&f);
        // A socket the stopped node left: the runner waits a second for it
        // to go before it would launch the node, and the signal arrives in
        // that wait or before it.
        drop(std::os::unix::net::UnixListener::bind(profile.join("node/control.sock")).unwrap());
        let mut child = runner(&f, &profile).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));

        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(0), "{signal:?}: {status:?}");
        assert_eq!(read(child.stderr.take()), "");
        assert!(!profile.join(".node-pid").exists(), "a node was launched");
    }
}

#[test]
fn after_the_exec_the_process_is_the_node_and_owns_its_signals() {
    let f = Fixture::new();
    let profile = runner_profile(&f, false);
    node_that_stays(&f);
    let mut child = runner(&f, &profile).spawn().unwrap();
    wait_for(&profile.join(".node-pid"));
    // The node wrote its own process ID: it is the process the runner was.
    let deadline = Instant::now() + LIMIT;
    let node = loop {
        if let Ok(pid) = fs::read_to_string(profile.join(".node-pid"))
            .unwrap()
            .trim()
            .parse::<u32>()
        {
            break pid;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(node, child.id());

    // The runner's handlers did not survive the exec: the node's own
    // disposition decides, and this stand-in keeps the default.
    send(&child, Signal::TERM);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::TERM);
    assert_eq!(read(child.stderr.take()), "");
}

#[test]
fn a_runner_that_has_failed_exits_one_when_a_signal_follows() {
    for signal in SIGNALS {
        let f = Fixture::new();
        // No profile: the runner fails at once, and blocks reporting it.
        let missing = f.home.join(".radicle");
        let (mut child, unread) = spawn_blocked(runner(&f, &missing), Stream::Stderr);
        std::thread::sleep(SETTLE);

        send(&child, signal);
        std::thread::sleep(SETTLE);
        let stderr = unread.drain();
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(1), "{signal:?}: {status:?}");
        let event: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(event["event"], "node-runner-failed");
        assert_eq!(event["code"], "state-conflict");
        assert_eq!(read(child.stdout.take()), "");
    }
}

#[test]
fn a_runner_event_has_its_members_in_the_contracts_order() {
    let f = Fixture::new();
    let out = runner(&f, &f.home.join(".radicle")).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.starts_with(
            "{\"event\":\"node-runner-failed\",\"code\":\"state-conflict\",\"error\":\""
        ),
        "{stderr}"
    );
    assert_eq!(stderr.lines().count(), 1);
}
