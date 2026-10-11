//! Git, run in one repository with a bound on each command.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

/// How long one Git command may run. Fetching reaches a remote.
const TIMEOUT: Duration = Duration::from_mins(2);

pub(crate) struct Git {
    root: PathBuf,
}

impl Git {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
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
                .env("LC_ALL", "C"),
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

    /// [`text`](Self::text) with `input` on the command's standard input,
    /// for `git mktag` and `git update-ref --stdin`.
    pub(crate) fn text_with_input(
        &self,
        arguments: &[&str],
        input: &[u8],
    ) -> Result<String, String> {
        let file = input_file(input)?;
        let output = super::command_output(
            Command::new("git")
                .args(arguments)
                .current_dir(&self.root)
                .stdin(file)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("LC_ALL", "C"),
            TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed with {}: {}",
                arguments.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    }
}

/// A file holding `input`, open for reading from its start, for a command's
/// standard input. It is created anew, readable by its owner alone, so no
/// other user can plant or swap it, and unlinked once open.
fn input_file(input: &[u8]) -> Result<std::fs::File, String> {
    use std::io::{Seek as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "xtask-git-input-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    let _ = std::fs::remove_file(&path);
    file.write_all(input)
        .and_then(|()| file.rewind())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(file)
}
