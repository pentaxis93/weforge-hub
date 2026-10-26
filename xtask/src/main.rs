use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, ExitCode, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

mod check_seed;
mod check_versions;
mod git;
mod macos;
mod native;
mod stamp;
mod tag;
mod tags;
#[cfg(test)]
mod testing;
mod versions;

const USAGE: &str = concat!(
    "usage: cargo xtask check-macos, ",
    "cargo xtask check-seed [--url ORIGIN] [--rid RID] [--stats URL] [--expect releases/X.Y.Z], ",
    "cargo xtask check-versions [--main REF], ",
    "cargo xtask tag [--commit COMMIT] [--main REF], ",
    "or cargo xtask registry-native [TEST ARGUMENTS]"
);

fn command_output(command: &mut Command, timeout: Duration) -> Result<Output, String> {
    let description = format!("{command:?}");
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run {description}: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("cannot capture stdout from {description}"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("cannot capture stderr from {description}"))?;
    let stdout_worker = thread::spawn(move || {
        let mut stdout = stdout;
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_worker = thread::spawn(move || {
        let mut stderr = stderr;
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_worker.join();
                let _ = stderr_worker.join();
                return Err(format!(
                    "command timed out after {} seconds: {description}",
                    timeout.as_secs()
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_worker.join();
                let _ = stderr_worker.join();
                return Err(format!("cannot wait for {description}: {error}"));
            }
        }
    };
    let stdout = stdout_worker
        .join()
        .map_err(|_| format!("stdout reader panicked for {description}"))?
        .map_err(|error| format!("cannot read stdout from {description}: {error}"))?;
    let stderr = stderr_worker
        .join()
        .map_err(|_| format!("stderr reader panicked for {description}"))?
        .map_err(|error| format!("cannot read stderr from {description}: {error}"))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn first_version_line(program: &str) -> Result<String, String> {
    let output = command_output(
        Command::new(program).arg("--version"),
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        return Err(format!("{program} --version exited {}", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_owned)
        .ok_or_else(|| format!("{program} --version returned no output"))
}

/// The exit code for a child's `status`, so a command exits as Cargo did.
fn exit_code(status: ExitStatus) -> ExitCode {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

pub(crate) fn metadata(root: &Path, offline: bool) -> Result<Value, String> {
    let mut command = Command::new(cargo());
    command
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(root);
    if offline {
        command.arg("--offline");
    }
    let output = command_output(&mut command, Duration::from_mins(1))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("cannot parse cargo metadata: {error}"))
}

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments.next();
    match command.as_deref().and_then(OsStr::to_str) {
        Some("check-macos") => macos::check(arguments),
        Some("check-seed") => check_seed::check(arguments),
        Some("check-versions") => check_versions::check(arguments),
        Some("tag") => tag::tag(arguments),
        Some("registry-native") => native::registry(arguments),
        _ => {
            match command {
                Some(command) => {
                    eprintln!("unknown command {}; {USAGE}", command.to_string_lossy());
                }
                None => eprintln!("{USAGE}"),
            }
            ExitCode::from(2)
        }
    }
}
