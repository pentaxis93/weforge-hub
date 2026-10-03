//! What the tests of `contracts/conventions.md` share: sending a signal to
//! one process, reading how a process ended, and standard streams that
//! cannot be written or that block.

use std::io::{ErrorKind, PipeReader, Read as _, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, kill_process};

pub use rustix::process::Signal;

/// The two signals the conventions cover.
pub const SIGNALS: [Signal; 2] = [Signal::INT, Signal::TERM];

/// Send `signal` to `child` alone, not to its process group.
pub fn send(child: &Child, signal: Signal) {
    kill_process(Pid::from_child(child), signal).expect("send the signal");
}

/// Wait for `child` to end. One that is still running after `limit` is
/// killed, and the test fails.
pub fn wait_within(child: &mut Child, limit: Duration) -> ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("poll the process") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process was still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Assert that `signal` ended the process: the wait status, not an exit
/// status of 128 plus the signal's number.
pub fn assert_ended_by(status: ExitStatus, signal: Signal) {
    assert_eq!(
        (status.signal(), status.code()),
        (Some(signal.as_raw()), None),
        "the process must be ended by {signal:?}: {status:?}"
    );
}

/// A stream that cannot be written: a pipe whose reader is already gone.
pub fn unwritable() -> Stdio {
    let (reader, writer) = std::io::pipe().expect("create a pipe");
    drop(reader);
    Stdio::from(writer)
}

/// Which standard stream a test replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// The reading end of a pipe that was full when the process started, so
/// that the process blocks on its first write to that stream.
pub struct FullPipe {
    reader: PipeReader,
    filler: usize,
}

/// Start `command` with `stream` attached to a full pipe that nobody reads.
/// The command is consumed, so that the process holds the only writing end.
pub fn spawn_blocked(mut command: Command, stream: Stream) -> (Child, FullPipe) {
    let (reader, mut writer) = std::io::pipe().expect("create a pipe");
    let flags = fcntl_getfl(&writer).expect("read the pipe's flags");
    fcntl_setfl(&writer, flags | OFlags::NONBLOCK).expect("make the pipe non-blocking");
    let mut filler = 0;
    loop {
        match writer.write(&[b' '; 4096]) {
            Ok(count) => filler += count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => panic!("fill the pipe: {error}"),
        }
    }
    // The flag belongs to the open pipe, which the process inherits: its
    // writes must block, not fail.
    fcntl_setfl(&writer, flags).expect("make the pipe blocking again");
    match stream {
        Stream::Stdout => command.stdout(writer),
        Stream::Stderr => command.stderr(writer),
    };
    let child = command.spawn().expect("start the process");
    (child, FullPipe { reader, filler })
}

impl FullPipe {
    /// Read the pipe until the process closes it, which unblocks its
    /// writes, and return what the process wrote.
    pub fn drain(mut self) -> String {
        let mut bytes = Vec::new();
        self.reader.read_to_end(&mut bytes).expect("read the pipe");
        String::from_utf8(bytes.split_off(self.filler)).expect("UTF-8 output")
    }
}

/// Assert that `output` is requested help: on stdout, with exit status 0
/// and nothing on stderr.
pub fn assert_help(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(!output.stdout.is_empty(), "help goes to stdout: {output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// Run `command`, which asks for help, with a stdout that cannot be written,
/// as `--help | head` leaves it, and assert that it still exits 0 and says
/// nothing: lost help changes no outcome and is no panic.
pub fn assert_lost_help_is_silent(mut command: Command) {
    let output = command
        .stdout(unwritable())
        .stderr(Stdio::piped())
        .output()
        .expect("run the command");
    drop(command);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// Assert that `output` is the usage failure of a program without a result
/// document: exit status 2, a diagnostic on stderr and nothing on stdout.
pub fn assert_usage_diagnostic(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!output.stderr.is_empty(), "{output:?}");
}

/// Run `command`, which would succeed, with a stdout that cannot be
/// written, and assert that it exits 1 and that the last line on its stderr
/// is `<program>: cannot write the result: <reason>`. Returns the stderr.
pub fn assert_undelivered_result_fails(mut command: Command, program: &str) -> String {
    let output = command
        .stdout(unwritable())
        .stderr(Stdio::piped())
        .output()
        .expect("run the command");
    drop(command);
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let last = stderr.lines().last().unwrap_or_default();
    assert!(
        last.starts_with(&format!("{program}: cannot write the result: ")),
        "{stderr}"
    );
    stderr
}
