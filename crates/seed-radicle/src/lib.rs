mod contents;
mod process;
mod repository;
mod storage;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Instant;

use conventions::Stop;
use thiserror::Error;

pub use contents::Contents;
pub use radicle::git::{BranchName, Oid};
pub use radicle::identity::RepoId as Rid;
pub use radicle::identity::Visibility;
pub use radicle::node::NodeId as Nid;
pub use radicle::node::policy::{Scope, SeedPolicy, SeedingPolicy};
pub use repository::{ReadError, Repository};

/// What a repository's identity document records: its delegates and its
/// visibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalIdentity {
    /// Nodes entrusted to update the repository identity.
    pub delegates: Vec<Nid>,
    /// Repository visibility declared by the canonical identity.
    pub visibility: Visibility,
}

impl CanonicalIdentity {
    /// The delegates and visibility `document` records.
    fn of(document: &radicle::identity::Doc) -> Self {
        Self {
            delegates: document
                .delegates()
                .iter()
                .map(|delegate| *delegate.as_key())
                .collect(),
            visibility: document.visibility().clone(),
        }
    }
}

/// Result of checking every object reachable from one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsckResult {
    /// Whether Git accepted the reachable object graph.
    pub success: bool,
    /// Whether the complete diagnostic stream reported missing content.
    pub missing: bool,
    /// Bounded diagnostic output suitable for an operator-facing error.
    pub diagnostics: String,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("cannot spawn {executable}: {source}")]
    Spawn {
        executable: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Radicle command exited with {status}: {stderr}")]
    Exit {
        status: ExitStatus,
        stderr: String,
        truncated: bool,
    },
    #[error("Radicle command timed out")]
    TimedOut,
    #[error("Radicle command was cancelled")]
    Cancelled,
    #[error("cannot read {context}: {detail}")]
    Read {
        context: &'static str,
        detail: String,
    },
    /// A redirected or non-directory storage path, `commondir`, grafts, or a
    /// symlink: the repository layout is not RID-local.
    #[error("unsafe storage: {0}")]
    UnsafeStorage(String),
    /// Shallow, promisor or alternate object storage: objects the repository
    /// relies on may live outside it.
    #[error("unsupported external object storage: {0}")]
    ExternalObjects(String),
    /// The profile's home does not exist or is not a directory.
    #[error("Radicle home is not a directory: {}", .0.display())]
    NoHome(PathBuf),
}

/// A clonable flag used to stop a running Radicle action. It reads a
/// [`Stop`], so that a program's one stop request is also what cancels its
/// Radicle actions.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken(Stop);

impl CancellationToken {
    /// Create a token in the running state, which no signal reaches.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a token that `stop` cancels: the stop request a program
    /// observes, or the one its command ending records.
    #[must_use]
    pub fn from_stop(stop: Stop) -> Self {
        Self(stop)
    }

    /// Request cancellation. All clones observe the request, and so does
    /// the [`Stop`] the token was made from.
    pub fn cancel(&self) {
        self.0.request();
    }

    /// Return whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_requested()
    }
}

/// Read and action access to one explicit Radicle profile.
#[derive(Debug)]
pub struct Profile {
    home: PathBuf,
    rad_bin: PathBuf,
}

impl Profile {
    /// Select a profile and the `rad` executable used for actions.
    ///
    /// Actions reap only the children they start. A host program must not
    /// reap children it did not start (for example by ignoring `SIGCHLD`),
    /// or an action cannot tell when its child exits.
    ///
    /// An existing home is resolved to its canonical path. Neither path needs
    /// to exist yet: each read and action reports a missing profile or
    /// executable when it needs one, and the storage checks resolve the paths
    /// they rely on themselves.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Read`] when the profile or executable path cannot be
    /// made absolute.
    pub fn open(home: impl AsRef<Path>, rad_bin: impl AsRef<Path>) -> Result<Self, Error> {
        let home = home.as_ref();
        let home = std::fs::canonicalize(home)
            .or_else(|_| std::path::absolute(home))
            .map_err(|error| Error::Read {
                context: "Radicle home",
                detail: error.to_string(),
            })?;
        let supplied = rad_bin.as_ref();
        let rad_bin = if supplied.components().count() > 1 {
            std::path::absolute(supplied).map_err(|error| Error::Read {
                context: "Radicle executable path",
                detail: error.to_string(),
            })?
        } else {
            supplied.to_owned()
        };
        Ok(Self { home, rad_bin })
    }

    /// The profile's home directory.
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Require the home to be a directory. [`Profile::open`] accepts a home
    /// that does not exist yet; a caller that must not mistake a mistyped path
    /// for an empty profile asks for this first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoHome`] when the home is missing or is not a
    /// directory.
    pub fn require_home(&self) -> Result<(), Error> {
        if self.home.is_dir() {
            Ok(())
        } else {
            Err(Error::NoHome(self.home.clone()))
        }
    }

    /// Establish an allow/all seed policy without fetching repository data.
    ///
    /// # Errors
    ///
    /// Returns a child-process error when `rad seed` cannot be run to
    /// completion before the deadline or cancellation request.
    pub fn seed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        self.run_rad(
            ["seed", "--scope", "all", "--no-fetch", &rid.to_string()],
            deadline,
            cancellation,
        )
    }

    /// Read the identity document pointed to by the local canonical identity ref.
    ///
    /// # Errors
    ///
    /// Returns a storage or read error when the repository is unsafe,
    /// `refs/rad/id` is absent, or its identity document is unusable.
    pub fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, Error> {
        use radicle::storage::ReadRepository as _;

        let repository = storage::checked_repository(&self.home, rid)?;
        let head = repository
            .backend
            .refname_to_id("refs/rad/id")
            .map_err(|error| Error::Read {
                context: "canonical identity reference",
                detail: error.to_string(),
            })?;
        let document = repository
            .identity_doc_at(head.into())
            .map_err(|error| Error::Read {
                context: "canonical identity document",
                detail: error.to_string(),
            })?;
        Ok(CanonicalIdentity::of(&document))
    }

    /// Read the repository's explicit native seed policy.
    ///
    /// A missing row, or a policy database the node has not yet created,
    /// returns `Ok(None)`; the node's default policy is not substituted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Read`] when the read-only policy store cannot be opened
    /// or queried.
    pub fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, Error> {
        let database = self.home.join("node").join("policies.db");
        match std::fs::symlink_metadata(&database) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            _ => {}
        }
        let policies =
            radicle::node::policy::store::Store::reader(database).map_err(|error| Error::Read {
                context: "Radicle policy store",
                detail: error.to_string(),
            })?;
        policies.seed_policy(rid).map_err(|error| Error::Read {
            context: "Radicle repository policy",
            detail: error.to_string(),
        })
    }

    /// Read all explicit allow policies, ordered by RID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Read`] when the read-only policy store contains an
    /// unreadable row or cannot be opened or queried.
    pub fn allowed_policies(&self) -> Result<Vec<SeedPolicy>, Error> {
        let policies =
            radicle::node::policy::store::Store::reader(self.home.join("node").join("policies.db"))
                .map_err(|error| Error::Read {
                    context: "Radicle policy store",
                    detail: error.to_string(),
                })?;
        let entries = policies.seed_policies().map_err(|error| Error::Read {
            context: "Radicle repository policies",
            detail: error.to_string(),
        })?;
        let mut allowed = entries
            .map(|entry| {
                entry.map_err(|error| Error::Read {
                    context: "Radicle repository policy",
                    detail: error.to_string(),
                })
            })
            .filter_map(|entry| match entry {
                Ok(policy) if policy.policy.is_allow() => Some(Ok(policy)),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        allowed.sort_by_key(|policy| policy.rid);
        Ok(allowed)
    }

    /// Read `refs/heads/*` tips published in one delegate namespace.
    ///
    /// # Errors
    ///
    /// Returns a storage or read error when the repository is unsafe or its
    /// namespaced references cannot be read.
    pub fn delegate_branches(
        &self,
        rid: &Rid,
        nid: &Nid,
    ) -> Result<BTreeMap<BranchName, Oid>, Error> {
        use radicle::storage::ReadRepository as _;

        let repository = storage::checked_repository(&self.home, rid)?;
        let references = repository.references_of(nid).map_err(|error| Error::Read {
            context: "delegate references",
            detail: error.to_string(),
        })?;
        Ok(references
            .iter()
            .filter(|(name, _)| name.as_str().starts_with("refs/heads/"))
            .map(|(name, oid)| (name.clone(), *oid))
            .collect())
    }

    /// Remove the repository's native seed policy.
    ///
    /// # Errors
    ///
    /// Returns a child-process error when `rad unseed` cannot be run to
    /// completion before the deadline or cancellation request.
    pub fn unseed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        self.run_rad(["unseed", &rid.to_string()], deadline, cancellation)
    }

    /// Ask the running node to fetch the repository before the deadline.
    ///
    /// Success means only that `rad sync --fetch` exited successfully. Callers
    /// must perform a later read to establish that a usable copy exists.
    ///
    /// # Errors
    ///
    /// Returns a child-process error when the command fails, is cancelled, or
    /// cannot complete before the deadline.
    pub fn fetch(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        let seconds = deadline.saturating_duration_since(Instant::now()).as_secs();
        if seconds == 0 {
            return Err(Error::TimedOut);
        }
        self.run_rad(
            [
                "sync",
                "--fetch",
                "--timeout",
                &format!("{seconds}s"),
                &rid.to_string(),
            ],
            deadline,
            cancellation,
        )
    }

    /// Remove only this profile's literal `storage/<rid>` directory.
    ///
    /// Returns `true` when the RID path is absent after the attempt.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsafeStorage`] for redirected or non-directory paths,
    /// and [`Error::Read`] for filesystem failures.
    pub fn delete_storage(&self, rid: &Rid) -> Result<bool, Error> {
        storage::delete_storage(&self.home, rid)
    }

    /// Open a repository only after validating its RID-local storage layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsafeStorage`] for redirects or paths outside the RID
    /// directory and [`Error::ExternalObjects`] for shallow, promisor or
    /// alternate object storage. Incomplete storage and other repository-open
    /// failures return [`Error::Read`].
    pub fn repository(&self, rid: &Rid) -> Result<Repository, Error> {
        storage::checked_repository(&self.home, rid).map(Repository::new)
    }

    /// Check all objects reachable from `commit` in safely validated RID storage.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the repository is unsafe and a child-process
    /// error when Git cannot be run before the deadline or cancellation request.
    pub fn fsck_commit(
        &self,
        rid: &Rid,
        commit: &Oid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<FsckResult, Error> {
        let repository = storage::checked_repository(&self.home, rid)?;
        let result = process::run_fsck(
            Path::new("git"),
            &self.home,
            repository.backend.path(),
            &commit.to_string(),
            deadline,
            cancellation,
        )?;
        Ok(FsckResult {
            success: result.success,
            missing: result.missing,
            diagnostics: result.diagnostics,
        })
    }

    /// Read what a repository holds for `WeForge`'s usage statistics: the keys
    /// with signed namespaces, release records, patches and issues in any
    /// state from the COB cache, and commits on the canonical default branch.
    ///
    /// Nothing is written. The COB cache (`cobs/cache.db`) is opened
    /// read-only and must be at the current schema version.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the repository is unsafe or unreadable,
    /// [`Error::Read`] with context `"COB cache"` when the cache is missing or
    /// out of date, and a child-process error when Git cannot count commits
    /// before the deadline or cancellation request.
    pub fn contents(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<Contents, Error> {
        let repository = storage::checked_repository(&self.home, rid)?;
        contents::read(&self.home, &repository, deadline, cancellation)
    }

    fn run_rad<const N: usize>(
        &self,
        arguments: [&str; N],
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        process::run(&self.rad_bin, &self.home, arguments, deadline, cancellation)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use test_fixture::write_executable;

    use super::{CancellationToken, Error, Profile, Rid, Scope, SeedingPolicy};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "seed-radicle-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn profile_with_rad(script: &str) -> (PathBuf, Profile) {
        let home = temp_dir("profile");
        fs::create_dir(home.join("storage")).unwrap();
        fs::create_dir(home.join("node")).unwrap();
        let rad = home.join("fake-rad");
        // Not `fs::write`: an in-process write races other tests' forks
        // into ETXTBSY when the script runs; see `write_executable`.
        write_executable(&rad, &format!("#!/bin/sh\n{script}\n"));
        let profile = Profile::open(&home, &rad).unwrap();
        (home, profile)
    }

    #[test]
    fn require_home_accepts_a_directory_and_refuses_a_missing_path_or_a_file() {
        let root = temp_dir("require-home");
        let file = root.join("file");
        fs::write(&file, b"").unwrap();
        let missing = root.join("missing");

        assert!(Profile::open(&root, "rad").unwrap().require_home().is_ok());
        for home in [&missing, &file] {
            let error = Profile::open(home, "rad")
                .unwrap()
                .require_home()
                .unwrap_err();
            assert!(
                matches!(&error, Error::NoHome(path) if path == home),
                "{error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!("Radicle home is not a directory: {}", home.display())
            );
        }
        assert!(!missing.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nonzero_action_captures_bounded_stderr() {
        let (home, profile) = profile_with_rad("head -c 100000 /dev/zero >&2; exit 23");
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let error = profile
            .seed(
                &rid,
                Instant::now() + Duration::from_secs(2),
                &CancellationToken::new(),
            )
            .unwrap_err();

        match error {
            Error::Exit {
                status,
                stderr,
                truncated,
            } => {
                assert_eq!(status.code(), Some(23));
                assert_eq!(stderr.len(), 65_536);
                assert!(truncated);
            }
            other => panic!("expected child exit, got {other:?}"),
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn deadline_kills_and_reaps_running_action() {
        let (home, profile) = profile_with_rad("while :; do :; done");
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let started = Instant::now();
        let error = profile
            .unseed(
                &rid,
                started + Duration::from_millis(100),
                &CancellationToken::new(),
            )
            .unwrap_err();

        assert!(matches!(error, Error::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(2));
        fs::remove_dir_all(home).unwrap();
    }

    /// Whether `pid` has exited, allowing a moment for the kill to land.
    fn exits_soon(pid: &str) -> bool {
        let stat = format!("/proc/{pid}/stat");
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            match fs::read_to_string(&stat) {
                Err(_) => return true,
                Ok(line)
                    if line
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')) =>
                {
                    return true;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        false
    }

    #[test]
    fn deadline_holds_when_a_descendant_keeps_the_output_open() {
        for script in [
            "sleep 8 & echo $! > \"$RAD_HOME/descendant\"; exit 0",
            "sleep 8 & echo $! > \"$RAD_HOME/descendant\"; sleep 30",
        ] {
            let (home, profile) = profile_with_rad(script);
            let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
            let started = Instant::now();

            let error = profile
                .seed(
                    &rid,
                    started + Duration::from_secs(1),
                    &CancellationToken::new(),
                )
                .unwrap_err();

            assert!(matches!(error, Error::TimedOut), "{script}: {error:?}");
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{script}: took {:?}",
                started.elapsed()
            );
            let descendant = fs::read_to_string(home.join("descendant")).unwrap();
            assert!(
                exits_soon(descendant.trim()),
                "{script}: descendant survived"
            );
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn actions_run_in_their_own_process_group_without_a_terminal_input() {
        let (home, profile) = profile_with_rad(
            "ps -o pgid= -p $$ > \"$RAD_HOME/group\"; ps -o pgid= -p $PPID > \"$RAD_HOME/parent-group\"; cat > \"$RAD_HOME/input\"",
        );
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();

        profile
            .unseed(
                &rid,
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new(),
            )
            .unwrap();

        let group = fs::read_to_string(home.join("group")).unwrap();
        let parent = fs::read_to_string(home.join("parent-group")).unwrap();
        assert_ne!(group.trim(), parent.trim());
        assert_eq!(fs::read(home.join("input")).unwrap(), b"");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn cancellation_before_spawn_is_reported() {
        let (home, profile) = profile_with_rad("exit 0");
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = profile
            .seed(&rid, Instant::now() + Duration::from_secs(2), &cancellation)
            .unwrap_err();
        assert!(matches!(error, Error::Cancelled));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn cancellation_kills_and_reaps_running_action() {
        let (home, profile) = profile_with_rad("while :; do :; done");
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let cancellation = CancellationToken::new();
        let trigger = cancellation.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            trigger.cancel();
        });
        let started = Instant::now();

        let error = profile
            .unseed(&rid, started + Duration::from_secs(5), &cancellation)
            .unwrap_err();

        canceller.join().unwrap();
        assert!(matches!(error, Error::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn actions_pass_the_settled_rad_arguments() {
        let (home, profile) = profile_with_rad("printf '%s\\n' \"$@\" > \"$RAD_HOME/args\"");
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let deadline = || Instant::now() + Duration::from_secs(3);
        let cancellation = CancellationToken::new();

        profile.seed(&rid, deadline(), &cancellation).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("args")).unwrap(),
            format!("seed\n--scope\nall\n--no-fetch\n{rid}\n")
        );
        profile.unseed(&rid, deadline(), &cancellation).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("args")).unwrap(),
            format!("unseed\n{rid}\n")
        );
        profile.fetch(&rid, deadline(), &cancellation).unwrap();
        let arguments = fs::read_to_string(home.join("args")).unwrap();
        let lines = arguments.lines().collect::<Vec<_>>();
        assert_eq!(lines[0..3], ["sync", "--fetch", "--timeout"]);
        assert!(lines[3].ends_with('s'));
        assert_eq!(lines[4], rid.to_string());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn policy_reads_return_explicit_allowed_entries_only() {
        let (home, profile) = profile_with_rad("exit 0");
        let allowed = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let blocked = Rid::from_str("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
        let mut policies =
            radicle::node::policy::store::Store::open(home.join("node").join("policies.db"))
                .unwrap();
        policies.seed(&allowed, Scope::All).unwrap();
        policies
            .set_seed_policy(&blocked, radicle::node::policy::Policy::Block)
            .unwrap();

        assert!(matches!(
            profile.policy(&allowed).unwrap().unwrap().policy,
            SeedingPolicy::Allow { scope: Scope::All }
        ));
        assert!(matches!(
            profile.policy(&blocked).unwrap().unwrap().policy,
            SeedingPolicy::Block
        ));
        let entries = profile.allowed_policies().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].rid, allowed);
        fs::remove_dir_all(home).unwrap();
    }
}
