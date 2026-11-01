use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Instant;

use seed_radicle::{
    BranchName, CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Oid, Profile, Rid,
    Scope, SeedPolicy, SeedingPolicy,
};
use serde::Serialize;

use crate::ledger::{Ledger, removable};
use crate::{Error, NodeDid, Registration, Service, Timeout, Timestamp};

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

/// What an entitlement request found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entitled {
    /// This call recorded the entitlement.
    Granted,
    /// The entitlement already existed; its grant time is unchanged.
    AlreadyEntitled,
}

/// What a revocation found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revoked {
    /// This call removed the entitlement.
    Revoked,
    /// No entitlement existed; nothing changed.
    NotEntitled,
}

/// A service's node and entitled repositories whose registration is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    pub node: Option<NodeDid>,
    /// Repositories in RID order, as returned by [`Registry::registered`].
    pub repositories: Vec<Rid>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub registration: Registration,
    pub seeding: Option<SeedingStatus>,
    pub delegates: Vec<DelegateStatus>,
    pub url: Option<String>,
}

/// What remove needs of the node: a repository's identity, to check that the
/// signer is a delegate. Nothing here can change the node.
#[allow(clippy::missing_errors_doc)]
pub trait Identities {
    fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError>;
}

/// What reconcile, restore and work need of the node: its identities, and
/// the policy, fetch and storage actions that carry out the registry's
/// decisions.
#[allow(clippy::missing_errors_doc)]
pub trait Node: Identities {
    fn seed(
        &self,
        rid: &Rid,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError>;
    fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError>;
    /// Fetch the repository, preferring `requester` when verifying its add.
    fn fetch(
        &self,
        rid: &Rid,
        requester: Option<&Nid>,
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

impl Identities for Profile {
    fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
        Profile::identity(self, rid)
    }
}

impl Node for Profile {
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
        requester: Option<&Nid>,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<(), NodeError> {
        Profile::fetch(self, rid, requester, deadline, cancellation)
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

impl Registry {
    /// Open or initialize a version-two registry ledger.
    ///
    /// # Errors
    ///
    /// Returns `migration-pending` for a version-one ledger, or a precise
    /// schema, corruption, contention, or durability error.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ledger::open(path).map(|ledger| Self {
            ledger,
            held_lock: None,
        })
    }

    /// Open an existing version-two ledger through a read-only connection,
    /// never creating or initializing it. Status uses this, as
    /// does `registry serve` for every add, remove and status call and
    /// `registry work` to refuse a missing ledger; add and remove still
    /// write through their own transactions.
    ///
    /// # Errors
    ///
    /// Returns `ledger-failed` when the file does not exist,
    /// `migration-pending` for a version-one ledger, and otherwise a precise
    /// schema, corruption, contention, or ledger error.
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

    /// Open an existing ledger for `migrate`, never creating it or its lock
    /// file. A version-1 ledger is opened under the reconcile lock, so no
    /// settlement interleaves with the migration. A version-2 ledger needs
    /// no lock, since `migrate` changes nothing on it, and so `migrate`
    /// succeeds on it while `registry work` holds the lock for as long as it
    /// runs.
    ///
    /// # Errors
    ///
    /// Returns `ledger-failed` for a missing ledger, the open error for a
    /// ledger that is neither version 1 nor version 2, `lock-failed` when a
    /// version-1 ledger's lock is held, and otherwise preserves precise lock
    /// and ledger errors.
    pub fn open_for_migrate(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let ledger = Ledger::open_for_migrate(path)?;
        if ledger.is_current()? {
            return Ok(Self {
                ledger,
                held_lock: None,
            });
        }
        let Some(lock) = acquire_lock(path, false)? else {
            return Err(Error::LockFailed(
                "registry reconciliation is in progress".to_owned(),
            ));
        };
        Ok(Self {
            ledger,
            held_lock: Some(lock),
        })
    }

    /// Move a version-one ledger to version two in one transaction;
    /// `Ok(false)` on a ledger already at version two.
    ///
    /// # Errors
    ///
    /// Returns `interrupted` when cancellation preceded the transaction,
    /// or a precise schema, corruption, contention, or ledger error.
    pub fn migrate(&self, cancellation: &CancellationToken) -> Result<bool, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.migrate()
    }

    /// Entitle a repository the registry holds, including a pending add.
    ///
    /// # Errors
    ///
    /// Returns `interrupted` when cancellation preceded the transaction,
    /// `unregistered` when the registry holds no repository row, or a ledger error.
    pub fn entitle(
        &self,
        rid: &Rid,
        service: Service,
        cancellation: &CancellationToken,
    ) -> Result<Entitled, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.entitle(rid, service, Timestamp::now())
    }

    /// Revoke an entitlement, reporting whether one existed.
    ///
    /// # Errors
    ///
    /// Returns `interrupted` when cancellation preceded the transaction,
    /// or a ledger error when the durable write cannot complete.
    pub fn revoke(
        &self,
        rid: &Rid,
        service: Service,
        cancellation: &CancellationToken,
    ) -> Result<Revoked, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.revoke(rid, service)
    }

    /// Set a service's node, reporting whether the stored node changed.
    ///
    /// # Errors
    ///
    /// Returns `interrupted` when cancellation preceded the transaction,
    /// or a corruption or ledger error.
    pub fn set_service_node(
        &self,
        service: Service,
        node: &NodeDid,
        cancellation: &CancellationToken,
    ) -> Result<bool, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.set_service_node(service, node)
    }

    /// Read a service's node and entitled complete registrations in RID order.
    ///
    /// # Errors
    ///
    /// Returns a schema, corruption, or ledger read error.
    pub fn service(&self, service: Service) -> Result<ServiceStatus, Error> {
        self.ledger.service(service)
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
        self.ledger.add(rid, signer, Timestamp::now())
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
    pub fn remove<I: Identities>(
        &self,
        rid: &Rid,
        signer: &Nid,
        node: &I,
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
        self.ledger.mark_remove(rid, Timestamp::now())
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
            self.ledger.import(&policies, Timestamp::now())?;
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
        timeout: Timeout,
        cancellation: &CancellationToken,
    ) -> Result<crate::ReconcileReport, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        self.ledger.mark_restore(Timestamp::now())?;
        self.reconcile(node, timeout, cancellation)
    }

    /// Read one repository's ledger and native status without mutation.
    ///
    /// # Errors
    ///
    /// Returns ledger, policy-read, or interruption errors.
    pub fn status(
        &self,
        rid: &Rid,
        profile: &Profile,
        public_url: Option<&crate::PublicUrl>,
        cancellation: &CancellationToken,
    ) -> Result<Status, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        let registration = self.ledger.registration(rid)?;
        profile
            .require_home()
            .map_err(|error| Error::RadicleCommandFailed(error.to_string()))?;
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
        Ok(Status {
            registration,
            seeding,
            delegates,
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

    use seed_radicle::{
        BranchName, CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Oid, Profile,
        Rid, Scope, Visibility,
    };

    use crate::fixture::{CREATOR, Graph, OTHER, ledger_rows, ledger_sql, temp_dir};
    use crate::{
        DeregistrationCause, Error, ErrorCode, ExplorerUrl, Host, PublicUrl, Registration,
        Timestamp,
    };

    use super::{
        Added, DelegateStatus, Identities, NativePolicy, NativeScope, Registry, Removed,
        SeedingStatus,
    };

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

    /// Answers identity reads from a fixed delegate list or with a read
    /// failure, and counts them. It implements only [`Identities`], so
    /// remove cannot ask the node for anything else.
    struct IdentityReader {
        delegates: Option<Vec<Nid>>,
        reads: Mutex<usize>,
    }

    impl IdentityReader {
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

    impl Identities for IdentityReader {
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
    }

    /// A ledger in which `rid`'s registration is complete.
    fn settled(directory: &Path, rid: &Rid) -> Registry {
        let registry = Registry::open(directory.join("ledger.sqlite3")).unwrap();
        let nid = Nid::from_str(CREATOR).unwrap();
        registry.add(rid, &nid, &CancellationToken::new()).unwrap();
        let request = registry.ledger.pending().unwrap().remove(0).request;
        assert!(registry.ledger.settle(&request).unwrap());
        registry
    }

    #[test]
    fn entitle_revoke_and_service_set_observe_cancellation() {
        let directory = temp_dir("entitlement-cancel");
        let path = directory.join("ledger.sqlite3");
        let registry = Registry::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let node = format!("did:key:{OTHER}").parse().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        for error in [
            registry
                .entitle(&rid, crate::Service::Ci, &cancel)
                .unwrap_err(),
            registry
                .revoke(&rid, crate::Service::Ci, &cancel)
                .unwrap_err(),
            registry
                .set_service_node(crate::Service::Ci, &node, &cancel)
                .unwrap_err(),
        ] {
            assert_eq!(error.code(), ErrorCode::Interrupted);
        }
        assert!(crate::fixture::entitlement_rows(&path).is_empty());
        assert!(crate::fixture::service_rows(&path).is_empty());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn registry_entitlements_and_service_node_round_trip() {
        let directory = temp_dir("entitlement-operations");
        let path = directory.join("ledger.sqlite3");
        let registry = Registry::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let service = crate::Service::Ci;
        let node: crate::NodeDid = format!("did:key:{OTHER}").parse().unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(
            registry.service(service).unwrap(),
            crate::ServiceStatus {
                node: None,
                repositories: vec![]
            }
        );
        registry
            .add(&rid, &OTHER.parse().unwrap(), &cancel)
            .unwrap();
        assert_eq!(
            registry.entitle(&rid, service, &cancel).unwrap(),
            crate::Entitled::Granted
        );
        assert_eq!(
            registry.entitle(&rid, service, &cancel).unwrap(),
            crate::Entitled::AlreadyEntitled
        );
        assert!(registry.service(service).unwrap().repositories.is_empty());
        let request = registry.ledger.pending().unwrap().remove(0).request;
        registry.ledger.settle(&request).unwrap();
        assert!(registry.set_service_node(service, &node, &cancel).unwrap());
        assert!(!registry.set_service_node(service, &node, &cancel).unwrap());
        assert_eq!(
            registry.service(service).unwrap(),
            crate::ServiceStatus {
                node: Some(node),
                repositories: vec![rid]
            }
        );
        assert_eq!(
            registry.revoke(&rid, service, &cancel).unwrap(),
            crate::Revoked::Revoked
        );
        assert_eq!(
            registry.revoke(&rid, service, &cancel).unwrap(),
            crate::Revoked::NotEntitled
        );
        assert!(registry.service(service).unwrap().repositories.is_empty());
        fs::remove_dir_all(directory).unwrap();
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

        let request = registry.ledger.pending().unwrap().remove(0).request;
        assert!(registry.ledger.settle(&request).unwrap());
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

        let pending = status_of(&registry, &graph).unwrap();
        assert!(matches!(
            pending.registration,
            Registration::Pending { requested_by, .. } if requested_by == nid
        ));

        let request = registry.ledger.pending().unwrap().remove(0).request;
        assert!(registry.ledger.settle(&request).unwrap());
        let complete = status_of(&registry, &graph).unwrap();
        assert!(matches!(
            complete.registration,
            Registration::Registered {
                restore_requested_at: None,
                ..
            }
        ));

        registry.ledger.mark_restore(Timestamp::now()).unwrap();
        let restoring = status_of(&registry, &graph).unwrap();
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
        let requested_at: Timestamp = "2026-09-24T12:00:00Z".parse().unwrap();
        let rid = graph.rid;

        ledger_sql(
            &ledger,
            &format!("INSERT INTO pending VALUES ('{rid}', NULL, '{requested_at}')"),
        );
        assert_eq!(
            status_of(&registry, &graph).unwrap().registration,
            Registration::Deregistering {
                requested_at,
                cause: DeregistrationCause::Removed,
            }
        );

        ledger_sql(
            &ledger,
            &format!("UPDATE pending SET requested_by = '{CREATOR}'"),
        );
        assert_eq!(
            status_of(&registry, &graph).unwrap().registration,
            Registration::Deregistering {
                requested_at,
                cause: DeregistrationCause::Rejected,
            }
        );
    }

    #[test]
    fn remove_of_an_unregistered_rid_succeeds_without_native_work() {
        let directory = temp_dir("remove-unregistered");
        let ledger = directory.join("ledger.sqlite3");
        let registry = Registry::open(&ledger).unwrap();
        let node = IdentityReader::new(None);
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
            let node = IdentityReader::new(None);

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
        let node = IdentityReader::new(Some(vec![nid]));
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
        let node = IdentityReader::new(Some(vec![Nid::from_str(OTHER).unwrap(), nid]));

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

        let outsider = IdentityReader::new(Some(vec![Nid::from_str(OTHER).unwrap()]));
        let refused = registry
            .remove(&rid, &nid, &outsider, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::NotDelegate);
        assert!(!refused.retryable());
        assert_eq!(ledger_rows(&ledger), before);

        let unavailable = IdentityReader::new(None);
        let refused = registry
            .remove(&rid, &nid, &unavailable, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InspectionUnavailable);
        assert!(refused.retryable());
        assert_eq!(ledger_rows(&ledger), before);
        fs::remove_dir_all(directory).unwrap();
    }

    fn status_of(registry: &Registry, graph: &Graph) -> Result<super::Status, Error> {
        registry.status(
            &graph.rid,
            &graph.profile(),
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

        let status = status_of(&registry, &graph).unwrap();

        assert_eq!(
            status.registration,
            Registration::Pending {
                requested_by: nid,
                requested_at: pending[0].2.parse().unwrap(),
                added_at: repositories[0].1.parse().unwrap(),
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

        let unloadable = status_of(&registry, &graph).unwrap();
        assert!(unloadable.delegates.is_empty());
        assert_eq!(unloadable.registration, Registration::Unregistered);

        fs::remove_dir_all(&graph.storage).unwrap();
        let missing = status_of(&registry, &graph).unwrap();
        assert!(missing.delegates.is_empty());
        assert!(missing.seeding.is_some());
    }

    #[test]
    fn status_reports_no_delegates_when_storage_is_refused() {
        let graph = Graph::new("status-refused");
        graph.seed_policy();
        fs::create_dir_all(graph.storage.join("info")).unwrap();
        fs::write(graph.storage.join("info/grafts"), "").unwrap();
        let registry = Registry::open(graph.root.join("ledger.sqlite3")).unwrap();

        let status = status_of(&registry, &graph).unwrap();

        assert!(status.delegates.is_empty());
        assert!(status.seeding.is_some());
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
}
