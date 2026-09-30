use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

use crate::{CancellationToken, Error};

const OUTPUT_LIMIT: usize = 65_536;
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const UNSAFE_GIT_ENVIRONMENT: [&str; 16] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_INDEX_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_GRAFT_FILE",
    "GIT_TEST_COMMIT_GRAPH",
    "GIT_TEST_MULTI_PACK_INDEX",
];

#[derive(Debug)]
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
    missing: bool,
}

pub(crate) struct FsckResult {
    pub(crate) success: bool,
    pub(crate) missing: bool,
    pub(crate) diagnostics: String,
}

fn environment_from(
    home: &Path,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> BTreeMap<OsString, OsString> {
    let mut environment = inherited.into_iter().collect::<BTreeMap<_, _>>();
    environment.insert(OsString::from("RAD_HOME"), home.as_os_str().to_owned());
    environment
        .entry(OsString::from("RAD_PASSPHRASE"))
        .or_default();
    environment.remove(OsStr::new("RAD_SOCKET"));
    for name in UNSAFE_GIT_ENVIRONMENT {
        environment.remove(OsStr::new(name));
    }
    environment.retain(|name, _| {
        let name = name.to_string_lossy();
        !name.starts_with("GIT_CONFIG_KEY_") && !name.starts_with("GIT_CONFIG_VALUE_")
    });
    environment.insert(OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"));
    environment.insert(
        OsString::from("GIT_CONFIG_GLOBAL"),
        OsString::from("/dev/null"),
    );
    environment.insert(OsString::from("HOME"), home.as_os_str().to_owned());
    environment.insert(
        OsString::from("XDG_CONFIG_HOME"),
        home.join(".weforge-empty-git-config").into_os_string(),
    );
    environment.insert(OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0"));
    environment.insert(
        OsString::from("GIT_NO_REPLACE_OBJECTS"),
        OsString::from("1"),
    );
    environment.insert(
        OsString::from("GIT_GRAFT_FILE"),
        OsString::from("/dev/null/weforge-grafts-disabled"),
    );
    environment
}

fn capture(
    mut stream: impl std::io::Read + Send + 'static,
    detect_missing: bool,
) -> JoinHandle<std::io::Result<Captured>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut truncated = false;
        let mut missing = false;
        let mut scan_tail = Vec::new();
        let mut chunk = [0_u8; 8_192];
        loop {
            let count = stream.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            if detect_missing && !missing {
                scan_tail.extend(chunk[..count].iter().map(u8::to_ascii_lowercase));
                missing = scan_tail
                    .windows(b"missing ".len())
                    .any(|part| part == b"missing ");
                if scan_tail.len() > b"missing ".len() {
                    scan_tail.drain(..scan_tail.len() - (b"missing ".len() - 1));
                }
            }
            let available = OUTPUT_LIMIT.saturating_sub(bytes.len());
            let keep = count.min(available);
            bytes.extend_from_slice(&chunk[..keep]);
            truncated |= keep < count;
        }
        Ok(Captured {
            bytes,
            truncated,
            missing,
        })
    })
}

fn read_capture(
    handle: JoinHandle<std::io::Result<Captured>>,
    context: &'static str,
) -> Result<Captured, Error> {
    handle
        .join()
        .map_err(|_| Error::Read {
            context,
            detail: "capture thread panicked".to_owned(),
        })?
        .map_err(|error| Error::Read {
            context,
            detail: error.to_string(),
        })
}

fn bounded_lossy(bytes: &[u8]) -> String {
    let mut value = String::from_utf8_lossy(bytes).into_owned();
    while value.len() > OUTPUT_LIMIT {
        value.pop();
    }
    value
}

struct Finished {
    status: ExitStatus,
    stdout: Captured,
    stderr: Captured,
}

/// A child leading its own process group, with its output being captured.
struct Running {
    child: Child,
    group: Pid,
    stdout: JoinHandle<std::io::Result<Captured>>,
    stderr: JoinHandle<std::io::Result<Captured>>,
}

impl Running {
    /// Whether the child has exited, leaving it unreaped so that its process
    /// ID, and with it the group ID, cannot be reused before [`Self::stop`].
    fn exited(&self) -> Result<bool, Errno> {
        waitid(
            WaitId::Pid(self.group),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )
        .map(|status| status.is_some())
    }

    /// Kill the whole process group, so a descendant cannot hold the output
    /// pipes open, and reap the child. Capture threads are not joined: one
    /// can wait only on a descendant that left the group, and it ends when
    /// that descendant closes the pipe.
    fn stop(mut self) {
        let _ = kill_process_group(self.group, Signal::KILL);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn finish(mut self) -> Result<Finished, Error> {
        let status = self.child.wait().map_err(|error| Error::Read {
            context: "child status",
            detail: error.to_string(),
        })?;
        Ok(Finished {
            status,
            stdout: read_capture(self.stdout, "child stdout")?,
            stderr: read_capture(self.stderr, "child stderr")?,
        })
    }
}

/// Run `command` in its own process group, so a terminal interrupt reaches
/// only this process, until it exits and closes its output or the deadline
/// or cancellation stops it.
fn execute(
    mut command: Command,
    detect_missing: bool,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<Finished, Error> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(Error::TimedOut);
    }

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let executable = PathBuf::from(command.get_program());
    let mut child = command
        .spawn()
        .map_err(|source| Error::Spawn { executable, source })?;
    let group = Pid::from_child(&child);
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = kill_process_group(group, Signal::KILL);
        let _ = child.wait();
        return Err(Error::Read {
            context: "child output",
            detail: "output pipes are unavailable".to_owned(),
        });
    };
    let running = Running {
        child,
        group,
        stdout: capture(stdout, detect_missing),
        stderr: capture(stderr, detect_missing),
    };

    loop {
        if cancellation.is_cancelled() {
            running.stop();
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            running.stop();
            return Err(Error::TimedOut);
        }
        match running.exited() {
            Ok(true) if running.stdout.is_finished() && running.stderr.is_finished() => {
                let finished = running.finish()?;
                if cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                return Ok(finished);
            }
            Ok(_) | Err(Errno::INTR) => {}
            // Someone else reaped the child, so its group ID may already
            // name another process group: report without killing.
            Err(Errno::CHILD) => {
                return Err(Error::Read {
                    context: "child status",
                    detail: "the child was reaped by another waiter".to_owned(),
                });
            }
            Err(error) => {
                running.stop();
                return Err(Error::Read {
                    context: "child status",
                    detail: error.to_string(),
                });
            }
        }
        thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

pub(crate) fn run<I, S>(
    executable: &Path,
    home: &Path,
    arguments: I,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<(), Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .current_dir(home)
        .env_clear()
        .envs(environment_from(home, env::vars_os()));
    let finished = execute(command, false, deadline, cancellation)?;
    if finished.status.success() {
        return Ok(());
    }
    Err(Error::Exit {
        status: finished.status,
        stderr: bounded_lossy(&finished.stderr.bytes),
        truncated: finished.stderr.truncated,
    })
}

pub(crate) fn run_fsck(
    executable: &Path,
    home: &Path,
    repository: &Path,
    commit: &str,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<FsckResult, Error> {
    let mut command = Command::new(executable);
    command
        .args([
            "-c",
            "core.commitGraph=false",
            "-c",
            "core.multiPackIndex=false",
            "--no-replace-objects",
            "fsck",
            "--full",
            "--no-reflogs",
            "--no-dangling",
            commit,
        ])
        .current_dir(repository)
        .env_clear()
        .envs(environment_from(home, env::vars_os()));
    let Finished {
        status,
        stdout,
        stderr,
    } = execute(command, true, deadline, cancellation)?;
    let mut diagnostics = stdout.bytes;
    diagnostics.extend_from_slice(&stderr.bytes);
    diagnostics.truncate(OUTPUT_LIMIT);
    Ok(FsckResult {
        success: status.success(),
        missing: stdout.missing || stderr.missing,
        diagnostics: bounded_lossy(&diagnostics),
    })
}

/// Count the commits reachable from `commit` with `git rev-list`, which uses
/// the pack bitmap and commit-graph when present, so long histories stay
/// fast.
pub(crate) fn run_count(
    executable: &Path,
    home: &Path,
    repository: &Path,
    commit: &str,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<usize, Error> {
    let mut command = Command::new(executable);
    command
        .args([
            "--no-replace-objects",
            "rev-list",
            "--count",
            "--use-bitmap-index",
            commit,
        ])
        .current_dir(repository)
        .env_clear()
        .envs(environment_from(home, env::vars_os()));
    let finished = execute(command, false, deadline, cancellation)?;
    if !finished.status.success() {
        return Err(Error::Exit {
            status: finished.status,
            stderr: bounded_lossy(&finished.stderr.bytes),
            truncated: finished.stderr.truncated,
        });
    }
    String::from_utf8_lossy(&finished.stdout.bytes)
        .trim()
        .parse()
        .map_err(|error: std::num::ParseIntError| Error::Read {
            context: "commit count",
            detail: error.to_string(),
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use weforge_test_fixture::write_executable;

    use crate::CancellationToken;

    use super::{UNSAFE_GIT_ENVIRONMENT, environment_from, run_fsck};

    #[test]
    fn child_environment_preserves_safe_values_and_removes_git_redirects() {
        let mut inherited = vec![
            (OsString::from("PATH"), OsString::from("/test/bin")),
            (OsString::from("RAD_HOME"), OsString::from("/wrong")),
            (OsString::from("HOME"), OsString::from("/wrong-home")),
            (OsString::from("RAD_SOCKET"), OsString::from("/wrong.sock")),
            (OsString::from("RAD_PASSPHRASE"), OsString::from("secret")),
            (
                OsString::from("GIT_CONFIG_KEY_0"),
                OsString::from("core.fsmonitor"),
            ),
            (OsString::from("GIT_CONFIG_VALUE_0"), OsString::from("evil")),
        ];
        inherited.extend(
            UNSAFE_GIT_ENVIRONMENT.map(|name| (OsString::from(name), OsString::from("untrusted"))),
        );

        let environment = environment_from(Path::new("/profile"), inherited);

        assert_eq!(environment.get(OsStr::new("PATH")).unwrap(), "/test/bin");
        assert_eq!(environment.get(OsStr::new("RAD_HOME")).unwrap(), "/profile");
        assert_eq!(environment.get(OsStr::new("HOME")).unwrap(), "/profile");
        assert_eq!(
            environment.get(OsStr::new("RAD_PASSPHRASE")).unwrap(),
            "secret"
        );
        assert_eq!(
            environment.get(OsStr::new("XDG_CONFIG_HOME")).unwrap(),
            "/profile/.weforge-empty-git-config"
        );
        assert_eq!(
            environment.get(OsStr::new("GIT_CONFIG_GLOBAL")).unwrap(),
            "/dev/null"
        );
        assert_eq!(
            environment.get(OsStr::new("GIT_GRAFT_FILE")).unwrap(),
            "/dev/null/weforge-grafts-disabled"
        );
        assert_eq!(
            environment
                .get(OsStr::new("GIT_NO_REPLACE_OBJECTS"))
                .unwrap(),
            "1"
        );
        assert_eq!(
            environment.get(OsStr::new("GIT_TERMINAL_PROMPT")).unwrap(),
            "0"
        );
        assert!(!environment.contains_key(OsStr::new("RAD_SOCKET")));
        assert!(!environment.contains_key(OsStr::new("GIT_CONFIG_KEY_0")));
        assert!(!environment.contains_key(OsStr::new("GIT_CONFIG_VALUE_0")));
        for name in UNSAFE_GIT_ENVIRONMENT {
            if name != "GIT_CONFIG_GLOBAL" && name != "GIT_GRAFT_FILE" {
                assert!(!environment.contains_key(OsStr::new(name)), "kept {name}");
            }
        }
    }

    #[test]
    fn fsck_finds_missing_diagnostic_beyond_capture_limit() {
        let directory =
            std::env::temp_dir().join(format!("seed-radicle-fsck-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let fake_git = directory.join("git");
        // Not `fs::write`: an in-process write races other tests' forks
        // into ETXTBSY when the script runs; see `write_executable`.
        write_executable(
            &fake_git,
            "#!/bin/sh\nhead -c 70000 /dev/zero >&2\nprintf 'missing blob deadbeef\\n' >&2\nexit 1\n",
        );

        let result = run_fsck(
            &fake_git,
            &directory,
            &directory,
            "0123456789012345678901234567890123456789",
            Instant::now() + Duration::from_secs(2),
            &CancellationToken::new(),
        )
        .unwrap();

        assert!(!result.success);
        assert!(result.missing);
        assert!(result.diagnostics.len() <= 65_536);
        fs::remove_dir_all(directory).unwrap();
    }
}
