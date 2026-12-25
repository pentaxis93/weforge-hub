//! `weforge init`: `git init`, `rad init` and registration with `WeForge`,
//! each where it is missing. Each run observes every layer; it keeps no
//! record of its own work.

use crate::{
    cli::InitRequest,
    declaration::{self, Ensured},
    local::{self, Local, LocalRequest},
    node,
    process::{ProcessOutput, Processes},
    radicle::{self, SignerState, StorageState, StoredRepository},
    registry::{self, config::RegistryConfig, flow, transport::Client, wire::Status},
    report::{ArtifactDownloads, Error, ErrorCode, Outcome, Report, Resume, sanitize},
    setup::{self, Environment},
    state::{self, Locks},
};
use std::{
    ffi::OsStr,
    fs,
    path::{Component, Path, PathBuf},
    time::Instant,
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
            fs::create_dir_all(&path)
                .map_err(|e| filesystem_error("Creating the directory", &path, &e))?;
            let root = fs::canonicalize(&path)
                .map_err(|e| filesystem_error("Resolving the directory", &path, &e))?;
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
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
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
            Err(error) => return Err(filesystem_error("Resolving the path", current, &error)),
        }
    };
    Ok((existing, missing.iter().rev().collect()))
}

fn filesystem_error(action: &str, path: &Path, error: &std::io::Error) -> Error {
    state::conflict(&format!(
        "{action} {} failed: {error}. Correct the path or its permissions and run the command again.",
        path.display()
    ))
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
    Ok(Probe::Worktree(fs::canonicalize(top_path).map_err(
        |e| filesystem_error("Resolving the Git root", Path::new(top_path), &e),
    )?))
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
    /// Storage with another identity's refs is never repaired.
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
/// `--existing`, the identity document, this identity's signed refs and
/// other identities' refs in the profile's storage, and the delegates.
/// Nothing changes.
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
/// creation. Storage with another identity's refs is never repaired. Passes
/// through Git and storage errors.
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
        StorageState::Unreadable {
            detail,
            signed,
            others,
        } => {
            // A Git directory without a readable identity document, never
            // signed by this identity, at the RID this project's `rad init`
            // would create, with no other identity's refs: this identity's
            // interrupted creation. Other storage stays as it is.
            if !signed
                && !others
                && let Some((_, name, description)) = predicted_here
            {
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
    if mine && !stored.signed && !stored.others {
        // `rad init` signs the refs last: this identity created the
        // repository and the run that did was interrupted. Another identity's
        // refs instead identify storage fetched from the network.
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
        if !stored.signed && !mine {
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
        // Only this identity's partial creation is safe to remove. Native
        // `rad init` never writes another identity's namespace.
        StorageState::Unreadable {
            signed: false,
            others: false,
            ..
        } => Ok(recreate(rid, name, description, true, false)),
        StorageState::Unopenable(detail) | StorageState::Unreadable { detail, .. } => {
            Err(inspect(detail))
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

/// Run `weforge init`: bring the Git, Radicle and `WeForge` layers of the
/// project into existence, each where it is missing. Rerunning resumes.
///
/// # Errors
///
/// Returns `invalid-input` for a malformed `--existing` RID or `--timeout`,
/// and for an invalid `--name`, `--description` or `--alias` when its layer
/// is created; `initial-commit-required`, `unsupported-repository`,
/// `missing-prerequisite`, `state-conflict` and `permission-denied` as the
/// Git and Radicle layers find them; `credential-required` for a key nothing
/// can unlock where a signature is needed; `busy` when another `weforge`
/// holds the project; and, with the resume command, `tool-failed` when the
/// registry had not reported the repository registered at the timeout and
/// `interrupted` after the project root is known. Passes through
/// environment, Radicle and registry errors.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the init entry point owns the request, as its public interface specifies"
)]
pub fn run(request: InitRequest, env: &mut Environment) -> Result<Report, Error> {
    env.automated = request.json || !env.interactive;
    env.seed_timeout = request
        .timeout
        .as_deref()
        .map(registry::config::parse_timeout)
        .transpose()?
        .unwrap_or(registry::config::DEFAULT_TIMEOUT);
    // `--existing` is used on every run; the creation-only options are
    // checked where their layer is created.
    if let Some(rid) = &request.existing {
        canonical_rid(rid)?;
    }
    setup::detect_host(&env.cwd, env)?;
    let home = fs::canonicalize(&env.home)
        .map_err(|e| filesystem_error("Resolving the home directory", &env.home, &e))?;
    let config = registry::config::effective(
        env.registry.as_ref(),
        env.registry_config_path.as_deref(),
        env.retired_seed_config,
    )?;
    let location = locate(&request, env)?;
    let _locks = Locks::acquire(&home, location.path())?;
    // From here the project root is known: an interruption is resumable by
    // the same invocation, the Git layer included.
    let resume = resume(&request, env);
    let root = prepare_git(location, env).map_err(|error| resumable(error, &resume))?;
    initialize(&request, &root, &config, env, &resume)
        .map_err(|error| resumable(error.with_path(root.clone()), &resume))
}

/// An interruption after the project root is known carries the resume
/// command; the registration's own resumable stop has already attached it.
fn resumable(error: Error, resume: &Resume) -> Error {
    if error.code == ErrorCode::Interrupted && error.resume.is_none() {
        error.with_resume(resume.clone())
    } else {
        error
    }
}

fn initialize(
    request: &InitRequest,
    root: &Path,
    config: &RegistryConfig,
    env: &mut Environment,
    incoming_resume: &Resume,
) -> Result<Report, Error> {
    let observation = observe_radicle(root, request, env)?;
    // A run that repairs removes the identity document its inputs come
    // from, so it reports the command that recreates the same repository:
    // the document's name and description, and no `--existing`.
    let repair = match &observation.radicle {
        Radicle::Recreate {
            name, description, ..
        } => Some(resume(
            &InitRequest {
                name: Some(name.clone()),
                description: Some(description.clone()),
                existing: None,
                ..request.clone()
            },
            env,
        )),
        _ => None,
    };
    let resume = repair.as_ref().unwrap_or(incoming_resume);
    let warnings = observation.warnings.clone();
    complete(request, root, config, env, observation, resume).map_err(|mut error| {
        error.warnings.splice(0..0, warnings);
        resumable(error, resume)
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece so its boundaries stay visible"
)]
fn complete(
    request: &InitRequest,
    root: &Path,
    config: &RegistryConfig,
    env: &mut Environment,
    observation: Observation,
    resume: &Resume,
) -> Result<Report, Error> {
    // A non-delegate's authority is settled before anything changes: either
    // the repository is registered and only the local layers remain, or the
    // run ends here.
    let registered_already = if observation.delegate {
        None
    } else {
        Some(not_a_delegate(&observation, config, env, resume)?)
    };
    let local = local::ensure(
        &LocalRequest {
            alias: request.alias.clone(),
            protect_key: request.protect_key,
            no_install: request.no_install,
            no_startup: request.no_startup,
            external_node: request.external_node,
            json: request.json,
        },
        env,
    )?;
    let result = (|| {
        let rad = local.tools.get("rad").ok_or_else(|| {
            state::conflict("The rad command is missing from the selected tools.")
        })?;
        let rid = match &observation.radicle {
            Radicle::Create { name, description } => {
                require_signer(&local)?;
                radicle::rad_init(
                    &env.processes,
                    rad,
                    root,
                    name,
                    description,
                    env.passphrase.as_deref(),
                )?;
                rad_remote(root, env)?.ok_or_else(|| {
                    Error::new(
                        ErrorCode::ToolVerificationFailed,
                        "rad init finished without setting the rad remote.",
                    )
                })?
            }
            Radicle::Recreate {
                rid,
                name,
                description,
                clean,
                remove_remote,
            } => {
                // An interrupted `rad init` of this project: remove what it left,
                // as `rad init` itself removes on failure, and run it again. The
                // identity document is deterministic, so the RID is the same.
                // Observation has already settled the inputs and the branch.
                require_signer(&local)?;
                if *clean {
                    radicle::rad_clean(&env.processes, rad, root, rid)
                        .map_err(|e| e.with_rid(rid))?;
                    // `rad clean` keeps a repository this identity has signed. If
                    // it kept this one, the observation was wrong, and nothing
                    // more changes: the remote stays.
                    if radicle::stored_repository(&local.profile, rid)? != StorageState::Absent {
                        return Err(Error::new(
                        ErrorCode::StateConflict,
                        format!(
                            "{rid} is still in Radicle storage after rad clean, so it is not the unfinished repository it looked like. Nothing else was changed. Inspect it with rad inspect {rid}."
                        ),
                    )
                    .with_rid(rid));
                    }
                }
                if *remove_remote {
                    remove_rad_remote(root, env)?;
                }
                radicle::rad_init(
                    &env.processes,
                    rad,
                    root,
                    name,
                    description,
                    env.passphrase.as_deref(),
                )?;
                let created = rad_remote(root, env)?.ok_or_else(|| {
                    Error::new(
                        ErrorCode::ToolVerificationFailed,
                        "rad init finished without setting the rad remote.",
                    )
                })?;
                if created != *rid {
                    return Err(Error::new(
                        ErrorCode::ToolVerificationFailed,
                        format!(
                            "rad init created {created} where the interrupted run had created {rid}."
                        ),
                    ));
                }
                created
            }
            Radicle::Attach(rid) => {
                // Setting the remote signs nothing; the key is not required here.
                radicle::rad_init_existing(
                    &env.processes,
                    rad,
                    root,
                    rid,
                    env.passphrase.as_deref(),
                )?;
                if rad_remote(root, env)?.as_deref() != Some(rid.as_str()) {
                    return Err(Error::new(
                        ErrorCode::ToolVerificationFailed,
                        format!(
                            "rad init --existing {rid} finished without setting the rad remote to it."
                        ),
                    ));
                }
                rid.clone()
            }
            Radicle::Present(rid) => rid.clone(),
        };
        let mut warnings = observation.warnings;
        warnings.extend(local.warnings.iter().cloned());
        if let Some(status) = registered_already {
            radicle::ensure_seeded(&local.profile, &rid).map_err(|e| e.with_rid(&rid))?;
            return Ok(ready(
                root,
                &rid,
                Outcome::Reinitialized,
                warnings,
                &status.url,
                None,
                Some(local.artifact_downloads),
            ));
        }
        let registered = register(&rid, &local, config, env, resume)?;
        radicle::ensure_seeded(&local.profile, &rid).map_err(|e| e.with_rid(&rid))?;
        // A delegate's registration leaves the repository-wide declaration
        // that WeForge's services read beside their own files.
        let wrote = match declaration::ensure(root, config.host()) {
            Ok(Ensured::Wrote) => Some(config.host()),
            Ok(Ensured::Kept) => None,
            Err(reason) => {
                warnings.push(declaration::warning(&reason));
                None
            }
        };
        Ok(ready(
            root,
            &rid,
            if registered.already {
                Outcome::Reinitialized
            } else {
                Outcome::Initialized
            },
            warnings,
            &registered.url,
            wrote,
            Some(local.artifact_downloads),
        ))
    })();
    result.map_err(|mut error| {
        error.warnings.extend(local.warnings);
        error
    })
}

/// The key is needed now: `rad init` signs the identity document and the
/// refs. A protected key nothing here can unlock ends the run before it.
fn require_signer(local: &Local) -> Result<(), Error> {
    if local.signer != SignerState::Locked {
        return Ok(());
    }
    let mut error = Error::new(
        ErrorCode::CredentialRequired,
        format!(
            "The key of {} is protected and nothing here can unlock it.",
            local.did
        ),
    );
    error.recovery = "Supply RAD_PASSPHRASE, or add the key to ssh-agent with rad auth, then run weforge init again.".into();
    Err(error)
}

/// Remove the `rad` remote an interrupted `rad init` left, as `rad init`
/// removes it when a step of its own fails. Radicle-layer state, not a
/// project file.
fn remove_rad_remote(root: &Path, env: &Environment) -> Result<(), Error> {
    let output = env.processes.git(root, &["remote", "remove", "rad"])?;
    if !output.status.success() {
        return Err(git_failed("git remote remove rad", &output));
    }
    Ok(())
}

/// When the registry's answer is due, `env.seed_timeout` from now.
fn registration_deadline(env: &Environment) -> Result<Instant, Error> {
    Instant::now().checked_add(env.seed_timeout).ok_or_else(|| {
        Error::new(
            ErrorCode::InvalidInput,
            "The registration timeout is too large.",
        )
    })
}

/// A non-delegate cannot register the repository. Registered: the registry's
/// status, and only the local layers remain. Not registered, or with work
/// pending: `permission-denied`, with nothing changed.
fn not_a_delegate(
    observation: &Observation,
    config: &RegistryConfig,
    env: &Environment,
    resume: &Resume,
) -> Result<Status, Error> {
    let rid = observation.radicle.rid().unwrap_or_default().to_owned();
    let client = Client::new(config)?;
    // A status read unanswered at the timeout is resumable like any other.
    let deadline = registration_deadline(env)?;
    let status =
        flow::lookup(&client, &rid, &env.processes, deadline).map_err(|stop| match stop {
            flow::Stop::Resumable(error) => error.with_rid(&rid).with_resume(resume.clone()),
            flow::Stop::Failed(error) => error.with_rid(&rid),
        })?;
    if status.registered && status.pending.is_none() {
        return Ok(status);
    }
    // The registry's pending work is an add when it has a requester, and
    // otherwise a removal or, for a registered repository, a restore.
    let (registration, settling) = match &status.pending {
        None => ("is not registered with WeForge", None),
        Some(pending) if pending.unverified => ("has an add pending with WeForge", Some("add")),
        Some(_) if status.registered => ("has a restore pending with WeForge", Some("restore")),
        Some(_) => ("has a removal pending with WeForge", None),
    };
    let mut error = Error::new(
        ErrorCode::PermissionDenied,
        format!(
            "{rid} {registration}, and only its delegates can register it: {}. This profile's identity is not one of them.",
            observation.delegates.join(", ")
        ),
    );
    error.recovery = match settling {
        Some(work) => format!("Run weforge init again once the {work} completes."),
        None => "Ask a delegate to run weforge init in their copy of the repository.".into(),
    };
    Err(error.with_rid(&rid))
}

/// Seeds the repository, adds the seed peer to the node configuration and
/// announces the repository only once the registry has accepted the add or
/// reported it pending.
struct SeedAnnouncer<'a> {
    profile: &'a Path,
    rid: &'a str,
    creator: &'a str,
    config: &'a RegistryConfig,
    connection: Option<node::PreparedSeedConnection>,
}

impl flow::Announce for SeedAnnouncer<'_> {
    fn announce(
        &mut self,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<(), flow::AnnounceError> {
        if self.connection.is_none() {
            processes
                .check_cancelled()
                .map_err(flow::AnnounceError::Fatal)?;
            radicle::ensure_seeded(self.profile, self.rid).map_err(flow::AnnounceError::Fatal)?;
            let prepared = node::prepare_seed(
                self.profile,
                self.rid,
                self.creator,
                self.config.seed_nid(),
                self.config.seed_address(),
                processes,
            )
            .map_err(flow::AnnounceError::Fatal)?;
            self.connection = Some(prepared);
        }
        if let Some(connection) = self.connection.as_mut() {
            connection.announce(processes, deadline)
        } else {
            Ok(())
        }
    }
}

fn register(
    rid: &str,
    local: &Local,
    config: &RegistryConfig,
    env: &Environment,
    resume: &Resume,
) -> Result<flow::Registered, Error> {
    let creator = local
        .did
        .strip_prefix("did:key:")
        .ok_or_else(|| state::conflict("The profile's identity is not a did:key."))?;
    let mut announcer = SeedAnnouncer {
        profile: &local.profile,
        rid,
        creator,
        config,
        connection: None,
    };
    let client = Client::new(config)?;
    env.processes.check_cancelled()?;
    let deadline = registration_deadline(env)?;
    // The signer is made at the first add, so a registered repository, or
    // one whose add is already pending, needs no key.
    let signer = || {
        require_signer(local)?;
        radicle::profile_signer(&local.profile, env)
    };
    flow::register(
        &client,
        signer,
        rid,
        &mut announcer,
        &env.processes,
        deadline,
    )
    .map_err(|stop| match stop {
        flow::Stop::Resumable(error) => error.with_rid(rid).with_resume(resume.clone()),
        flow::Stop::Failed(error) => error.with_rid(rid),
    })
}

fn ready(
    root: &Path,
    rid: &str,
    outcome: Outcome,
    warnings: Vec<String>,
    url: &str,
    wrote: Option<&str>,
    artifact_downloads: Option<ArtifactDownloads>,
) -> Report {
    let mut next_steps = vec![format!("View it at {url}.")];
    if let Some(host) = wrote {
        next_steps.push(format!("Wrote {} (seed: {host}).", declaration::PATH));
    }
    Report {
        schema_version: 1,
        status: "ready".into(),
        path: Some(root.to_path_buf()),
        rid: Some(rid.into()),
        warnings,
        error: None,
        resume: None,
        next_steps,
        tools: vec![],
        artifact_downloads,
        registered: None,
        services: None,
        outcome: Some(outcome),
    }
}

/// The command that resumes this run: the invocation itself, in the
/// directory it was run in, every option as given. It is written in one
/// form whatever form it was given in: the options first, a valued one as
/// `--option=VALUE` so that a value beginning with `-` parses, then
/// `DIRECTORY` last, after `--` when it begins with `-` (everything after
/// `--` is positional, so nothing follows it). Nothing in it is secret: a
/// passphrase arrives through `RAD_PASSPHRASE` or a prompt. `remove` builds
/// its resume command the same way. A repairing run passes the request it
/// reports instead of the one it was given (see `initialize`).
#[must_use]
pub fn resume(request: &InitRequest, env: &Environment) -> Resume {
    let mut argv: Vec<String> = vec!["weforge".into(), "init".into()];
    for (option, value) in [
        ("--name", &request.name),
        ("--description", &request.description),
        ("--existing", &request.existing),
        ("--alias", &request.alias),
    ] {
        if let Some(value) = value {
            argv.push(format!("{option}={value}"));
        }
    }
    if request.protect_key {
        argv.push("--protect-key".into());
    }
    if let Some(timeout) = &request.timeout {
        argv.push(format!("--timeout={timeout}"));
    }
    for (flag, given) in [
        ("--json", request.json),
        ("--no-install", request.no_install),
        ("--no-startup", request.no_startup),
        ("--external-node", request.external_node),
    ] {
        if given {
            argv.push(flag.into());
        }
    }
    if let Some(directory) = &request.directory {
        let directory = directory.to_string_lossy().into_owned();
        if directory.starts_with('-') {
            argv.push("--".into());
        }
        argv.push(directory);
    }
    Resume {
        cwd: env.cwd.clone(),
        argv,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_non_delegates_overflowing_registration_deadline_is_invalid_input() {
        let temp = tempfile::tempdir().unwrap();
        let mut env = Environment::new(temp.path().to_owned(), temp.path().to_owned());
        env.seed_timeout = std::time::Duration::MAX;
        let config = RegistryConfig::new(
            "http://127.0.0.1:9/registry/v1",
            registry::config::PRODUCTION_SEED_NID,
            "127.0.0.1:8776",
        )
        .unwrap();
        let observation = Observation {
            radicle: Radicle::Present("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5".into()),
            delegate: false,
            delegates: vec![],
            warnings: vec![],
        };
        let resume = Resume {
            cwd: temp.path().to_owned(),
            argv: vec![],
        };
        let error = not_a_delegate(&observation, &config, &env, &resume).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidInput);
    }
}
