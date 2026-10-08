//! Bounded, argv-safe child execution. Output is captured. A native
//! diagnostic reaches a report only where its caller names it, sanitized and
//! bounded: the failures of `rad init` and of Git's commands are the callers
//! that do.
use crate::report::Error;
use conventions::Stop;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub struct ProcessOutput {
    pub status: ExitStatus,
    pub stdout: String,
    /// What the command wrote to stderr, decoded lossily. Never copy it into
    /// a report without `report::sanitize` and a length bound.
    pub stderr: String,
}
pub struct Processes {
    pub(crate) tools: BTreeMap<String, std::path::PathBuf>,
    pub variables: BTreeMap<OsString, OsString>,
    /// The program's one stop request: the command's ending records the
    /// signal in it, and every bounded wait reads it.
    pub stop: Stop,
    pub probe_timeout: Duration,
}
impl Processes {
    #[must_use]
    pub fn new(home: &Path) -> Self {
        let mut variables = BTreeMap::new();
        variables.insert("PATH".into(), std::env::var_os("PATH").unwrap_or_default());
        variables.insert("HOME".into(), home.as_os_str().to_owned());
        variables.insert(
            "XDG_CONFIG_HOME".into(),
            home.join(".config").into_os_string(),
        );
        variables.insert(
            "XDG_STATE_HOME".into(),
            home.join(".local/state").into_os_string(),
        );
        variables.insert("RAD_HOME".into(), home.join(".radicle").into_os_string());
        variables.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        variables.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        variables.insert("GIT_PAGER".into(), "cat".into());
        Self {
            tools: BTreeMap::new(),
            variables,
            stop: Stop::new(),
            probe_timeout: Duration::from_secs(10),
        }
    }
    pub(crate) fn check_cancelled(&self) -> Result<(), Error> {
        cancellation(&self.stop)
    }
    /// Run Git with the selected executable and bounded probe timeout.
    ///
    /// # Errors
    ///
    /// Returns `state-conflict` when the Git path is not UTF-8. Passes through Git
    /// discovery errors (`missing-prerequisite`, `interrupted`) and `Self::execute`
    /// errors.
    pub fn git(&self, cwd: &Path, args: &[&str]) -> Result<ProcessOutput, Error> {
        let program = self.git_program()?;
        self.execute(
            cwd,
            program
                .to_str()
                .ok_or_else(|| crate::state::conflict("Git path is not UTF-8."))?,
            args,
            self.probe_timeout,
        )
    }
    fn git_program(&self) -> Result<std::path::PathBuf, Error> {
        if let Some(path) = self.tools.get("git") {
            return Ok(path.clone());
        }
        crate::tools::discover_git(
            self.variables
                .get(std::ffi::OsStr::new("PATH"))
                .map(std::ffi::OsString::as_os_str)
                .unwrap_or_default(),
            self,
        )
    }
    /// Run a native command with bounded time and captured output.
    ///
    /// # Errors
    ///
    /// Passes through command execution errors: `missing-prerequisite` when the
    /// executable is absent, `tool-failed` for spawn, capture, timeout, output or
    /// child cleanup failures, and `interrupted` on cancellation. A completed
    /// command with a nonzero exit status is returned as output.
    pub fn execute(
        &self,
        cwd: &Path,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<ProcessOutput, Error> {
        self.execute_command(
            &WorkingDirectory::Path(cwd),
            program,
            args,
            timeout,
            Input::Null,
            &self.variables,
        )
    }
    pub(crate) fn execute_with_stdin_file(
        &self,
        cwd: &Path,
        program: &str,
        args: &[&str],
        timeout: Duration,
        input: &Path,
    ) -> Result<ProcessOutput, Error> {
        self.execute_command(
            &WorkingDirectory::Path(cwd),
            program,
            args,
            timeout,
            Input::File(input),
            &self.variables,
        )
    }
    /// Run a native command with the supplied bytes on standard input.
    ///
    /// # Errors
    ///
    /// Passes through command execution errors: `missing-prerequisite` when the
    /// executable is absent, `tool-failed` for input, spawn, capture, timeout,
    /// output or child cleanup failures, and `interrupted` on cancellation. A
    /// completed command with a nonzero exit status is returned as output.
    pub fn execute_with_input(
        &self,
        cwd: &Path,
        program: &str,
        args: &[&str],
        timeout: Duration,
        input: &[u8],
    ) -> Result<ProcessOutput, Error> {
        self.execute_command(
            &WorkingDirectory::Path(cwd),
            program,
            args,
            timeout,
            Input::Bytes(input),
            &self.variables,
        )
    }
    pub(crate) fn execute_with_variable(
        &self,
        cwd: &Path,
        program: &str,
        args: &[&str],
        timeout: Duration,
        key: &std::ffi::OsStr,
        value: &std::ffi::OsStr,
    ) -> Result<ProcessOutput, Error> {
        let mut variables = self.variables.clone();
        variables.insert(key.to_owned(), value.to_owned());
        self.execute_command(
            &WorkingDirectory::Path(cwd),
            program,
            args,
            timeout,
            Input::Null,
            &variables,
        )
    }
    /// Launch Git from the held directory, without resolving its pathname again.
    pub(crate) fn git_in_directory(
        &self,
        directory: &std::fs::File,
        args: &[&str],
        index: Option<&Path>,
    ) -> Result<ProcessOutput, Error> {
        let mut variables = self.variables.clone();
        if let Some(index) = index {
            variables.insert("GIT_INDEX_FILE".into(), index.as_os_str().to_owned());
        }
        self.execute_command(
            &WorkingDirectory::Descriptor(directory),
            self.git_program()?
                .to_str()
                .ok_or_else(|| crate::state::conflict("Git path is not UTF-8."))?,
            args,
            self.probe_timeout,
            Input::Null,
            &variables,
        )
    }
    #[expect(
        clippy::too_many_lines,
        reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
    )]
    fn execute_command(
        &self,
        cwd: &WorkingDirectory<'_>,
        program: &str,
        args: &[&str],
        timeout: Duration,
        input: Input<'_>,
        variables: &BTreeMap<OsString, OsString>,
    ) -> Result<ProcessOutput, Error> {
        self.check_cancelled()?;
        let stdin = match input {
            Input::Null => Stdio::null(),
            Input::File(path) => Stdio::from(std::fs::File::open(path).map_err(|error| {
                Error::new(
                    crate::report::ErrorCode::ToolFailed,
                    format!("Could not open native input: {error}"),
                )
            })?),
            Input::Bytes(_) => Stdio::piped(),
        };
        let selected = self
            .tools
            .get(program)
            .map_or_else(|| std::ffi::OsStr::new(program), |p| p.as_os_str());
        let mut command = Command::new(selected);
        match cwd {
            WorkingDirectory::Path(path) => {
                command.current_dir(path);
            }
            WorkingDirectory::Descriptor(directory) => {
                // The child changes into the directory this process holds open,
                // so Git's working directory is never looked up by path again.
                // The duplicate shares the open directory, stays open until the
                // command is dropped, and closes on exec.
                let directory = directory
                    .try_clone()
                    .map_err(|e| crate::state::io_error(&e))?;
                // SAFETY: the closure runs between fork and exec and calls only
                // fchdir, which is async-signal-safe and does not allocate.
                #[expect(
                    unsafe_code,
                    reason = "pre_exec is the only way to fchdir into a held directory before Git starts"
                )]
                unsafe {
                    command.pre_exec(move || {
                        rustix::process::fchdir(&directory).map_err(io::Error::from)
                    });
                }
            }
        }
        let mut child = command
            .args(args)
            .env_clear()
            .envs(variables)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| {
                Error::new(
                    if e.kind() == std::io::ErrorKind::NotFound {
                        crate::report::ErrorCode::MissingPrerequisite
                    } else {
                        crate::report::ErrorCode::ToolFailed
                    },
                    format!("Could not start {program}: {e}. Install it on PATH and resume."),
                )
            })?;
        if let Input::Bytes(bytes) = input {
            let write = child
                .stdin
                .take()
                .ok_or_else(|| {
                    Error::new(
                        crate::report::ErrorCode::ToolFailed,
                        "Native input pipe is unavailable.",
                    )
                })
                .and_then(|mut stdin| {
                    stdin.write_all(bytes).map_err(|_| {
                        Error::new(
                            crate::report::ErrorCode::ToolFailed,
                            "Could not supply native command input.",
                        )
                    })
                });
            if let Err(error) = write {
                terminate(&mut child)?;
                return Err(error);
            }
        }
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            terminate(&mut child)?;
            return Err(Error::new(
                crate::report::ErrorCode::ToolFailed,
                "Cannot capture native output.",
            ));
        };
        let mut stdout = Capture::new(stdout, true);
        let mut stderr = Capture::new(stderr, true);
        if let Err(error) = stdout.nonblocking().and_then(|()| stderr.nonblocking()) {
            terminate(&mut child)?;
            return Err(Error::new(
                crate::report::ErrorCode::ToolFailed,
                format!("Cannot configure output capture: {error}"),
            ));
        }
        let start = Instant::now();
        let mut status = None;
        let status = loop {
            let cancellation = self.check_cancelled();
            if cancellation.is_err() || start.elapsed() >= timeout {
                terminate(&mut child)?;
                cancellation?;
                return Err(Error::new(
                    crate::report::ErrorCode::ToolFailed,
                    format!(
                        "{program} exceeded its bounded execution time. Inspect the recorded state before resuming."
                    ),
                ));
            }
            if let Err(error) = stdout.drain().and_then(|()| stderr.drain()) {
                terminate(&mut child)?;
                return Err(Error::new(
                    crate::report::ErrorCode::ToolFailed,
                    format!("Could not capture native output: {error}"),
                ));
            }
            if status.is_none() {
                match child.try_wait() {
                    Ok(observed) => status = observed,
                    Err(error) => {
                        terminate(&mut child)?;
                        return Err(Error::new(
                            crate::report::ErrorCode::ToolFailed,
                            format!("Could not wait for {program}: {error}"),
                        ));
                    }
                }
            }
            if let Some(status) = status
                && stdout.eof
                && stderr.eof
            {
                break status;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        if stdout.overflow || stderr.overflow {
            return Err(Error::new(
                crate::report::ErrorCode::ToolFailed,
                "Native output exceeded the capture limit; truncated output cannot be used as readback evidence.",
            ));
        }
        let stderr = String::from_utf8_lossy(&stderr.bytes).into_owned();
        let bytes = stdout.bytes;
        let stdout = String::from_utf8(bytes).map_err(|_| {
            Error::new(
                crate::report::ErrorCode::ToolFailed,
                format!("{program} returned non-UTF-8 output."),
            )
        })?;
        Ok(ProcessOutput {
            status,
            stdout,
            stderr,
        })
    }
}

/// `interrupted` once the stop was requested.
pub(crate) fn cancellation(stop: &Stop) -> Result<(), Error> {
    if stop.is_requested() {
        Err(Error::interrupted())
    } else {
        Ok(())
    }
}

enum WorkingDirectory<'a> {
    Path(&'a Path),
    Descriptor(&'a std::fs::File),
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Null,
    File(&'a Path),
    Bytes(&'a [u8]),
}

// Drain both descriptors in bounded turns: neither a noisy stream nor a
// descendant holding a pipe open can bypass cancellation or the deadline.
const CAPTURE_LIMIT: usize = 1024 * 1024;
struct Capture<T> {
    pipe: T,
    bytes: Vec<u8>,
    retain: bool,
    seen: usize,
    overflow: bool,
    eof: bool,
}
impl<T: Read + AsFd> Capture<T> {
    fn new(pipe: T, retain: bool) -> Self {
        Self {
            pipe,
            bytes: Vec::new(),
            retain,
            seen: 0,
            overflow: false,
            eof: false,
        }
    }
    fn nonblocking(&self) -> io::Result<()> {
        let flags = rustix::fs::fcntl_getfl(&self.pipe)?;
        rustix::fs::fcntl_setfl(&self.pipe, flags | rustix::fs::OFlags::NONBLOCK)?;
        Ok(())
    }
    fn drain(&mut self) -> io::Result<()> {
        let mut buffer = [0; 8192];
        for _ in 0..8 {
            match self.pipe.read(&mut buffer) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(count) => {
                    self.seen = (self.seen + count).min(CAPTURE_LIMIT + 1);
                    self.overflow |= self.seen > CAPTURE_LIMIT;
                    if self.retain {
                        let retained = count.min(CAPTURE_LIMIT - self.bytes.len());
                        self.bytes.extend_from_slice(&buffer[..retained]);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

pub(crate) fn terminate(child: &mut Child) -> Result<(), Error> {
    terminate_with(
        child,
        |pid| {
            rustix::process::kill_process_group(pid, rustix::process::Signal::KILL)
                .map_err(io::Error::from)
        },
        Child::wait,
    )
}
// System-call seam for failure tests; no public or environment-driven hook.
fn terminate_with(
    child: &mut Child,
    kill_group: impl FnOnce(rustix::process::Pid) -> io::Result<()>,
    reap: impl FnOnce(&mut Child) -> io::Result<ExitStatus>,
) -> Result<(), Error> {
    let cleanup_error = |detail: String| {
        Error::new(
            crate::report::ErrorCode::ToolFailed,
            format!(
                "Native process cleanup failed: {detail}. Children may still be running; inspect them before resuming."
            ),
        )
    };
    let group_failure = match kill_group(rustix::process::Pid::from_child(child)) {
        Ok(()) => None,
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) => {
            match child.try_wait() {
                Ok(Some(_)) => None,
                Ok(None) => {
                    Some("process group is missing but its child is still running".to_owned())
                }
                Err(wait_error) => Some(format!(
                    "group is missing and child exit could not be verified: {wait_error}"
                )),
            }
        }
        Err(error) => Some(format!(
            "could not stop process group {}: {error}",
            child.id()
        )),
    };
    if let Some(reason) = &group_failure {
        // Even if group termination failed, try to stop/reap the direct child.
        // This fallback does not turn a failed descendant cleanup into success.
        if let Err(error) = child.kill() {
            match child.try_wait() {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return Err(cleanup_error(format!(
                        "{reason}; direct child termination failed: {error}"
                    )));
                }
                Err(wait_error) => {
                    return Err(cleanup_error(format!(
                        "{reason}; direct child termination failed: {error}; exit check failed: {wait_error}"
                    )));
                }
            }
        }
    }
    reap(child).map_err(|error| {
        cleanup_error(format!(
            "{}child reaping failed: {error}",
            group_failure
                .as_ref()
                .map(|reason| format!("{reason}; "))
                .unwrap_or_default()
        ))
    })?;
    if let Some(reason) = group_failure {
        return Err(cleanup_error(reason));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn descriptor_working_directory_survives_a_rename_of_its_path() {
        let temp = tempfile::tempdir().unwrap();
        let held = temp.path().join("held");
        std::fs::create_dir(&held).unwrap();
        let directory = std::fs::File::open(&held).unwrap();
        let moved = temp.path().join("moved");
        std::fs::rename(&held, &moved).unwrap();
        std::fs::create_dir(&held).unwrap();
        let processes = Processes::new(temp.path());
        let output = processes
            .execute_command(
                &WorkingDirectory::Descriptor(&directory),
                "sh",
                &["-c", "pwd -P"],
                Duration::from_secs(10),
                Input::Null,
                &processes.variables,
            )
            .unwrap();
        assert_eq!(
            output.stdout.trim_end(),
            std::fs::canonicalize(&moved).unwrap().to_str().unwrap()
        );
    }
    fn child() -> Child {
        Command::new("sh")
            .args(["-c", "exit 0"])
            .env_clear()
            .current_dir("/tmp")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap()
    }
    #[test]
    fn cleanup_group_kill_failure_is_not_a_handled_interruption() {
        let mut child = child();
        let result = terminate_with(
            &mut child,
            |_| Err(io::Error::from(rustix::io::Errno::PERM)),
            Child::wait,
        );
        assert!(
            result.is_err(),
            "failed process-group cleanup must be surfaced"
        );
        let error = result.unwrap_err();
        assert_eq!(error.code, "tool-failed");
        assert_eq!(error.exit(), conventions::Exit::Failed);
        assert!(child.try_wait().unwrap().is_some());
    }
    #[test]
    fn cleanup_wait_failure_is_not_a_handled_interruption() {
        let mut child = child();
        child.wait().unwrap();
        let result = terminate_with(
            &mut child,
            |_| Ok(()),
            |_| Err(io::Error::from(rustix::io::Errno::CHILD)),
        );
        assert!(result.is_err(), "failed child reaping must be surfaced");
        let error = result.unwrap_err();
        assert_eq!(error.code, "tool-failed");
        assert_eq!(error.exit(), conventions::Exit::Failed);
    }
    #[test]
    fn cleanup_missing_group_with_live_child_is_an_error_and_reaps_child() {
        let mut child = Command::new("sleep")
            .arg("30")
            .env_clear()
            .current_dir("/tmp")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let error = terminate_with(
            &mut child,
            |_| Err(io::Error::from(rustix::io::Errno::SRCH)),
            Child::wait,
        )
        .unwrap_err();
        assert_eq!(error.code, "tool-failed");
        assert_eq!(error.exit(), conventions::Exit::Failed);
        assert!(child.try_wait().unwrap().is_some());
    }
    #[test]
    fn cleanup_missing_group_is_benign_only_for_an_exited_child() {
        let mut child = child();
        child.wait().unwrap();
        assert!(
            terminate_with(
                &mut child,
                |_| Err(io::Error::from(rustix::io::Errno::SRCH)),
                Child::wait
            )
            .is_ok()
        );
    }
}
