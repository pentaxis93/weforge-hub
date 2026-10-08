//! `weforge init`: `git init`, `rad init` and registration with `WeForge`,
//! each where it is missing. Each run observes every layer; it keeps no
//! record of its own work.

use crate::{
    cli::InitRequest,
    process::ProcessOutput,
    report::{Error, ErrorCode, sanitize},
    setup::Environment,
    state,
};
use std::{
    ffi::OsStr,
    fs,
    path::{Component, Path, PathBuf},
};

/// Where `init` runs, as the Git layer finds it before anything changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    /// The directory does not exist: `init` creates it and runs `git init`.
    Missing(PathBuf),
    /// A directory outside any Git repository: `init` runs `git init` there.
    Plain(PathBuf),
    /// The root of a Git worktree.
    Root(PathBuf),
}

impl Location {
    /// The project root this location names.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Missing(path) | Self::Plain(path) | Self::Root(path) => path,
        }
    }
}

/// What Git reports for an existing directory.
enum Probe {
    NotGit,
    Bare,
    GitDirectory,
    Worktree(PathBuf),
}

/// Find where `init` runs: `DIRECTORY`, or the current directory, and how
/// Git sees it. Nothing changes.
///
/// # Errors
///
/// Returns `invalid-input` for a path that is not a directory or has a `..`
/// after its first missing component, `unsupported-repository` for a bare
/// repository, a Git directory, or a path inside a worktree other than its
/// root (`rad init` refuses those; `git init` would nest a repository), and
/// `tool-failed` when Git cannot answer.
pub fn locate(request: &InitRequest, env: &Environment) -> Result<Location, Error> {
    let target = request
        .directory
        .as_ref()
        .map_or_else(|| env.cwd.clone(), |directory| env.cwd.join(directory));
    let (existing, missing) = split_existing(&target)?;
    if !existing.is_dir() {
        return Err(Error::new(
            ErrorCode::InvalidInput,
            format!("{} is not a directory.", existing.display()),
        ));
    }
    let probe = probe(&existing, env)?;
    if missing.as_os_str().is_empty() {
        return match probe {
            Probe::NotGit => Ok(Location::Plain(existing)),
            Probe::Bare => Err(unsupported(format!(
                "{} is a bare Git repository. weforge init works in the root of a worktree: it has no --bare, and git init here would create a repository inside this one.",
                existing.display()
            ))),
            Probe::GitDirectory => Err(unsupported(format!(
                "{} is inside a Git directory. Run weforge init in the root of its worktree.",
                existing.display()
            ))),
            Probe::Worktree(top) if top == existing => Ok(Location::Root(existing)),
            Probe::Worktree(top) => Err(unsupported(format!(
                "{} is inside the Git repository at {}, not at its root. Run weforge init in {}.",
                existing.display(),
                top.display(),
                top.display()
            ))),
        };
    }
    let path = existing.join(&missing);
    match probe {
        Probe::NotGit => Ok(Location::Missing(path)),
        Probe::Worktree(top) => Err(unsupported(format!(
            "{} would be created inside the Git repository at {}. Run weforge init in {}, or name a directory outside it.",
            path.display(),
            top.display(),
            top.display()
        ))),
        Probe::Bare | Probe::GitDirectory => Err(unsupported(format!(
            "{} would be created inside the Git repository at {}. Name a directory outside it.",
            path.display(),
            existing.display()
        ))),
    }
}

/// Bring the Git layer into existence. A worktree root whose current branch
/// has a commit is ready, and its canonical path is returned. Anywhere else
/// `init` runs `git init` where it is missing and stops, as `rad init` does,
/// because the Radicle layer needs a commit.
///
/// # Errors
///
/// Returns `initial-commit-required` when the current branch has no commit,
/// `unsupported-repository` for a detached `HEAD`, `state-conflict` for a
/// directory that cannot be created, and `tool-failed` when Git fails.
pub fn prepare_git(location: Location, env: &Environment) -> Result<PathBuf, Error> {
    let root = match location {
        Location::Root(root) => root,
        Location::Missing(path) => {
            fs::create_dir_all(&path).map_err(|e| state::io_error(&e))?;
            let root = fs::canonicalize(&path).map_err(|e| state::io_error(&e))?;
            git_init(&root, env)?;
            return Err(initial_commit_required(&root, true));
        }
        Location::Plain(root) => {
            git_init(&root, env)?;
            return Err(initial_commit_required(&root, true));
        }
    };
    let branch = env
        .processes
        .git(&root, &["symbolic-ref", "--quiet", "HEAD"])?;
    match branch.status.code() {
        Some(0) => {}
        Some(1) => {
            return Err(unsupported(format!(
                "HEAD in {} is detached, and rad init needs a branch. Switch to one with git switch, then run weforge init again.",
                root.display()
            )));
        }
        _ => return Err(git_failed("git symbolic-ref", &branch)),
    }
    let commit = env.processes.git(
        &root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )?;
    match commit.status.code() {
        Some(0) => Ok(root),
        Some(1) => Err(initial_commit_required(&root, false)),
        _ => Err(git_failed("git rev-parse", &commit)),
    }
}

/// The nearest existing ancestor of `target`, canonical, and the components
/// below it that do not exist yet.
fn split_existing(target: &Path) -> Result<(PathBuf, PathBuf), Error> {
    let mut missing: Vec<&OsStr> = Vec::new();
    let mut current = target;
    let existing = loop {
        match fs::canonicalize(current) {
            Ok(path) => break path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match current.components().next_back() {
                    Some(Component::Normal(name)) => missing.push(name),
                    Some(Component::CurDir) => {}
                    _ => {
                        return Err(Error::new(
                            ErrorCode::InvalidInput,
                            format!(
                                "{} has a .. below a directory that does not exist. Name the project directory without it.",
                                target.display()
                            ),
                        ));
                    }
                }
                current = current.parent().ok_or_else(|| {
                    Error::new(
                        ErrorCode::InvalidInput,
                        format!("{} has no existing parent directory.", target.display()),
                    )
                })?;
            }
            Err(error) => return Err(state::io_error(&error)),
        }
    };
    Ok((existing, missing.iter().rev().collect()))
}

fn probe(directory: &Path, env: &Environment) -> Result<Probe, Error> {
    let bare = env
        .processes
        .git(directory, &["rev-parse", "--is-bare-repository"])?;
    if !bare.status.success() {
        if bare.stderr.contains("not a git repository") {
            return Ok(Probe::NotGit);
        }
        return Err(git_failed("git rev-parse", &bare));
    }
    if bare.stdout.trim() == "true" {
        return Ok(Probe::Bare);
    }
    let inside = env
        .processes
        .git(directory, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() {
        return Err(git_failed("git rev-parse --is-inside-work-tree", &inside));
    }
    if inside.stdout.trim() != "true" {
        return Ok(Probe::GitDirectory);
    }
    let top = env
        .processes
        .git(directory, &["rev-parse", "--show-toplevel"])?;
    if !top.status.success() {
        return Err(git_failed("git rev-parse --show-toplevel", &top));
    }
    let top_path = top.stdout.strip_suffix('\n').unwrap_or(&top.stdout);
    Ok(Probe::Worktree(
        fs::canonicalize(top_path).map_err(|e| state::io_error(&e))?,
    ))
}

fn git_init(root: &Path, env: &Environment) -> Result<(), Error> {
    let output = env.processes.git(root, &["init"])?;
    if !output.status.success() {
        return Err(git_failed("git init", &output));
    }
    Ok(())
}

fn initial_commit_required(root: &Path, initialized: bool) -> Error {
    let start = if initialized {
        format!(
            "Initialized an empty Git repository in {}. ",
            root.display()
        )
    } else {
        String::new()
    };
    let mut error = Error::new(
        ErrorCode::InitialCommitRequired,
        format!("{start}Its current branch has no commit, and rad init needs one."),
    );
    error.recovery = "Commit your work, then run weforge init again.".into();
    error.with_path(root.to_path_buf())
}

pub(crate) fn unsupported(message: String) -> Error {
    Error::new(ErrorCode::UnsupportedRepository, message)
}

pub(crate) fn git_failed(command: &str, output: &ProcessOutput) -> Error {
    let message: String = sanitize(output.stderr.trim()).chars().take(500).collect();
    Error::new(
        ErrorCode::ToolFailed,
        format!("{command} failed: {message}"),
    )
}
