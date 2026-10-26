//! Git, run in one repository with a bound on each command.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// How long one Git command may run. Fetching reaches a remote.
const TIMEOUT: Duration = Duration::from_mins(2);

pub(crate) struct Git {
    root: PathBuf,
    environment: Vec<(OsString, OsString)>,
}

impl Git {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            environment: Vec::new(),
        }
    }

    /// This handle, with `key` set to `value` for every command it runs.
    #[cfg(test)]
    pub(crate) fn with_env(mut self, key: &str, value: &std::ffi::OsStr) -> Self {
        self.environment.push((key.into(), value.into()));
        self
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Run `git` with `arguments` in the repository, whatever its status.
    pub(crate) fn output(&self, arguments: &[&str]) -> Result<Output, String> {
        super::command_output(
            Command::new("git")
                .args(arguments)
                .current_dir(&self.root)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("LC_ALL", "C")
                .envs(self.environment.iter().map(|(key, value)| (key, value))),
            TIMEOUT,
        )
    }

    /// The standard output of a command that must succeed, without its
    /// final newline.
    pub(crate) fn text(&self, arguments: &[&str]) -> Result<String, String> {
        let output = self.output(arguments)?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed with {}: {}",
                arguments.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut text = String::from_utf8(output.stdout)
            .map_err(|_| format!("git {} wrote output that is not UTF-8", arguments.join(" ")))?;
        if text.ends_with('\n') {
            text.pop();
        }
        Ok(text)
    }

    /// The answer of a command that answers by its exit status: 0 is yes,
    /// 1 is no, and anything else is an error.
    pub(crate) fn test(&self, arguments: &[&str]) -> Result<bool, String> {
        let output = self.output(arguments)?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(format!(
                "git {} failed with {}: {}",
                arguments.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        }
    }

    /// The value of the configuration `key`, or `None` when it is unset.
    pub(crate) fn config(&self, key: &str) -> Result<Option<String>, String> {
        let output = self.output(&["config", "--get", key])?;
        match output.status.code() {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&output.stdout)
                    .trim_end_matches('\n')
                    .to_owned(),
            )),
            Some(1) => Ok(None),
            _ => Err(format!(
                "git config --get {key} failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        }
    }

    /// The bytes of `path` at `commit`, or `None` when the commit has no
    /// such file.
    pub(crate) fn file_at(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
        let object = format!("{commit}:{path}");
        if !self.test(&["rev-parse", "--verify", "--quiet", &object])? {
            return Ok(None);
        }
        let output = self.output(&["cat-file", "blob", &object])?;
        if !output.status.success() {
            return Err(format!(
                "cannot read {object}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(Some(output.stdout))
    }
}

static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

/// A file in the temporary directory that only this user reads, removed
/// when dropped, for the input a Git setting names by path.
pub(crate) struct ScratchFile {
    pub(crate) path: PathBuf,
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A new scratch file holding `bytes`.
pub(crate) fn scratch_file(bytes: &[u8]) -> Result<ScratchFile, String> {
    loop {
        let path = std::env::temp_dir().join(format!(
            "xtask-scratch-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                let scratch = ScratchFile { path };
                file.write_all(bytes)
                    .map_err(|error| format!("cannot write {}: {error}", scratch.path.display()))?;
                return Ok(scratch);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("cannot create {}: {error}", path.display())),
        }
    }
}
