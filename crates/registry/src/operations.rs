use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::time::Instant;

use seed_radicle::{
    BranchName, CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Oid, Profile, Rid,
    Scope, SeedPolicy, SeedingPolicy,
};
use serde::Serialize;

use crate::ledger::{Ledger, now_timestamp, removable};
use crate::{Error, Registration};

/// What an add found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    /// This call recorded a new registration, which now awaits verification.
    Requested,
    /// This signer's registration already awaits verification; nothing
    /// changed.
    AlreadyPending,
    /// The repository is already registered; nothing changed.
    AlreadyRegistered,
}

/// What a remove found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    /// This call ended the registration; the seed now has the repository to
    /// remove.
    Deregistering,
    /// The repository was unregistered or already deregistering; nothing
    /// changed.
    NotRegistered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imported {
    pub imported: Vec<Rid>,
    pub skipped: Vec<Rid>,
    pub pending: Vec<Rid>,
}

/// An explicit native seed policy, serialized as `allow` or `block`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativePolicy {
    Allow,
    Block,
}

/// A native policy's scope, serialized as `all` or `followed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativeScope {
    All,
    Followed,
}

/// The repository's explicit native policy. A block policy always reports
/// scope `all`: the stored scope of a block row is not meaningful.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedingStatus {
    pub policy: NativePolicy,
    pub scope: NativeScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegateStatus {
    pub nid: Nid,
    pub branches: BTreeMap<BranchName, Oid>,
}

/// The status predicate's verdict, serialized as `verified` or `failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verification {
    Verified,
    Failed,
}

/// A verdict, with the predicate's failure code when it `Failed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetStatus {
    pub verification: Verification,
    pub error_code: Option<crate::ErrorCode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub registration: Registration,
    pub seeding: Option<SeedingStatus>,
    pub delegates: Vec<DelegateStatus>,
    pub target: Option<TargetStatus>,
    pub url: Option<String>,
}

#[allow(clippy::missing_errors_doc)]
pub trait Node {
    fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError>;
    fn seed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError>;
    fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError>;
    fn fetch(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError>;
    fn unseed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError>;
    fn delete_storage(&self, rid: &Rid) -> Result<bool, NodeError>;
}

impl Node for Profile {
    fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
        Profile::identity(self, rid)
    }

    fn seed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError> {
        Profile::seed(self, rid, deadline, cancellation)
    }

    fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
        Profile::policy(self, rid)
    }

    fn fetch(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError> {
        Profile::fetch(self, rid, deadline, cancellation)
    }

    fn unseed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError> {
        Profile::unseed(self, rid, deadline, cancellation)
    }

    fn delete_storage(&self, rid: &Rid) -> Result<bool, NodeError> {
        Profile::delete_storage(self, rid)
    }
}

#[derive(Debug)]
pub struct Registry {
    pub(crate) ledger: Ledger,
    pub(crate) held_lock: Option<Lock>,
}

/// The held reconcile lock, released explicitly when dropped.
///
/// Closing the descriptor alone would not release a `flock` while another
/// descriptor for the same open file exists, and a child that another thread
/// forks holds a copy of every descriptor until it runs `exec`, close-on-exec
/// or not. Unlocking releases it at once for every copy.
#[derive(Debug)]
pub(crate) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock_path(path: &Path) -> PathBuf {
    let mut value = OsString::from(path.as_os_str());
    value.push(".lock");
    PathBuf::from(value)
}

pub(crate) fn acquire_lock(path: &Path, busy_ok: bool) -> Result<Option<Lock>, Error> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(path))
        .map_err(|error| {
            Error::LockFailed(format!(
                "cannot open the registry's reconcile lock: {error}"
            ))
        })?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(Lock(lock))),
        Err(std::fs::TryLockError::WouldBlock) if busy_ok => Ok(None),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::LockFailed(
            "registry reconciliation is in progress".to_owned(),
        )),
        Err(std::fs::TryLockError::Error(error)) => Err(Error::LockFailed(format!(
            "cannot acquire the registry's reconcile lock: {error}"
        ))),
    }
}

fn interrupted() -> Error {
    Error::Interrupted("operation interrupted".to_owned())
}

fn target_status(result: Result<(), Error>) -> Result<TargetStatus, Error> {
    match result {
        Ok(()) => Ok(TargetStatus {
            verification: Verification::Verified,
            error_code: None,
        }),
        Err(error @ Error::Interrupted(_)) => Err(error),
        Err(error) => Ok(TargetStatus {
            verification: Verification::Failed,
            error_code: Some(error.code()),
        }),
    }
}

impl Registry {
    /// Open or initialize a version-one registry ledger.
    ///
    /// # Errors
    ///
    /// Returns a precise schema, corruption, contention, or durability error.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ledger::open(path).map(|ledger| Self {
            ledger,
            held_lock: None,
        })
    }

    /// Open an existing version-one ledger through a read-only connection,
    /// never creating, initializing or configuring it. Status uses this, as
    /// does `registry serve` for every add, remove and status call and
    /// `registry work` to refuse a missing ledger; add and remove still
    /// write through their own transactions.
    ///
    /// # Errors
    ///
    /// Returns `ledger-failed` when the file does not exist, and otherwise a
    /// precise schema, corruption, contention, or ledger error.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ledger::open_existing(path).map(|ledger| Self {
            ledger,
            held_lock: None,
        })
    }

    /// The registered repositories, in RID order: those whose
    /// [`Registration`] is registered. Reads through a read-only connection
    /// and never writes.
    ///
    /// # Errors
    ///
    /// Returns a precise schema, corruption, contention, or ledger error.
    pub fn registered(&self) -> Result<Vec<Rid>, Error> {
        self.ledger.registered()
    }

    /// Acquire the reconcile lock before opening or initializing the ledger.
    ///
    /// `Ok(None)` means another reconciler holds the lock.
    ///
    /// # Errors
    ///
    /// Returns a lock or ledger error without creating missing parent
    /// directories.
    pub fn open_for_reconcile(path: impl AsRef<Path>) -> Result<Option<Self>, Error> {
        let path = path.as_ref();
        let Some(lock) = acquire_lock(path, true)? else {
            return Ok(None);
        };
        Ledger::open(path).map(|ledger| {
            Some(Self {
                ledger,
                held_lock: Some(lock),
            })
        })
    }

    /// Acquire the import lock before opening or initializing the ledger.
    ///
    /// # Errors
    ///
    /// Returns `lock-failed` for contention and otherwise preserves precise
    /// lock and ledger errors.
    pub fn open_for_import(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let Some(lock) = acquire_lock(path, false)? else {
            return Err(Error::LockFailed(
                "registry reconciliation is in progress".to_owned(),
            ));
        };
        Ledger::open(path).map(|ledger| Self {
            ledger,
            held_lock: Some(lock),
        })
    }

    /// Record a delegate's request that a repository belong to `WeForge`.
    ///
    /// A new registration is [`Added::Requested`]. Adding a registered
    /// repository changes nothing and is [`Added::AlreadyRegistered`]; a
    /// repeat by the signer whose add is pending changes nothing and is
    /// [`Added::AlreadyPending`]. Another signer's add while one is
    /// unverified is refused, because reconciliation verifies only the first
    /// signer.
    ///
    /// # Errors
    ///
    /// Returns Interrupted when cancellation preceded the transaction,
    /// `unverified-add` while another signer's add of the repository is
    /// unverified, or a ledger error when the durable write cannot complete.
    pub fn add(
        &self,
        rid: &Rid,
        signer: &Nid,
        cancellation: &CancellationToken,
    ) -> Result<Added, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.add(rid, signer, &now_timestamp()?)
    }

    /// Authorize and durably mark removal using the node's local identity.
    ///
    /// Removing a registered repository is [`Removed::Deregistering`]. A
    /// repository that is unregistered or already deregistering changes
    /// nothing, makes no node call and is [`Removed::NotRegistered`].
    ///
    /// # Errors
    ///
    /// Returns pending-work, delegate, inspection, interruption, or ledger
    /// errors without mutating native state.
    pub fn remove<N: Node>(
        &self,
        rid: &Rid,
        signer: &Nid,
        node: &N,
        cancellation: &CancellationToken,
    ) -> Result<Removed, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        if !removable(&self.ledger.registration(rid)?)? {
            return Ok(Removed::NotRegistered);
        }
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        let identity = node.identity(rid).map_err(|error| match error {
            NodeError::Cancelled => interrupted(),
            other => Error::InspectionUnavailable(format!(
                "cannot inspect current repository delegates: {other}"
            )),
        })?;
        if !identity.delegates.contains(signer) {
            return Err(Error::NotDelegate(
                "authenticated signer is not a current delegate".to_owned(),
            ));
        }
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.mark_remove(rid, &now_timestamp()?)
    }

    /// Import every explicit native allow policy under the reconcile lock.
    ///
    /// # Errors
    ///
    /// Returns lock, policy-read, ledger, or interruption errors.
    pub fn import(
        &self,
        profile: &Profile,
        cancellation: &CancellationToken,
    ) -> Result<Imported, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        let _operation_lock = if self.held_lock.is_some() {
            None
        } else {
            acquire_lock(self.ledger.path(), false)?
        };
        let policies = profile.allowed_policies().map_err(|error| {
            Error::PolicyReadFailed(format!("cannot read native policies: {error}"))
        })?;
        let (mut imported, mut skipped, mut pending) =
            self.ledger.import(&policies, &now_timestamp()?)?;
        imported.sort_by_key(ToString::to_string);
        skipped.sort_by_key(ToString::to_string);
        pending.sort_by_key(ToString::to_string);
        Ok(Imported {
            imported,
            skipped,
            pending,
        })
    }

    /// Mark every complete registration for restore, then reconcile it.
    ///
    /// # Errors
    ///
    /// Returns interruption, ledger, lock, or stopping reconciliation errors.
    pub fn restore<N: Node>(
        &self,
        node: &N,
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<crate::ReconcileReport, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.mark_restore(&now_timestamp()?)?;
        self.reconcile(node, timeout, cancellation)
    }

    /// Read one repository's ledger and native status without mutation.
    ///
    /// # Errors
    ///
    /// Returns input, ledger, policy-read, predicate, or interruption errors.
    pub fn status(
        &self,
        rid: &Rid,
        profile: &Profile,
        target: Option<&crate::Target>,
        public_url: Option<&crate::PublicUrl>,
        cancellation: &CancellationToken,
    ) -> Result<Status, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        if target.is_some_and(|target| target.rid != *rid) {
            return Err(Error::InvalidTarget(
                "target RID does not match status RID".to_owned(),
            ));
        }
        let registration = self.ledger.registration(rid)?;
        if !profile.home().is_dir() {
            return Err(Error::RadicleCommandFailed(format!(
                "Radicle home is not a directory: {}",
                profile.home().display()
            )));
        }
        let seeding = profile
            .policy(rid)
            .map_err(|error| Error::PolicyReadFailed(error.to_string()))?
            .map(|policy| match policy.policy {
                SeedingPolicy::Allow { scope } => SeedingStatus {
                    policy: NativePolicy::Allow,
                    scope: match scope {
                        Scope::All => NativeScope::All,
                        Scope::Followed => NativeScope::Followed,
                    },
                },
                SeedingPolicy::Block => SeedingStatus {
                    policy: NativePolicy::Block,
                    scope: NativeScope::All,
                },
            });
        let delegates = match profile.identity(rid) {
            Ok(identity) => {
                let mut values = Vec::new();
                for nid in identity.delegates {
                    let Ok(branches) = profile.delegate_branches(rid, &nid) else {
                        values.clear();
                        break;
                    };
                    values.push(DelegateStatus { nid, branches });
                }
                values
            }
            Err(_) => Vec::new(),
        };
        let target = target
            .map(|target| {
                target_status(crate::predicate::verify(
                    profile,
                    rid,
                    target,
                    Instant::now() + Duration::from_secs(60),
                    cancellation,
                ))
            })
            .transpose()?;
        Ok(Status {
            registration,
            seeding,
            delegates,
            target,
            url: public_url.map(|public_url| public_url.repository(rid)),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::str::FromStr as _;
    use std::sync::Mutex;
    use std::time::Instant;

    use seed_radicle::{
        BranchName, CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Oid, Profile,
        Rid, Scope, Visibility,
    };

    use crate::fixture::{CREATOR, Graph, OTHER, ledger_rows, ledger_sql, temp_dir};
    use crate::{
        DeregistrationCause, Error, ErrorCode, ExplorerUrl, Host, PublicUrl, Registration,
    };

    use super::{
        Added, DelegateStatus, NativePolicy, NativeScope, Node, Registry, Removed, SeedingStatus,
        TargetStatus, Verification, target_status,
    };

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

    /// A node that answers only identity reads, from a fixed delegate list or
    /// with a read failure, and counts them. Any other call fails the test.
    struct IdentityNode {
        delegates: Option<Vec<Nid>>,
        reads: Mutex<usize>,
    }

    impl IdentityNode {
        fn new(delegates: Option<Vec<Nid>>) -> Self {
            Self {
                delegates,
                reads: Mutex::new(0),
            }
        }

        fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }
    }

    impl Node for IdentityNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            *self.reads.lock().unwrap() += 1;
            self.delegates
                .clone()
                .map(|delegates| CanonicalIdentity {
                    delegates,
                    visibility: Visibility::Public,
                })
                .ok_or_else(|| NodeError::Read {
                    context: "canonical identity reference",
                    detail: "missing".to_owned(),
                })
        }

        fn seed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("remove must not seed")
        }

        fn policy(&self, _rid: &Rid) -> Result<Option<seed_radicle::SeedPolicy>, NodeError> {
            panic!("remove must not read policy")
        }

        fn fetch(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("remove must not fetch")
        }

        fn unseed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("remove must not unseed")
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            panic!("remove must not delete storage")
        }
    }

    /// A ledger in which `rid`'s registration is complete.
    fn settled(directory: &Path, rid: &Rid) -> Registry {
        let registry = Registry::open(directory.join("ledger.sqlite3")).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        registry.add(rid, &nid, &CancellationToken::new()).unwrap();
        let generation = registry.ledger.pending().unwrap().remove(0).generation;
        assert!(registry.ledger.settle(&generation).unwrap());
        registry
    }

    #[test]
    fn add_observes_cancellation_before_mutating_the_ledger() {
        let directory = temp_dir("add-cancel");
        let registry = Registry::open(directory.join("ledger.sqlite3")).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        assert_eq!(
            registry.add(&rid, &nid, &cancel).unwrap_err().code(),
            ErrorCode::Interrupted
        );
        assert!(registry.ledger.pending().unwrap().is_empty());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn add_during_another_signers_unverified_add_fails_retryably_without_changes() {
        let directory = temp_dir("add-other-signer");
        let ledger = directory.join("ledger.sqlite3");
        let registry = Registry::open(&ledger).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let cancel = CancellationToken::new();
        registry
            .add(&rid, &Nid::from_str(OTHER).unwrap(), &cancel)
            .unwrap();
        let before = ledger_rows(&ledger);

        let refused = registry
            .add(&rid, &Nid::from_str(CREATOR).unwrap(), &cancel)
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::UnverifiedAdd);
        assert!(refused.retryable());
        assert_eq!(ledger_rows(&ledger), before);

        let repeated = registry
            .add(&rid, &Nid::from_str(OTHER).unwrap(), &cancel)
            .unwrap();
        assert_eq!(repeated, Added::AlreadyPending);
        assert_eq!(ledger_rows(&ledger), before);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn add_reports_registered_only_once_the_registration_is_complete() {
        let directory = temp_dir("add-registered");
        let registry = Registry::open(directory.join("ledger.sqlite3")).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let creator = Nid::from_str(CREATOR).unwrap();
        let cancel = CancellationToken::new();

        let first = registry.add(&rid, &creator, &cancel).unwrap();
        assert_eq!(first, Added::Requested);
        let repeated = registry.add(&rid, &creator, &cancel).unwrap();
        assert_eq!(repeated, Added::AlreadyPending);

        let generation = registry.ledger.pending().unwrap().remove(0).generation;
        assert!(registry.ledger.settle(&generation).unwrap());
        let other = registry
            .add(&rid, &Nid::from_str(OTHER).unwrap(), &cancel)
            .unwrap();
        assert_eq!(other, Added::AlreadyRegistered);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn status_reports_registered_only_once_the_registration_is_complete() {
        let graph = Graph::new("status-registered");
        graph.seed_policy();
        let registry = Registry::open(graph.root.join("ledger.sqlite3")).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        registry
            .add(&graph.rid, &nid, &CancellationToken::new())
            .unwrap();

        let pending = status_of(&registry, &graph, None).unwrap();
        assert!(matches!(
            pending.registration,
            Registration::Pending { requested_by, .. } if requested_by == nid
        ));

        let generation = registry.ledger.pending().unwrap().remove(0).generation;
        assert!(registry.ledger.settle(&generation).unwrap());
        let complete = status_of(&registry, &graph, None).unwrap();
        assert!(matches!(
            complete.registration,
            Registration::Registered {
                restore_requested_at: None,
                ..
            }
        ));

        registry
            .ledger
            .mark_restore(&crate::ledger::now_timestamp().unwrap())
            .unwrap();
        let restoring = status_of(&registry, &graph, None).unwrap();
        assert!(matches!(
            restoring.registration,
            Registration::Registered {
                restore_requested_at: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn status_reports_a_repository_that_is_deregistering_with_its_cause() {
        let graph = Graph::new("status-deregistering");
        let ledger = graph.root.join("ledger.sqlite3");
        let registry = Registry::open(&ledger).unwrap();
        let requested_at = "2026-09-24T12:00:00Z";
        let rid = graph.rid;

        ledger_sql(
            &ledger,
            &format!("INSERT INTO pending VALUES ('{rid}', NULL, '{requested_at}')"),
        );
        assert_eq!(
            status_of(&registry, &graph, None).unwrap().registration,
            Registration::Deregistering {
                requested_at: requested_at.to_owned(),
                cause: DeregistrationCause::Removed,
            }
        );

        ledger_sql(
            &ledger,
            &format!("UPDATE pending SET requested_by = '{CREATOR}'"),
        );
        assert_eq!(
            status_of(&registry, &graph, None).unwrap().registration,
            Registration::Deregistering {
                requested_at: requested_at.to_owned(),
                cause: DeregistrationCause::Rejected,
            }
        );
    }

    #[test]
    fn remove_of_an_unregistered_rid_succeeds_without_native_work() {
        let directory = temp_dir("remove-unregistered");
        let ledger = directory.join("ledger.sqlite3");
        let registry = Registry::open(&ledger).unwrap();
        let node = IdentityNode::new(None);
        let rid = Rid::from_str(RID).unwrap();

        let removed = registry
            .remove(
                &rid,
                &Nid::from_str(CREATOR).unwrap(),
                &node,
                &CancellationToken::new(),
            )
            .unwrap();

        assert_eq!(removed, Removed::NotRegistered);
        assert_eq!(node.reads(), 0);
        assert_eq!(ledger_rows(&ledger), (Vec::new(), Vec::new()));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn remove_of_a_deregistering_rid_succeeds_without_native_work() {
        let rid = Rid::from_str(RID).unwrap();
        for requester in ["NULL".to_owned(), format!("'{OTHER}'")] {
            let directory = temp_dir("remove-deregistering");
            let ledger = directory.join("ledger.sqlite3");
            let registry = Registry::open(&ledger).unwrap();
            ledger_sql(
                &ledger,
                &format!(
                    "INSERT INTO pending VALUES ('{RID}', {requester}, '2026-09-24T12:00:00Z')"
                ),
            );
            let before = ledger_rows(&ledger);
            let node = IdentityNode::new(None);

            let removed = registry
                .remove(
                    &rid,
                    &Nid::from_str(CREATOR).unwrap(),
                    &node,
                    &CancellationToken::new(),
                )
                .unwrap();

            assert_eq!(removed, Removed::NotRegistered, "{requester}");
            assert_eq!(node.reads(), 0);
            assert_eq!(ledger_rows(&ledger), before);
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn remove_refuses_pending_work_without_native_work_or_changes() {
        let directory = temp_dir("remove-pending");
        let ledger = directory.join("ledger.sqlite3");
        let registry = Registry::open(&ledger).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        let cancel = CancellationToken::new();
        let node = IdentityNode::new(Some(vec![nid]));
        registry.add(&rid, &nid, &cancel).unwrap();
        let before = ledger_rows(&ledger);

        let unverified = registry.remove(&rid, &nid, &node, &cancel).unwrap_err();
        assert_eq!(unverified.code(), ErrorCode::UnverifiedAdd);
        assert!(unverified.retryable());
        assert_eq!(ledger_rows(&ledger), before);

        ledger_sql(&ledger, "UPDATE pending SET requested_by = NULL");
        let before = ledger_rows(&ledger);
        let pending = registry.remove(&rid, &nid, &node, &cancel).unwrap_err();
        assert_eq!(pending.code(), ErrorCode::ReconciliationPending);
        assert!(pending.retryable());
        assert_eq!(ledger_rows(&ledger), before);
        assert_eq!(node.reads(), 0);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn remove_by_a_current_delegate_marks_pending_removal() {
        let directory = temp_dir("remove-delegate");
        let ledger = directory.join("ledger.sqlite3");
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        let registry = settled(&directory, &rid);
        let node = IdentityNode::new(Some(vec![Nid::from_str(OTHER).unwrap(), nid]));

        let removed = registry
            .remove(&rid, &nid, &node, &CancellationToken::new())
            .unwrap();

        assert_eq!(removed, Removed::Deregistering);
        assert_eq!(node.reads(), 1);
        let (repositories, pending) = ledger_rows(&ledger);
        assert!(repositories.is_empty());
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].0.as_str(), &pending[0].1), (RID, &None));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn remove_refuses_non_delegates_and_unavailable_identity_without_changes() {
        let directory = temp_dir("remove-refused");
        let ledger = directory.join("ledger.sqlite3");
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        let registry = settled(&directory, &rid);
        let before = ledger_rows(&ledger);

        let outsider = IdentityNode::new(Some(vec![Nid::from_str(OTHER).unwrap()]));
        let refused = registry
            .remove(&rid, &nid, &outsider, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::NotDelegate);
        assert!(!refused.retryable());
        assert_eq!(ledger_rows(&ledger), before);

        let unavailable = IdentityNode::new(None);
        let refused = registry
            .remove(&rid, &nid, &unavailable, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InspectionUnavailable);
        assert!(refused.retryable());
        assert_eq!(ledger_rows(&ledger), before);
        fs::remove_dir_all(directory).unwrap();
    }

    fn status_of(
        registry: &Registry,
        graph: &Graph,
        target: Option<&crate::Target>,
    ) -> Result<super::Status, Error> {
        registry.status(
            &graph.rid,
            &graph.profile(),
            target,
            Some(&PublicUrl::new(
                Host::from_str("seed.example.com").unwrap(),
                None,
            )),
            &CancellationToken::new(),
        )
    }

    #[test]
    fn status_reports_ledger_policy_delegates_and_url_without_mutation() {
        let graph = Graph::new("status");
        graph.seed_policy();
        let ledger = graph.root.join("ledger.sqlite3");
        let registry = Registry::open(&ledger).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        registry
            .add(&graph.rid, &nid, &CancellationToken::new())
            .unwrap();
        let (repositories, pending) = ledger_rows(&ledger);
        let before = (
            fs::read(&ledger).unwrap(),
            fs::read(graph.home.join("node/policies.db")).unwrap(),
            graph.storage_git(&["show-ref"]),
        );

        let status = status_of(&registry, &graph, None).unwrap();

        assert_eq!(
            status.registration,
            Registration::Pending {
                requested_by: nid,
                requested_at: pending[0].2.clone(),
                added_at: repositories[0].1.clone(),
            }
        );
        assert_eq!(
            status.seeding,
            Some(SeedingStatus {
                policy: NativePolicy::Allow,
                scope: NativeScope::All,
            })
        );
        assert_eq!(
            status.delegates,
            [DelegateStatus {
                nid,
                branches: BTreeMap::from([(
                    BranchName::try_from("refs/heads/main").unwrap(),
                    Oid::from_str(&graph.branch_tip).unwrap(),
                )]),
            }]
        );
        assert_eq!(status.target, None);
        assert_eq!(
            status.url.unwrap(),
            format!(
                "https://seed.example.com/nodes/seed.example.com/{}",
                graph.rid
            )
        );
        let after = (
            fs::read(&ledger).unwrap(),
            fs::read(graph.home.join("node/policies.db")).unwrap(),
            graph.storage_git(&["show-ref"]),
        );
        assert!(before == after, "status changed ledger, policy or refs");
    }

    #[test]
    fn status_links_the_repository_page_on_the_configured_explorer() {
        let graph = Graph::new("status-explorer");
        let registry = Registry::open(graph.root.join("ledger.sqlite3")).unwrap();
        let public_url = PublicUrl::new(
            Host::from_str("seed.example.com").unwrap(),
            Some(ExplorerUrl::from_str("https://explorer.example.com").unwrap()),
        );

        let status = registry
            .status(
                &graph.rid,
                &graph.profile(),
                None,
                Some(&public_url),
                &CancellationToken::new(),
            )
            .unwrap();

        assert_eq!(
            status.url.unwrap(),
            format!(
                "https://explorer.example.com/nodes/seed.example.com/{}",
                graph.rid
            )
        );
    }

    #[test]
    fn status_reports_no_delegates_when_repository_or_identity_is_unavailable() {
        let graph = Graph::with_document("status-unloadable", "{}");
        graph.seed_policy();
        let registry = Registry::open(graph.root.join("ledger.sqlite3")).unwrap();

        let unloadable = status_of(&registry, &graph, None).unwrap();
        assert!(unloadable.delegates.is_empty());
        assert_eq!(unloadable.registration, Registration::Unregistered);

        fs::remove_dir_all(&graph.storage).unwrap();
        let missing = status_of(&registry, &graph, None).unwrap();
        assert!(missing.delegates.is_empty());
        assert!(missing.seeding.is_some());
    }

    #[test]
    fn status_reports_the_predicate_verdict_and_refuses_another_rid() {
        let graph = Graph::new("status-target");
        graph.seed_policy();
        let registry = Registry::open(graph.root.join("ledger.sqlite3")).unwrap();

        let verified = status_of(&registry, &graph, Some(&graph.target(&graph.initial))).unwrap();
        assert_eq!(
            verified.target,
            Some(TargetStatus {
                verification: Verification::Verified,
                error_code: None,
            })
        );

        let missing = status_of(&registry, &graph, Some(&graph.target(&"f".repeat(40)))).unwrap();
        assert_eq!(
            missing.target,
            Some(TargetStatus {
                verification: Verification::Failed,
                error_code: Some(ErrorCode::ContentUnavailable),
            })
        );

        let mut other = graph.target(&graph.initial);
        other.rid = Rid::from_str(RID).unwrap();
        assert_eq!(
            status_of(&registry, &graph, Some(&other))
                .unwrap_err()
                .code(),
            ErrorCode::InvalidTarget
        );
    }

    #[test]
    fn status_without_a_node_policy_database_reports_no_seeding() {
        let graph = Graph::new("status-no-policies");
        assert!(!graph.home.join("node/policies.db").exists());
        let registry = Registry::open(graph.root.join("ledger.sqlite3")).unwrap();

        let status = registry
            .status(
                &graph.rid,
                &Profile::open(&graph.home, "rad").unwrap(),
                None,
                None,
                &CancellationToken::new(),
            )
            .unwrap();

        assert_eq!(status.seeding, None);
        assert_eq!(status.delegates.len(), 1);
        assert!(!graph.home.join("node/policies.db").exists());
    }

    #[test]
    fn import_lists_allow_policies_and_marks_only_non_all_scopes_for_restore() {
        let directory = temp_dir("import");
        let home = directory.join("profile");
        fs::create_dir_all(home.join("node")).unwrap();
        let ledger = directory.join("ledger.sqlite3");
        let [registered, all, followed, blocked] = [
            "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c",
            "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5",
            "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9",
            "rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb",
        ]
        .map(|rid| Rid::from_str(rid).unwrap());
        let registry = settled(&directory, &registered);
        ledger_sql(
            &ledger,
            "UPDATE repositories SET added_at = '2020-01-02T03:04:05Z'",
        );
        let mut policies =
            radicle::node::policy::store::Store::open(home.join("node/policies.db")).unwrap();
        policies.seed(&registered, Scope::Followed).unwrap();
        policies.seed(&all, Scope::All).unwrap();
        policies.seed(&followed, Scope::Followed).unwrap();
        policies
            .set_seed_policy(&blocked, radicle::node::policy::Policy::Block)
            .unwrap();
        let profile = Profile::open(&home, "rad").unwrap();
        let cancel = CancellationToken::new();

        let lock = fs::File::create(super::lock_path(&ledger)).unwrap();
        lock.try_lock().unwrap();
        let before = ledger_rows(&ledger);
        let contended = registry.import(&profile, &cancel).unwrap_err();
        assert_eq!(contended.code(), ErrorCode::LockFailed);
        assert!(contended.retryable());
        assert_eq!(ledger_rows(&ledger), before);
        lock.unlock().unwrap();
        drop(lock);

        let imported = registry.import(&profile, &cancel).unwrap();

        assert_eq!(imported.imported, [all, followed]);
        assert_eq!(imported.skipped, [registered]);
        assert_eq!(imported.pending, [followed, registered]);
        let (repositories, pending) = ledger_rows(&ledger);
        assert_eq!(
            repositories
                .iter()
                .map(|(rid, _)| rid.as_str())
                .collect::<Vec<_>>(),
            [
                all.to_string(),
                followed.to_string(),
                registered.to_string()
            ]
        );
        assert_eq!(repositories[2].1, "2020-01-02T03:04:05Z");
        assert_eq!(repositories[0].1, repositories[1].1);
        assert_eq!(
            pending
                .iter()
                .map(|(rid, requester, _)| (rid.as_str(), requester.as_deref()))
                .collect::<Vec<_>>(),
            [
                (followed.to_string().as_str(), None),
                (registered.to_string().as_str(), None)
            ]
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_released_lock_is_free_while_a_copy_of_its_descriptor_is_still_open() {
        let directory = temp_dir("lock-release");
        let ledger = directory.join("ledger.sqlite3");
        let lock = super::acquire_lock(&ledger, false).unwrap().unwrap();
        // A child that another thread forks holds a copy of every descriptor,
        // close-on-exec or not, until it runs `exec`.
        let inherited = lock.0.try_clone().unwrap();

        drop(lock);

        assert!(super::acquire_lock(&ledger, true).unwrap().is_some());
        drop(inherited);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn target_interruption_stops_status_instead_of_becoming_predicate_data() {
        let error = Error::Interrupted("operation interrupted".to_owned());
        assert_eq!(target_status(Err(error.clone())).unwrap_err(), error);
    }
}
