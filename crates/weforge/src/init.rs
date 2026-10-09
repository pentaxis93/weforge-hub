//! `weforge init`: `git init`, `rad init` and registration with `WeForge`,
//! each where it is missing. Each run observes every layer; it keeps no
//! record of its own work.

use crate::{
    cli::InitRequest,
    process::ProcessOutput,
    radicle::{self, StorageState, StoredRepository},
    report::{Error, ErrorCode, sanitize},
    setup::{self, Environment},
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

/// The Radicle layer as `init` finds it, before anything changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Radicle {
    /// There is no Radicle repository: `rad init` creates one.
    Create { name: String, description: String },
    /// An interrupted `rad init` by this identity left `rid` in storage
    /// without this identity's signed refs, or without a readable identity
    /// document, or left only the `rad` remote after a repair's `rad clean`.
    /// `init` runs `rad clean <rid>` when `clean`, removes the `rad` remote
    /// when `remove_remote`, and runs `rad init` with `name` and
    /// `description`, the document's own where there is a document; the
    /// identity document is deterministic, so the result has the same RID.
    Recreate {
        rid: String,
        name: String,
        description: String,
        clean: bool,
        remove_remote: bool,
    },
    /// `--existing` attaches the Git repository to this repository, already
    /// in storage.
    Attach(String),
    /// The `rad` remote names this repository in storage.
    Present(String),
}

impl Radicle {
    /// The repository's RID, once it has one.
    #[must_use]
    pub fn rid(&self) -> Option<&str> {
        match self {
            Self::Create { .. } => None,
            Self::Recreate { rid, .. } | Self::Attach(rid) | Self::Present(rid) => Some(rid),
        }
    }
}

/// What `init` knows of the Radicle layer and its authority before it
/// changes anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub radicle: Radicle,
    /// Whether the profile's identity is a delegate. Anyone may create a
    /// repository, so this is true for [`Radicle::Create`] and
    /// [`Radicle::Recreate`].
    pub delegate: bool,
    /// The identity document's delegates; empty for [`Radicle::Create`] and
    /// [`Radicle::Recreate`].
    pub delegates: Vec<String>,
    /// `re-init` warnings for `--name` and `--description`, which take effect
    /// only when `init` creates the identity document. An ignored option is
    /// not checked.
    pub warnings: Vec<String>,
}

/// Observe the Radicle layer of the worktree at `root`: its `rad` remote,
/// `--existing`, the identity document and this identity's signed refs in
/// the profile's storage, and the delegates. Nothing changes.
///
/// # Errors
///
/// Returns `invalid-input` for an invalid name or description when the
/// document is to be created, a malformed `--existing` RID or one that
/// differs from the `rad` remote; `unsupported-repository` for a `rad` remote
/// that is not Radicle or a private repository; `missing-prerequisite` for a
/// repository not in the profile's storage; `state-conflict` for a signed
/// repository this identity already created under this name, for an
/// `--existing` repository this identity created and never signed, and for
/// storage that cannot be read and is not this identity's interrupted
/// creation. Passes through Git and storage errors.
pub fn observe_radicle(
    root: &Path,
    request: &InitRequest,
    env: &Environment,
) -> Result<Observation, Error> {
    let existing = request.existing.as_deref().map(canonical_rid).transpose()?;
    let remote = rad_remote(root, env)?;
    if let (Some(remote), Some(existing)) = (&remote, &existing)
        && remote != existing
    {
        return Err(Error::new(
            ErrorCode::InvalidInput,
            format!(
                "--existing names {existing}, but the rad remote of {} names {remote}. Run weforge init without --existing, or with --existing {remote}.",
                root.display()
            ),
        ));
    }
    let profile = setup::profile_path(env);
    let did = radicle::profile_did(&profile)?;
    let radicle = match (remote, existing) {
        (Some(remote), _) => Radicle::Present(remote),
        (None, Some(existing)) => Radicle::Attach(existing),
        (None, None) => return observe_creation(root, request, &profile, did.as_deref(), env),
    };
    let rid = radicle.rid().unwrap_or_default().to_owned();
    // The RID this project's `rad init` would create, when the remote is
    // what named `rid` and the inputs can be predicted. It tells this
    // identity's interrupted creation of this project from anything else
    // that may be at the remote's RID.
    let predicted = match did.as_deref() {
        Some(did) if matches!(radicle, Radicle::Present(_)) => creation(root, request)
            .ok()
            .map(|(name, description)| -> Result<_, Error> {
                let branch = current_branch(root, env)?;
                Ok((
                    radicle::would_be_rid(&name, &description, &branch, did)?,
                    name,
                    description,
                ))
            })
            .transpose()?,
        _ => None,
    };
    let predicted_here = predicted.filter(|(predicted, _, _)| *predicted == rid);
    let inspect = |detail: String| {
        Error::new(
            ErrorCode::StateConflict,
            format!("The Radicle storage of {rid} cannot be read: {detail}. Inspect it with rad inspect {rid}."),
        )
        .with_rid(rid.clone())
    };
    let stored = match radicle::stored_repository(&profile, &rid)? {
        StorageState::Absent => {
            if let Some((_, name, description)) = predicted_here {
                // A repair interrupted after `rad clean`: the remote remains,
                // storage does not. Continue at the remote's removal.
                return Ok(recreate(rid, name, description, false, true));
            }
            if matches!(radicle, Radicle::Attach(_)) {
                let mut error = Error::new(
                    ErrorCode::MissingPrerequisite,
                    format!(
                        "--existing names {rid}, which is not in the Radicle storage at {}.",
                        profile.join("storage").display()
                    ),
                );
                error.recovery = format!(
                    "If the repository exists on the network, fetch it with rad seed {rid}."
                );
                return Err(error.with_rid(rid));
            }
            let mut error = Error::new(
                ErrorCode::MissingPrerequisite,
                format!(
                    "The rad remote of {} names {rid}, which is not in the Radicle storage at {}.",
                    root.display(),
                    profile.join("storage").display()
                ),
            );
            error.recovery = format!(
                "If the repository exists on the network, fetch it with rad seed {rid}. If an interrupted weforge init left this remote, run the command that run reported. To create a repository from this working copy instead, run git remote remove rad, then weforge init."
            );
            return Err(error.with_rid(rid));
        }
        StorageState::Unopenable(detail) => return Err(inspect(detail)),
        StorageState::Unreadable { detail, signed } => {
            // A Git directory without a readable identity document, never
            // signed by this identity, at the RID this project's `rad init`
            // would create: this identity's interrupted creation. Signed, or
            // at any other RID, it is something else and stays as it is.
            if !signed && let Some((_, name, description)) = predicted_here {
                return Ok(recreate(rid, name, description, true, true));
            }
            return Err(inspect(detail));
        }
        StorageState::Present(stored) => stored,
    };
    observe_document(root, request, env, rid, radicle, stored, did.as_deref())
}

/// Apply the identity document's rules, whether a remote, `--existing`, or
/// the predicted RID led to it.
fn observe_document(
    root: &Path,
    request: &InitRequest,
    env: &Environment,
    rid: String,
    radicle: Radicle,
    stored: StoredRepository,
    did: Option<&str>,
) -> Result<Observation, Error> {
    if !stored.public {
        return Err(unsupported(format!(
            "{rid} is private, and WeForge accepts public repositories only. Its delegates can make it public with rad publish."
        )));
    }
    let mine = did.is_some_and(|did| stored.delegates == [did]);
    if mine && !stored.signed {
        // `rad init` signs the refs last: this identity created the
        // repository and the run that did was interrupted.
        return if matches!(radicle, Radicle::Attach(_)) {
            let mut error = Error::new(
                ErrorCode::StateConflict,
                format!(
                    "{rid} is a repository this identity created and never signed: the rad init that created it was interrupted."
                ),
            );
            error.recovery = format!(
                "Run rad clean {rid}, then weforge init without --existing in the project it was created from."
            );
            Err(error.with_rid(rid))
        } else {
            let remove_remote = matches!(radicle, Radicle::Present(_));
            // The document's own inputs reproduce the RID. `rad init`
            // takes the current branch, so it must be the document's
            // default branch; this is settled before anything is removed.
            let branch = current_branch(root, env)?;
            if branch != stored.default_branch {
                let mut error = Error::new(
                    ErrorCode::StateConflict,
                    format!(
                        "The rad init that created {rid} was interrupted on branch {}, and the current branch is {branch}; rad init would create a different repository from here.",
                        stored.default_branch
                    ),
                );
                error.recovery = format!(
                    "Switch back with git switch {} and run weforge init again, or run rad clean {rid} and weforge init to create a repository from {branch}.",
                    stored.default_branch
                );
                return Err(error.with_rid(rid));
            }
            let mut observation = recreate(
                rid,
                stored.name.clone(),
                stored.description.clone(),
                true,
                remove_remote,
            );
            if let Some(name) = &request.name
                && *name != stored.name
            {
                observation
                    .warnings
                    .push(format!("re-init: ignored --name={name}"));
            }
            if let Some(description) = &request.description
                && *description != stored.description
            {
                observation
                    .warnings
                    .push(format!("re-init: ignored --description={description}"));
            }
            Ok(observation)
        };
    }
    if let Radicle::Create { name, .. } = radicle {
        if !mine {
            return Err(Error::new(
                ErrorCode::StateConflict,
                format!(
                    "{rid}, which rad init would create for this project, has a document naming other delegates. Inspect it with rad inspect {rid}."
                ),
            )
            .with_rid(rid));
        }
        let branch = current_branch(root, env)?;
        let mut error = Error::new(
            ErrorCode::StateConflict,
            format!(
                "{rid} is already in your Radicle storage: this identity created a repository named {name} from branch {branch} before, and rad init would refuse to create it again."
            ),
        );
        error.recovery = format!(
            "To attach this working copy to it, run weforge init --existing {rid}. To create a separate repository, run weforge init --name NAME."
        );
        return Err(error.with_rid(rid));
    }
    let delegate = did.is_some_and(|did| stored.delegates.iter().any(|delegate| delegate == did));
    let mut warnings = Vec::new();
    if let Some(name) = &request.name {
        warnings.push(format!("re-init: ignored --name={name}"));
    }
    if let Some(description) = &request.description {
        warnings.push(format!("re-init: ignored --description={description}"));
    }
    Ok(Observation {
        radicle,
        delegate,
        delegates: stored.delegates,
        warnings,
    })
}

/// No `rad` remote and no `--existing`: `rad init` creates the repository,
/// unless storage already holds the one it would create.
fn observe_creation(
    root: &Path,
    request: &InitRequest,
    profile: &Path,
    did: Option<&str>,
    env: &Environment,
) -> Result<Observation, Error> {
    let (name, description) = creation(root, request)?;
    let create = Observation {
        radicle: Radicle::Create {
            name: name.clone(),
            description: description.clone(),
        },
        delegate: true,
        delegates: Vec::new(),
        warnings: Vec::new(),
    };
    // Without an identity there is no storage of this identity's.
    let Some(did) = did else {
        return Ok(create);
    };
    let branch = current_branch(root, env)?;
    let rid = radicle::would_be_rid(&name, &description, &branch, did)?;
    let inspect = |detail: String| {
        Error::new(
            ErrorCode::StateConflict,
            format!(
                "{rid}, which rad init would create for this project, is in Radicle storage and cannot be read: {detail}. Inspect it with rad inspect {rid}."
            ),
        )
        .with_rid(rid.clone())
    };
    match radicle::stored_repository(profile, &rid)? {
        StorageState::Absent => Ok(create),
        StorageState::Unopenable(detail)
        | StorageState::Unreadable {
            detail,
            signed: true,
        } => Err(inspect(detail)),
        // Predicted from this project's inputs and never signed by this
        // identity: this identity's interrupted creation of this project.
        StorageState::Unreadable { signed: false, .. } => {
            Ok(recreate(rid, name, description, true, false))
        }
        StorageState::Present(stored) => {
            observe_document(root, request, env, rid, create.radicle, stored, Some(did))
        }
    }
}

fn recreate(
    rid: String,
    name: String,
    description: String,
    clean: bool,
    remove_remote: bool,
) -> Observation {
    Observation {
        radicle: Radicle::Recreate {
            rid,
            name,
            description,
            clean,
            remove_remote,
        },
        delegate: true,
        delegates: Vec::new(),
        warnings: Vec::new(),
    }
}

/// The name and description `rad init` will be given, checked against
/// Radicle's rules here and nowhere earlier: an option for a layer that
/// exists is ignored, not checked.
fn creation(root: &Path, request: &InitRequest) -> Result<(String, String), Error> {
    let name = if let Some(name) = &request.name {
        name.clone()
    } else {
        let name = root
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_owned();
        radicle::validate_name(&name).map_err(|_| {
            Error::new(
                ErrorCode::InvalidInput,
                format!(
                    "The directory name {name:?} is not a valid Radicle repository name. Give one with --name NAME."
                ),
            )
        })?;
        name
    };
    radicle::validate_name(&name)?;
    let description = request.description.clone().unwrap_or_default();
    radicle::validate_description(&description)?;
    Ok((name, description))
}

/// The current branch of the worktree at `root`; `prepare_git` has already
/// refused a detached `HEAD`.
pub(crate) fn current_branch(root: &Path, env: &Environment) -> Result<String, Error> {
    let output = env
        .processes
        .git(root, &["symbolic-ref", "--short", "--quiet", "HEAD"])?;
    if !output.status.success() {
        return Err(git_failed("git symbolic-ref", &output));
    }
    Ok(output.stdout.trim().to_owned())
}

/// The RID that `remote.rad.url` names, if there is a `rad` remote.
pub(crate) fn rad_remote(root: &Path, env: &Environment) -> Result<Option<String>, Error> {
    let output = env
        .processes
        .git(root, &["config", "--get", "remote.rad.url"])?;
    match output.status.code() {
        Some(1) => Ok(None),
        Some(0) => {
            let url = output.stdout.trim();
            url.strip_prefix("rad://")
                .and_then(|rest| rest.split('/').next())
                .and_then(|id| registry_api::canonical_rid(&format!("rad:{id}")))
                .map(|rid| Some(rid.to_string()))
                .ok_or_else(|| {
                    unsupported(format!(
                        "The rad remote of {} points to {url}, which is not a Radicle repository. rad init keeps the name rad for Radicle: rename that remote with git remote rename rad NAME, then run weforge init again.",
                        root.display()
                    ))
                })
        }
        _ => Err(git_failed("git config", &output)),
    }
}

/// `value` as a canonical `rad:z…` RID.
pub(crate) fn canonical_rid(value: &str) -> Result<String, Error> {
    registry_api::canonical_rid(value)
        .map(|rid| rid.to_string())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidInput,
                "--existing takes a canonical repository ID, rad:z….",
            )
        })
}
