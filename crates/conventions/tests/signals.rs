//! The rules of `contracts/conventions.md` that only a process can show. A
//! command ends by the signal, within its budget; an observer is not ended
//! at all; and a result that cannot be written is a failure. The wait
//! status is what the tests read, not an exit number.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use test_fixture::conformance::{
    SIGNALS, Signal, Stream, assert_ended_by, assert_undelivered_result_fails, send, spawn_blocked,
    wait_within,
};
use weforge_conventions::Ending;

/// More than the budget, and far less than a test that hangs.
const LIMIT: Duration = Duration::from_secs(8);
/// Long enough for a signal to be handled and a blocked write to block.
const SETTLE: Duration = Duration::from_millis(300);

/// A program of `tests/programs`, which Cargo builds as an example beside
/// this test's own executable.
fn program(name: &str) -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let path = test
        .parent()
        .and_then(|deps| deps.parent())
        .unwrap()
        .join("examples")
        .join(name);
    assert!(path.is_file(), "{} is not built", path.display());
    path
}

fn command(doing: &str) -> Command {
    let mut command = Command::new(program("conventions-command"));
    command
        .arg(doing)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Read the program's first diagnostic, written once its handlers are
/// installed, and return the rest of its stderr.
fn ready(child: &mut Child, program: &str) -> BufReader<std::process::ChildStderr> {
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert_eq!(line, format!("{program}: ready\n"));
    stderr
}

/// Assert that the process ended when the budget ran out: not before it,
/// and without waiting for anything else.
fn assert_within_the_budget(sent: Instant) {
    let elapsed = sent.elapsed();
    assert!(elapsed + SETTLE >= Ending::BUDGET, "{elapsed:?}");
    assert!(
        elapsed < Ending::BUDGET + Duration::from_secs(1),
        "{elapsed:?}"
    );
}

fn rest(mut stream: impl std::io::Read) -> String {
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    text
}

#[test]
fn one_signal_ends_a_working_command_by_that_signal_after_its_report() {
    for signal in SIGNALS {
        let mut child = command("working").spawn().unwrap();
        let _stderr = ready(&mut child, "command");

        let sent = Instant::now();
        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_ended_by(status, signal);
        assert!(sent.elapsed() < Duration::from_secs(1), "{signal:?}");
        assert_eq!(rest(child.stdout.take().unwrap()), "interrupted\n");
    }
}

#[test]
fn a_signal_handled_as_the_command_ends_still_ends_it_by_that_signal() {
    for (signal, name) in [(Signal::INT, "INT"), (Signal::TERM, "TERM")] {
        for _ in 0..20 {
            let output = command("signalled-as-it-ends").arg(name).output().unwrap();
            assert_ended_by(output.status, signal);
        }
    }
}

#[test]
fn a_command_that_no_signal_reaches_exits_as_it_chose() {
    let output = command("finished").output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"result\n");

    let output = command("unknown").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_result_that_cannot_be_written_fails_a_command_that_succeeded() {
    let stderr = assert_undelivered_result_fails(command("finished"), "command");
    assert!(stderr.starts_with("command: ready\n"), "{stderr}");
}

#[test]
fn a_report_nobody_reads_does_not_outlast_the_budget() {
    let (mut child, _unread) = spawn_blocked(command("working"), Stream::Stdout);
    let _stderr = ready(&mut child, "command");

    let sent = Instant::now();
    send(&child, Signal::TERM);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::TERM);
    assert_within_the_budget(sent);
}

#[test]
fn a_finished_command_blocked_on_its_result_is_ended_within_the_budget() {
    let (mut child, _unread) = spawn_blocked(command("finished"), Stream::Stdout);
    let _stderr = ready(&mut child, "command");
    std::thread::sleep(SETTLE);

    let sent = Instant::now();
    send(&child, Signal::INT);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::INT);
    assert_within_the_budget(sent);
}

#[test]
fn a_finished_command_whose_result_is_then_read_delivers_it_and_ends_by_the_signal() {
    let (mut child, unread) = spawn_blocked(command("finished"), Stream::Stdout);
    let _stderr = ready(&mut child, "command");
    std::thread::sleep(SETTLE);

    // No pause here: the signal is pending on the process before its
    // blocked write can return.
    send(&child, Signal::TERM);
    let written = unread.drain();
    let status = wait_within(&mut child, LIMIT);

    assert_eq!(written, "result\n");
    assert_ended_by(status, Signal::TERM);
}

#[test]
fn a_cleanup_that_never_returns_does_not_outlast_the_budget() {
    let mut child = command("cleaning-up").spawn().unwrap();
    let mut stderr = ready(&mut child, "command");

    let sent = Instant::now();
    send(&child, Signal::INT);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::INT);
    assert_within_the_budget(sent);
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert_eq!(line, "command: cleaning up\n");
}

#[test]
fn a_second_signal_during_the_shutdown_ends_the_command_at_once_by_the_second() {
    for (first, second) in [
        (Signal::INT, Signal::TERM),
        (Signal::TERM, Signal::INT),
        // Ctrl-C pressed twice.
        (Signal::INT, Signal::INT),
    ] {
        let mut child = command("cleaning-up").spawn().unwrap();
        let mut stderr = ready(&mut child, "command");
        send(&child, first);
        let mut line = String::new();
        stderr.read_line(&mut line).unwrap();
        assert_eq!(line, "command: cleaning up\n");

        let sent = Instant::now();
        send(&child, second);
        let status = wait_within(&mut child, LIMIT);

        assert_ended_by(status, second);
        assert!(
            sent.elapsed() < Duration::from_secs(1),
            "{:?}",
            sent.elapsed()
        );
    }
}

#[test]
fn a_committed_command_finishes_whatever_signals_follow() {
    for (first, further) in [(Signal::TERM, Signal::INT), (Signal::INT, Signal::INT)] {
        let mut child = command("committed").spawn().unwrap();
        let mut stderr = ready(&mut child, "command");
        let mut line = String::new();
        stderr.read_line(&mut line).unwrap();
        assert_eq!(line, "command: committed\n");

        // Neither the further signal nor the end of the budget ends a
        // command that has committed: it exits as it chose.
        let sent = Instant::now();
        send(&child, first);
        std::thread::sleep(Duration::from_millis(100));
        send(&child, further);
        let status = wait_within(&mut child, LIMIT);

        assert_eq!(status.code(), Some(0), "{first:?} {further:?}: {status:?}");
        assert!(sent.elapsed() > Ending::BUDGET, "{:?}", sent.elapsed());
    }
}

#[test]
fn a_commit_after_a_signal_is_refused_and_the_signal_ends_the_command() {
    let output = command("commit-refused").output().unwrap();
    assert_ended_by(output.status, Signal::TERM);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "command: ready\ncommand: refused\n"
    );
}

#[test]
fn a_commit_refused_by_a_stop_from_within_leaves_the_policy_armed() {
    let mut child = command("commit-refused-within").spawn().unwrap();
    let mut stderr = ready(&mut child, "command");
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert_eq!(line, "command: refused\n");

    // The command is still one that a signal ends: the first starts the
    // shutdown, and a further one ends it at once.
    send(&child, Signal::TERM);
    std::thread::sleep(Duration::from_millis(100));
    let sent = Instant::now();
    send(&child, Signal::INT);
    let status = wait_within(&mut child, LIMIT);

    assert_ended_by(status, Signal::INT);
    assert!(
        sent.elapsed() < Duration::from_secs(1),
        "{:?}",
        sent.elapsed()
    );
}

#[test]
fn a_signal_does_not_end_an_observer_which_exits_as_it_chooses() {
    for (choice, code) in [("done", 0), ("failed", 1)] {
        // Once both have been handled the observer reports SIGTERM,
        // whichever came first.
        for (first, further, reported) in [
            (Signal::INT, None, Signal::INT),
            (Signal::TERM, None, Signal::TERM),
            (Signal::INT, Some(Signal::TERM), Signal::TERM),
            (Signal::TERM, Some(Signal::INT), Signal::TERM),
            (Signal::INT, Some(Signal::INT), Signal::INT),
        ] {
            let mut child = Command::new(program("conventions-observer"))
                .arg(choice)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let stderr = ready(&mut child, "observer");

            send(&child, first);
            if let Some(further) = further {
                std::thread::sleep(Duration::from_millis(100));
                send(&child, further);
            }
            let status = wait_within(&mut child, LIMIT);

            assert_eq!(status.code(), Some(code), "{choice} {first:?}: {status:?}");
            assert_eq!(
                rest(stderr),
                format!("observer: stopped by signal Some({})\n", reported.as_raw())
            );
        }
    }
}
