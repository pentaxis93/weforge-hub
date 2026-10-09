//! `radicle-status-bridge` against `contracts/conventions.md`: help, usage
//! failures, its failure line and the responder's signal rule.

#![allow(clippy::unwrap_used)]

use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use test_fixture::conformance::{
    SIGNALS, assert_ended_by, assert_help, assert_lost_help_is_silent, assert_usage_diagnostic,
    send, wait_within,
};

const LIMIT: Duration = Duration::from_secs(8);

fn bridge() -> Command {
    Command::new(env!("CARGO_BIN_EXE_radicle-status-bridge"))
}

/// Start the bridge on one end of a connection, as the service manager
/// does, and return the other end.
fn connected() -> (Child, UnixStream) {
    let (client, served) = UnixStream::pair().unwrap();
    let child = bridge()
        .args(["--upstream", "/nonexistent/control.sock"])
        .stdin(Stdio::from(OwnedFd::from(served)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (child, client)
}

fn read(mut stream: impl std::io::Read) -> String {
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    text
}

#[test]
fn help_goes_to_stdout_and_exits_zero() {
    for flag in ["--help", "-h"] {
        assert_help(&bridge().arg(flag).output().unwrap());
    }
    let mut help = bridge();
    help.arg("--help");
    assert_lost_help_is_silent(help);
}

#[test]
fn a_usage_failure_exits_two_with_a_diagnostic_and_an_empty_stdout() {
    for (arguments, reason) in [
        (
            &["--no-such-option"][..],
            "unknown option: --no-such-option",
        ),
        (&["--upstream"], "--upstream requires a path"),
    ] {
        let output = bridge().args(arguments).output().unwrap();
        assert_usage_diagnostic(&output);
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("radicle-status-bridge: {reason}\n")
        );
    }
}

#[test]
fn a_multiline_usage_reason_is_printable_and_prefixed_on_every_line() {
    let output = bridge().arg("--bad\nline\u{1b}[31m").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr
            .lines()
            .all(|line| line.starts_with("radicle-status-bridge: ")),
        "every diagnostic line must carry the program prefix: {stderr:?}"
    );
    assert!(
        !stderr.as_bytes().contains(&0x1b),
        "ESC must be made printable"
    );
    assert!(
        stderr.contains("\nradicle-status-bridge: line?[31m"),
        "the reason's second line must be its own prefixed line: {stderr:?}"
    );
}

#[test]
fn a_failure_is_one_line_naming_the_program_and_answers_nothing() {
    let (mut child, mut client) = connected();
    client.write_all(b"{\"command\":\"shutdown\"}\n").unwrap();

    let status = wait_within(&mut child, LIMIT);

    assert_eq!(status.code(), Some(1));
    assert_eq!(
        read(child.stderr.take().unwrap()),
        "radicle-status-bridge: only status and config are permitted\n"
    );
    assert_eq!(read(child.stdout.take().unwrap()), "");
    assert_eq!(read(client), "", "a rejected request gets no reply");
}

#[test]
fn each_signal_ends_the_responder_by_that_signal_with_nothing_written() {
    for signal in SIGNALS {
        // No request is sent, so the bridge is waiting for one.
        let (client, served) = UnixStream::pair().unwrap();
        // Reset inherited ignored signals so this test checks default dispositions.
        let mut child = Command::new("env")
            .args([
                "--default-signal=INT,TERM",
                env!("CARGO_BIN_EXE_radicle-status-bridge"),
            ])
            .args(["--upstream", "/nonexistent/control.sock"])
            .stdin(Stdio::from(OwnedFd::from(served)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));

        send(&child, signal);
        let status = wait_within(&mut child, LIMIT);

        assert_ended_by(status, signal);
        assert_eq!(read(child.stderr.take().unwrap()), "");
        assert_eq!(read(child.stdout.take().unwrap()), "");
        assert_eq!(read(client), "", "{signal:?}: no reply on the connection");
    }
}
