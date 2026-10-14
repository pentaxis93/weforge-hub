use std::time::{Duration, Instant};

use seed_radicle::{CancellationToken, Error as NodeError, Rid, Scope, SeedingPolicy, Visibility};

use crate::ledger::PendingWork;
use crate::operations::acquire_lock;
use crate::{Error, Node, Registry, Request, Step, Timeout, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Add,
    Restore,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultKind {
    Verified,
    PolicySet,
    Removed,
    Rejected,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub rid: Rid,
    pub action: Action,
    pub result: ResultKind,
    pub error: Option<Error>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub selected: usize,
    pub completed: usize,
    pub pending: usize,
    pub rejected: usize,
}

impl Totals {
    /// Count `selected` requests, of which those without a finished outcome,
    /// including any the run did not reach, are pending.
    fn over(selected: usize, outcomes: &[Outcome]) -> Self {
        let completed = outcomes
            .iter()
            .filter(|outcome| outcome.result != ResultKind::Pending)
            .count();
        Self {
            selected,
            completed,
            pending: selected - completed,
            rejected: outcomes
                .iter()
                .filter(|outcome| outcome.result == ResultKind::Rejected)
                .count(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcileReport {
    pub busy: bool,
    pub outcomes: Vec<Outcome>,
    pub totals: Totals,
}

fn pending(request: &Request, action: Action, error: Error) -> Outcome {
    Outcome {
        rid: request.rid,
        action,
        result: ResultKind::Pending,
        error: Some(error),
    }
}

fn complete(request: &Request, action: Action, result: ResultKind) -> Outcome {
    Outcome {
        rid: request.rid,
        action,
        result,
        error: None,
    }
}

fn interrupted() -> Error {
    Error::Interrupted("operation interrupted".to_owned())
}

/// Setting or removing a policy is local work that needs no network, so a
/// wedged node costs one request at most this long rather than its whole
/// budget.
const POLICY_ACTION_LIMIT: Duration = Duration::from_secs(10);

/// Stands in for a delay too large to represent as an `Instant`.
const UNBOUNDED: Duration = Duration::from_hours(100 * 365 * 24);

/// The instant `delay` from now, or a century from now when `delay` is too
/// large to represent: a request's budget, a retry delay or a wait.
pub(crate) fn deadline_after(delay: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(delay)
        .or_else(|| now.checked_add(UNBOUNDED))
        .unwrap_or(now)
}

fn policy_deadline(row_deadline: Instant) -> Instant {
    Instant::now()
        .checked_add(POLICY_ACTION_LIMIT)
        .map_or(row_deadline, |limit| limit.min(row_deadline))
}

/// Cancellation stops the run from any step. Storage safety stops it only
/// when deletion refuses a path (see [`delete_error`]); an unsafe repository
/// found while reading one repository's identity leaves only that request
/// pending.
fn stopping_node_error(error: &NodeError) -> Option<Error> {
    match error {
        NodeError::Cancelled => Some(interrupted()),
        _ => None,
    }
}

/// `rad` could not be started at all, for example a wrong `--rad` path or a
/// missing profile directory: `radicle-command-failed`, so the work stays
/// pending and is retried once the path or the profile is corrected.
fn spawn_error(error: &NodeError) -> Error {
    Error::RadicleCommandFailed(error.to_string())
}

fn policy_apply_error(error: NodeError) -> Error {
    stopping_node_error(&error).unwrap_or_else(|| match error {
        NodeError::TimedOut => Error::RadicleCommandTimeout("Radicle command timed out".to_owned()),
        NodeError::Spawn { .. } => spawn_error(&error),
        other => {
            Error::PolicyApplyFailed(format!("cannot establish allow/all native policy: {other}"))
        }
    })
}

fn policy_read_error(error: &NodeError) -> Error {
    stopping_node_error(error)
        .unwrap_or_else(|| Error::PolicyReadFailed(format!("cannot read native policy: {error}")))
}

fn fetch_error(error: NodeError) -> Error {
    stopping_node_error(&error).unwrap_or_else(|| match error {
        NodeError::TimedOut => Error::RadicleCommandTimeout("Radicle command timed out".to_owned()),
        NodeError::Spawn { .. } => spawn_error(&error),
        other => Error::FetchIncomplete(format!("native fetch did not complete: {other}")),
    })
}

fn identity_error(error: &NodeError) -> Error {
    stopping_node_error(error).unwrap_or_else(|| {
        Error::IdentityInspectionFailed(format!(
            "native identity inspection did not succeed: {error}"
        ))
    })
}

fn unseed_error(error: NodeError) -> Error {
    stopping_node_error(&error).unwrap_or_else(|| match error {
        NodeError::TimedOut => Error::RadicleCommandTimeout("Radicle command timed out".to_owned()),
        NodeError::Spawn { .. } => spawn_error(&error),
        other => Error::PolicyApplyFailed(format!("cannot remove native seed policy: {other}")),
    })
}

fn delete_error(error: &NodeError) -> Error {
    match error {
        NodeError::UnsafeStorage(message) => Error::UnsafeStorage(message.clone()),
        other => stopping_node_error(other).unwrap_or_else(|| {
            Error::StorageFailed(format!("cannot delete repository storage: {other}"))
        }),
    }
}

fn is_stopping(error: &Error) -> bool {
    matches!(
        error,
        Error::UnsafeStorage(_)
            | Error::StorageFailed(_)
            | Error::LedgerContention(_)
            | Error::LedgerFailed(_)
            | Error::Interrupted(_)
    )
}

impl Registry {
    /// Reconcile all pending work in RID order.
    ///
    /// # Errors
    ///
    /// Returns only lock, ledger, storage-safety, durability, or interruption
    /// failures. A native failure on one request is retained in the report. A
    /// storage or ledger failure that stops the run after its pending work
    /// was selected is [`Error::Stopped`], carrying the outcomes already
    /// produced; a failure before selection, and interruption, carry none.
    pub fn reconcile<N: Node>(
        &self,
        node: &N,
        timeout: Timeout,
        cancellation: &CancellationToken,
    ) -> Result<ReconcileReport, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        let _operation_lock = if self.held_lock.is_some() {
            None
        } else {
            let Some(lock) = acquire_lock(self.ledger.path(), true)? else {
                return Ok(ReconcileReport {
                    busy: true,
                    outcomes: Vec::new(),
                    totals: Totals::default(),
                });
            };
            Some(lock)
        };
        let pending = self.ledger.pending()?;
        let selected = pending.len();
        let mut outcomes = Vec::with_capacity(selected);
        let stopped = |error: Error, outcomes: Vec<Outcome>| match error {
            Error::Interrupted(_) => error,
            error => Error::Stopped {
                error: Box::new(error),
                report: ReconcileReport {
                    busy: false,
                    totals: Totals::over(selected, &outcomes),
                    outcomes,
                },
            },
        };
        for work in pending {
            if cancellation.is_cancelled() {
                return Err(interrupted());
            }
            match self.reconcile_one(node, &work, timeout, cancellation) {
                Ok(outcome) => outcomes.push(outcome),
                Err(error) => return Err(stopped(error, outcomes)),
            }
        }
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        Ok(ReconcileReport {
            busy: false,
            totals: Totals::over(selected, &outcomes),
            outcomes,
        })
    }

    /// Plan and execute one piece of pending work. Non-stopping failures
    /// become a pending outcome; only stopping failures (see [`is_stopping`])
    /// are `Err`, as is `corrupt-state` for work whose registration has
    /// nothing due, which no pending work the ledger reads can be.
    pub(crate) fn reconcile_one<N: Node>(
        &self,
        node: &N,
        work: &PendingWork,
        timeout: Timeout,
        cancellation: &CancellationToken,
    ) -> Result<Outcome, Error> {
        let request = &work.request;
        let step = work
            .registration
            .step(Timestamp::now())
            .ok_or_else(|| Error::CorruptState("pending row has no work due".to_owned()))?;
        let action = match step {
            Step::VerifyAdd | Step::Expire => Action::Add,
            Step::Restore => Action::Restore,
            Step::Remove => Action::Remove,
        };
        match self.execute_step(
            node,
            step,
            request,
            action,
            deadline_after(timeout.duration()),
            cancellation,
        ) {
            Ok(outcome) => Ok(outcome),
            Err(error) if is_stopping(&error) => Err(error),
            Err(error) => Ok(pending(request, action, error)),
        }
    }

    fn execute_step<N: Node>(
        &self,
        node: &N,
        step: Step,
        request: &Request,
        action: Action,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<Outcome, Error> {
        if cancellation.is_cancelled() {
            return Err(interrupted());
        }
        match step {
            Step::Remove => self.cleanup(node, request, action, deadline, cancellation),
            Step::Expire => self.reject(node, request, deadline, cancellation),
            Step::Restore | Step::VerifyAdd => {
                node.seed(&request.rid, policy_deadline(deadline), cancellation)
                    .map_err(policy_apply_error)?;
                let policy = node
                    .policy(&request.rid)
                    .map_err(|error| policy_read_error(&error))?;
                if !policy.is_some_and(|policy| {
                    matches!(policy.policy, SeedingPolicy::Allow { scope: Scope::All })
                }) {
                    return Err(Error::PolicyApplyFailed(
                        "native policy readback is not allow/all".to_owned(),
                    ));
                }
                // Verification needs the requester's copy, so that one fetch
                // is enough; a restore takes whatever peers Radicle chooses.
                let fetched = node
                    .fetch(
                        &request.rid,
                        request.requested_by.as_ref(),
                        deadline,
                        cancellation,
                    )
                    .map_err(fetch_error);
                if step == Step::Restore {
                    if let Err(error) = fetched
                        && is_stopping(&error)
                    {
                        return Err(error);
                    }
                    return self.settled(request, action, ResultKind::PolicySet);
                }
                fetched?;
                let identity = node
                    .identity(&request.rid)
                    .map_err(|error| identity_error(&error))?;
                let requester = request.requested_by.as_ref().ok_or_else(|| {
                    Error::CorruptState("verified add has no requester".to_owned())
                })?;
                if !identity.delegates.contains(requester)
                    || identity.visibility != Visibility::Public
                {
                    return self.reject(node, request, deadline, cancellation);
                }
                self.settled(request, action, ResultKind::Verified)
            }
        }
    }

    fn settled(
        &self,
        request: &Request,
        action: Action,
        result: ResultKind,
    ) -> Result<Outcome, Error> {
        if self.ledger.settle(request)? {
            Ok(complete(request, action, result))
        } else {
            Ok(pending(
                request,
                action,
                Error::Superseded("pending work changed during reconciliation".to_owned()),
            ))
        }
    }

    fn reject<N: Node>(
        &self,
        node: &N,
        request: &Request,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<Outcome, Error> {
        if !self.ledger.begin_rejection(request)? {
            return Ok(pending(
                request,
                Action::Add,
                Error::Superseded("pending work changed during reconciliation".to_owned()),
            ));
        }
        let cleaned = self.cleanup(node, request, Action::Add, deadline, cancellation)?;
        if cleaned.result == ResultKind::Removed {
            Ok(complete(request, Action::Add, ResultKind::Rejected))
        } else {
            Ok(cleaned)
        }
    }

    fn cleanup<N: Node>(
        &self,
        node: &N,
        request: &Request,
        action: Action,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<Outcome, Error> {
        node.unseed(&request.rid, policy_deadline(deadline), cancellation)
            .map_err(unseed_error)?;
        let deleted = node
            .delete_storage(&request.rid)
            .map_err(|error| delete_error(&error))?;
        if !deleted {
            return Ok(pending(
                request,
                action,
                Error::StorageFailed("storage reappeared during deletion".to_owned()),
            ));
        }
        self.settled(request, action, ResultKind::Removed)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use seed_radicle::{
        CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Rid, Scope, SeedPolicy,
        SeedingPolicy, Visibility,
    };

    use crate::fixture::{ledger_rows, ledger_sql};
    use crate::{
        Action, Added, Error, ErrorCode, Identities, Node, Outcome, Registration, Registry,
        Removed, ResultKind, Timeout, Timestamp, Totals,
    };

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const RID1: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    const RID2: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
    const OTHER: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    struct ScriptedNode {
        fetch: Mutex<BTreeMap<Rid, Result<(), NodeError>>>,
        identity: Mutex<BTreeMap<Rid, Result<CanonicalIdentity, NodeError>>>,
    }

    struct RemovalNode {
        failures: Mutex<usize>,
    }

    /// A removal node whose storage deletion refuses only `unsafe_rid`.
    struct UnsafeRemovalNode {
        unseeded: Mutex<Vec<Rid>>,
        unsafe_rid: Rid,
    }

    struct SupersedingNode {
        ledger: PathBuf,
        delegate: Nid,
    }

    impl Identities for RemovalNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            panic!("removal must not inspect identity")
        }
    }

    impl Node for RemovalNode {
        fn seed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("removal must not seed")
        }

        fn policy(&self, _rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            panic!("removal must not read policy")
        }

        fn fetch(
            &self,
            _rid: &Rid,
            _requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("removal must not fetch")
        }

        fn unseed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            let mut failures = self.failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                Err(NodeError::Read {
                    context: "child status",
                    detail: "temporary failure".to_owned(),
                })
            } else {
                Ok(())
            }
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            Ok(true)
        }
    }

    impl Identities for ScriptedNode {
        fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            self.identity.lock().unwrap().remove(rid).unwrap()
        }
    }

    impl Node for ScriptedNode {
        fn seed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            Ok(Some(SeedPolicy {
                rid: *rid,
                policy: SeedingPolicy::Allow { scope: Scope::All },
            }))
        }

        fn fetch(
            &self,
            rid: &Rid,
            _requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.fetch.lock().unwrap().remove(rid).unwrap()
        }

        fn unseed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            Ok(true)
        }
    }

    impl Identities for UnsafeRemovalNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            panic!("removal must not inspect identity")
        }
    }

    impl Node for UnsafeRemovalNode {
        fn seed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("removal must not seed")
        }

        fn policy(&self, _rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            panic!("removal must not read policy")
        }

        fn fetch(
            &self,
            _rid: &Rid,
            _requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("removal must not fetch")
        }

        fn unseed(
            &self,
            rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.unseeded.lock().unwrap().push(*rid);
            Ok(())
        }

        fn delete_storage(&self, rid: &Rid) -> Result<bool, NodeError> {
            if *rid == self.unsafe_rid {
                return Err(NodeError::UnsafeStorage(
                    "repository storage is a symlink".to_owned(),
                ));
            }
            Ok(true)
        }
    }

    impl Identities for SupersedingNode {
        fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            let connection = sqlite::open(&self.ledger).unwrap();
            let mut update = connection
                .prepare("UPDATE pending SET requested_at = ? WHERE rid = ?")
                .unwrap();
            update.bind((1, "2099-01-02T03:04:05Z")).unwrap();
            update.bind((2, rid.to_string().as_str())).unwrap();
            update.next().unwrap();
            Ok(CanonicalIdentity {
                delegates: vec![self.delegate],
                visibility: Visibility::Public,
            })
        }
    }

    impl Node for SupersedingNode {
        fn seed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            Ok(Some(SeedPolicy {
                rid: *rid,
                policy: SeedingPolicy::Allow { scope: Scope::All },
            }))
        }

        fn fetch(
            &self,
            _rid: &Rid,
            _requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn unseed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            Ok(true)
        }
    }

    fn path(name: &str) -> PathBuf {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "registry-reconcile-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        directory.join("ledger.sqlite3")
    }

    /// A node that records which requester each fetch was asked to prefer
    /// and holds a public identity whose delegate is `delegate`.
    struct RequesterNode {
        requesters: Mutex<Vec<Option<Nid>>>,
        delegate: Nid,
    }

    impl Identities for RequesterNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            Ok(CanonicalIdentity {
                delegates: vec![self.delegate],
                visibility: Visibility::Public,
            })
        }
    }

    impl Node for RequesterNode {
        fn seed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            Ok(Some(SeedPolicy {
                rid: *rid,
                policy: SeedingPolicy::Allow { scope: Scope::All },
            }))
        }

        fn fetch(
            &self,
            _rid: &Rid,
            requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.requesters.lock().unwrap().push(requester.copied());
            Ok(())
        }

        fn unseed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            Ok(())
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            Ok(true)
        }
    }

    #[test]
    fn a_verifying_fetch_prefers_the_requester() {
        let path = path("requester");
        let registry = Registry::open(&path).unwrap();
        let rid = Rid::from_str(RID2).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid, &nid, &cancel).unwrap();
        let node = RequesterNode {
            requesters: Mutex::new(Vec::new()),
            delegate: nid,
        };

        let report = registry.reconcile(&node, seconds(2), &cancel).unwrap();

        assert_eq!(report.outcomes[0].result, ResultKind::Verified);
        assert_eq!(*node.requesters.lock().unwrap(), vec![Some(nid)]);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn per_row_fetch_failure_does_not_stop_a_later_verified_add() {
        let path = path("continue");
        let registry = Registry::open(&path).unwrap();
        let first = Rid::from_str(RID1).unwrap();
        let second = Rid::from_str(RID2).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&first, &nid, &cancel).unwrap();
        registry.add(&second, &nid, &cancel).unwrap();
        let identity = CanonicalIdentity {
            delegates: vec![nid],
            visibility: Visibility::Public,
        };
        let node = ScriptedNode {
            fetch: Mutex::new(BTreeMap::from([(first, Err(exit(22))), (second, Ok(()))])),
            identity: Mutex::new(BTreeMap::from([(second, Ok(identity))])),
        };

        let report = registry.reconcile(&node, seconds(2), &cancel).unwrap();

        assert_eq!(report.outcomes.len(), 2);
        assert_eq!(report.outcomes[0].rid, first);
        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        let error = report.outcomes[0].error.as_ref().unwrap();
        assert_eq!(error.code(), ErrorCode::FetchIncomplete);
        assert!(error.retryable());
        assert_eq!(report.outcomes[1].rid, second);
        assert_eq!(report.outcomes[1].result, ResultKind::Verified);
        assert_eq!(report.totals.pending, 1);
        assert_eq!(registry.ledger.pending().unwrap().len(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn successful_fetch_without_a_usable_identity_stays_pending() {
        let path = path("identity");
        let registry = Registry::open(&path).unwrap();
        let rid = Rid::from_str(RID2).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid, &nid, &cancel).unwrap();
        let node = ScriptedNode {
            fetch: Mutex::new(BTreeMap::from([(rid, Ok(()))])),
            identity: Mutex::new(BTreeMap::from([(
                rid,
                Err(NodeError::Read {
                    context: "identity",
                    detail: "missing".to_owned(),
                }),
            )])),
        };

        let report = registry.reconcile(&node, seconds(2), &cancel).unwrap();

        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        assert_eq!(
            report.outcomes[0].error.as_ref().unwrap().code().as_str(),
            "identity-inspection-failed"
        );
        assert_eq!(registry.ledger.pending().unwrap().len(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn unseed_read_failure_is_per_row_and_later_removal_still_runs() {
        let path = path("unseed-read");
        let registry = Registry::open(&path).unwrap();
        let first = Rid::from_str(RID1).unwrap();
        let second = Rid::from_str(RID2).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&first, &nid, &cancel).unwrap();
        registry.add(&second, &nid, &cancel).unwrap();
        for request in registry
            .ledger
            .pending()
            .unwrap()
            .into_iter()
            .map(|row| row.request)
        {
            assert!(registry.ledger.begin_rejection(&request).unwrap());
        }
        let node = RemovalNode {
            failures: Mutex::new(1),
        };

        let report = registry.reconcile(&node, seconds(2), &cancel).unwrap();

        assert_eq!(report.outcomes.len(), 2);
        assert_eq!(report.outcomes[0].action, Action::Remove);
        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        assert_eq!(
            report.outcomes[0].error.as_ref().unwrap().code().as_str(),
            "policy-apply-failed"
        );
        assert_eq!(report.outcomes[1].result, ResultKind::Removed);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn superseded_request_remains_pending_for_the_next_run() {
        let path = path("superseded");
        let registry = Registry::open(&path).unwrap();
        let rid = Rid::from_str(RID2).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid, &nid, &cancel).unwrap();
        let node = SupersedingNode {
            ledger: path.clone(),
            delegate: nid,
        };

        let report = registry.reconcile(&node, seconds(2), &cancel).unwrap();

        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        assert_eq!(
            report.outcomes[0].error.as_ref().unwrap().code().as_str(),
            "superseded"
        );
        assert_eq!(registry.ledger.pending().unwrap().len(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn interruption_from_a_running_row_stops_the_run() {
        let path = path("interrupted");
        let registry = Registry::open(&path).unwrap();
        let rid = Rid::from_str(RID2).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid, &nid, &cancel).unwrap();
        let node = ScriptedNode {
            fetch: Mutex::new(BTreeMap::from([(rid, Err(NodeError::Cancelled))])),
            identity: Mutex::new(BTreeMap::new()),
        };

        let error = registry.reconcile(&node, seconds(2), &cancel).unwrap_err();

        assert!(matches!(error, Error::Interrupted(_)), "{error:?}");
        assert_eq!(registry.ledger.pending().unwrap().len(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn interruption_during_the_last_row_interrupts_the_run() {
        let path = path("interrupted-last");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        let mut node = RecordingNode::new(&[NID]);
        let trigger = cancel.clone();
        node.hook = Some(Box::new(move |step, _rid| {
            if step == "identity" {
                trigger.cancel();
            }
        }));

        let error = registry.reconcile(&node, seconds(2), &cancel).unwrap_err();

        assert!(matches!(error, Error::Interrupted(_)), "{error:?}");
        assert_eq!(node.steps(), ["seed", "policy", "fetch", "identity"]);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn refused_identity_read_is_per_row_but_unsafe_deletion_stops_the_run() {
        let path = path("unsafe");
        let registry = Registry::open(&path).unwrap();
        let first = rid(RID1);
        let second = rid(RID2);
        let cancel = CancellationToken::new();
        registry.add(&first, &nid(), &cancel).unwrap();
        registry.add(&second, &nid(), &cancel).unwrap();
        let node = RecordingNode::new(&[NID]).failing(
            "identity",
            &first,
            NodeError::ExternalObjects("repository is shallow".to_owned()),
        );

        let report = reconcile(&registry, &node);

        assert_eq!(report.outcomes.len(), 2);
        assert_eq!(report.outcomes[0].rid, first);
        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        let error = report.outcomes[0].error.as_ref().unwrap();
        assert_eq!(error.code(), ErrorCode::IdentityInspectionFailed);
        assert!(error.retryable());
        assert_eq!(report.outcomes[1].rid, second);
        assert_eq!(report.outcomes[1].result, ResultKind::Verified);
        let pending = registry.ledger.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].request.rid, first);
        assert!(matches!(
            pending[0].registration,
            Registration::Pending { .. }
        ));

        assert!(
            registry
                .ledger
                .begin_rejection(&pending[0].request)
                .unwrap()
        );
        assert_eq!(
            registry
                .ledger
                .mark_remove(&second, Timestamp::now())
                .unwrap(),
            Removed::Deregistering
        );
        let node = UnsafeRemovalNode {
            unseeded: Mutex::new(Vec::new()),
            unsafe_rid: second,
        };

        let error = registry.reconcile(&node, seconds(2), &cancel).unwrap_err();

        assert_eq!(error.code(), ErrorCode::UnsafeStorage);
        assert!(!error.retryable());
        let Error::Stopped { error, report } = error else {
            panic!("an in-loop stop must carry its report, got {error:?}");
        };
        assert_eq!(error.code(), ErrorCode::UnsafeStorage);
        assert_eq!(
            report.outcomes,
            [Outcome {
                rid: first,
                action: Action::Remove,
                result: ResultKind::Removed,
                error: None,
            }]
        );
        assert_eq!(
            report.totals,
            Totals {
                selected: 2,
                completed: 1,
                pending: 1,
                rejected: 0,
            }
        );
        assert!(!report.busy);
        assert_eq!(*node.unseeded.lock().unwrap(), [first, second]);
        let pending = registry.ledger.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].request.rid, second);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    type Hook = Box<dyn Fn(&'static str, &Rid) + Send + Sync>;

    /// A node that records each step in order, answers identity and policy
    /// reads from fixed values, and fails a step once when scripted to.
    struct RecordingNode {
        calls: Mutex<Vec<(&'static str, Rid)>>,
        delegates: Vec<Nid>,
        visibility: Visibility,
        scope: Scope,
        storage_gone: bool,
        failures: Mutex<BTreeMap<(&'static str, Rid), NodeError>>,
        hook: Option<Hook>,
    }

    impl RecordingNode {
        fn new(delegates: &[&str]) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                delegates: delegates
                    .iter()
                    .map(|nid| Nid::from_str(nid).unwrap())
                    .collect(),
                visibility: Visibility::Public,
                scope: Scope::All,
                storage_gone: true,
                failures: Mutex::new(BTreeMap::new()),
                hook: None,
            }
        }

        fn failing(self, step: &'static str, rid: &Rid, error: NodeError) -> Self {
            self.failures.lock().unwrap().insert((step, *rid), error);
            self
        }

        fn steps(&self) -> Vec<&'static str> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(step, _)| *step)
                .collect()
        }

        fn step(&self, name: &'static str, rid: &Rid) -> Result<(), NodeError> {
            self.calls.lock().unwrap().push((name, *rid));
            if let Some(hook) = &self.hook {
                hook(name, rid);
            }
            self.failures
                .lock()
                .unwrap()
                .remove(&(name, *rid))
                .map_or(Ok(()), Err)
        }
    }

    impl Identities for RecordingNode {
        fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            self.step("identity", rid)?;
            Ok(CanonicalIdentity {
                delegates: self.delegates.clone(),
                visibility: self.visibility.clone(),
            })
        }
    }

    impl Node for RecordingNode {
        fn seed(
            &self,
            rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.step("seed", rid)
        }

        fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            self.step("policy", rid)?;
            Ok(Some(SeedPolicy {
                rid: *rid,
                policy: SeedingPolicy::Allow { scope: self.scope },
            }))
        }

        fn fetch(
            &self,
            rid: &Rid,
            _requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.step("fetch", rid)
        }

        fn unseed(
            &self,
            rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.step("unseed", rid)
        }

        fn delete_storage(&self, rid: &Rid) -> Result<bool, NodeError> {
            self.step("delete_storage", rid)?;
            Ok(self.storage_gone)
        }
    }

    fn exit(code: i32) -> NodeError {
        NodeError::Exit {
            status: std::os::unix::process::ExitStatusExt::from_raw(code << 8),
            stderr: format!("exit {code}"),
            truncated: false,
        }
    }

    fn rid(value: &str) -> Rid {
        Rid::from_str(value).unwrap()
    }

    fn seconds(seconds: u64) -> Timeout {
        Timeout::from_secs(seconds).unwrap()
    }

    fn nid() -> Nid {
        Nid::from_str(NID).unwrap()
    }

    /// Reconcile, retrying while busy. Parallel tests spawn Git children, and
    /// a child forked before `exec` briefly shares this process's descriptor
    /// for a lock that an earlier run on the same ledger has just released.
    fn reconcile(registry: &Registry, node: &RecordingNode) -> super::ReconcileReport {
        for _ in 0..100 {
            let report = registry
                .reconcile(node, seconds(5), &CancellationToken::new())
                .unwrap();
            if !report.busy {
                return report;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("reconcile lock stayed busy")
    }

    fn settle_all(registry: &Registry) {
        for row in registry.ledger.pending().unwrap() {
            assert!(registry.ledger.settle(&row.request).unwrap());
        }
    }

    #[test]
    fn verified_add_runs_the_contract_steps_and_settles_its_request() {
        let path = path("verified");
        let registry = Registry::open(&path).unwrap();
        registry
            .add(&rid(RID2), &nid(), &CancellationToken::new())
            .unwrap();
        let node = RecordingNode::new(&[OTHER, NID]);

        let report = reconcile(&registry, &node);

        assert_eq!(
            report.outcomes,
            [Outcome {
                rid: rid(RID2),
                action: Action::Add,
                result: ResultKind::Verified,
                error: None,
            }]
        );
        assert_eq!(
            report.totals,
            Totals {
                selected: 1,
                completed: 1,
                pending: 0,
                rejected: 0,
            }
        );
        assert!(!report.busy);
        assert_eq!(node.steps(), ["seed", "policy", "fetch", "identity"]);
        let (repositories, pending) = ledger_rows(&path);
        assert_eq!(repositories.len(), 1);
        assert!(pending.is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn unauthorized_or_private_add_is_fetched_once_then_rejected() {
        for (delegates, visibility) in [
            (&[OTHER][..], Visibility::Public),
            (
                &[NID][..],
                Visibility::Private {
                    allow: std::collections::BTreeSet::new(),
                },
            ),
        ] {
            let path = path("rejected");
            let registry = Registry::open(&path).unwrap();
            registry
                .add(&rid(RID2), &nid(), &CancellationToken::new())
                .unwrap();
            let mut node = RecordingNode::new(delegates);
            node.visibility = visibility;

            let report = reconcile(&registry, &node);

            assert_eq!(report.outcomes[0].action, Action::Add);
            assert_eq!(report.outcomes[0].result, ResultKind::Rejected);
            assert_eq!(report.outcomes[0].error, None);
            assert_eq!(report.totals.rejected, 1);
            assert_eq!(report.totals.completed, 1);
            assert_eq!(
                node.steps(),
                [
                    "seed",
                    "policy",
                    "fetch",
                    "identity",
                    "unseed",
                    "delete_storage"
                ]
            );
            assert_eq!(ledger_rows(&path), (Vec::new(), Vec::new()));
            fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn expired_add_is_rejected_without_seeding_or_fetching() {
        let path = path("expired");
        let registry = Registry::open(&path).unwrap();
        registry
            .add(&rid(RID2), &nid(), &CancellationToken::new())
            .unwrap();
        ledger_sql(
            &path,
            "UPDATE pending SET requested_at = '2000-01-01T00:00:00Z'",
        );
        let node = RecordingNode::new(&[NID]);

        let report = reconcile(&registry, &node);

        assert_eq!(report.outcomes[0].action, Action::Add);
        assert_eq!(report.outcomes[0].result, ResultKind::Rejected);
        assert_eq!(node.steps(), ["unseed", "delete_storage"]);
        assert_eq!(ledger_rows(&path), (Vec::new(), Vec::new()));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn restore_marks_only_complete_registrations_and_settles_once_policy_is_set() {
        let path = path("restore");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID1), &nid(), &cancel).unwrap();
        settle_all(&registry);
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        let node = RecordingNode::new(&[NID]).failing("fetch", &rid(RID1), exit(22));

        let report = registry.restore(&node, seconds(5), &cancel).unwrap();

        assert_eq!(
            report.outcomes,
            [
                Outcome {
                    rid: rid(RID1),
                    action: Action::Restore,
                    result: ResultKind::PolicySet,
                    error: None,
                },
                Outcome {
                    rid: rid(RID2),
                    action: Action::Add,
                    result: ResultKind::Verified,
                    error: None,
                },
            ]
        );
        assert_eq!(report.totals.completed, 2);
        let (repositories, pending) = ledger_rows(&path);
        assert_eq!(repositories.len(), 2);
        assert!(pending.is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn policy_failures_leave_the_row_pending_and_retryable() {
        let path = path("policy");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID1), &nid(), &cancel).unwrap();
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        let node = RecordingNode::new(&[NID]).failing("seed", &rid(RID1), exit(21));
        let report = reconcile(&registry, &node);
        let error = report.outcomes[0].error.as_ref().unwrap();
        assert_eq!(error.code(), ErrorCode::PolicyApplyFailed);
        assert!(error.retryable());
        assert_eq!(report.outcomes[1].result, ResultKind::Verified);

        let mut node = RecordingNode::new(&[NID]);
        node.scope = Scope::Followed;
        let report = reconcile(&registry, &node);
        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        assert_eq!(
            report.outcomes[0].error.as_ref().unwrap().code(),
            ErrorCode::PolicyApplyFailed
        );
        assert_eq!(node.steps(), ["seed", "policy"]);
        assert_eq!(ledger_rows(&path).1.len(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn removal_superseded_by_a_readd_is_left_for_the_next_run() {
        let path = path("readd-removal");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        settle_all(&registry);
        assert_eq!(
            registry
                .ledger
                .mark_remove(&rid(RID2), Timestamp::now())
                .unwrap(),
            Removed::Deregistering
        );
        let ledger = path.clone();
        let mut node = RecordingNode::new(&[NID]);
        node.hook = Some(Box::new(move |step, rid| {
            if step == "unseed" {
                let readd = Registry::open(&ledger).unwrap();
                assert_eq!(
                    readd.add(rid, &nid(), &CancellationToken::new()).unwrap(),
                    Added::Requested
                );
            }
        }));

        let report = reconcile(&registry, &node);

        assert_eq!(report.outcomes[0].action, Action::Remove);
        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        assert_eq!(
            report.outcomes[0].error,
            Some(crate::Error::Superseded(
                "pending work changed during reconciliation".to_owned()
            ))
        );
        let (repositories, pending) = ledger_rows(&path);
        assert_eq!(repositories.len(), 1);
        assert_eq!(pending[0].1.as_deref(), Some(NID));

        let converged = reconcile(&registry, &RecordingNode::new(&[NID]));
        assert_eq!(converged.outcomes[0].result, ResultKind::Verified);
        let (repositories, pending) = ledger_rows(&path);
        assert_eq!(repositories.len(), 1);
        assert!(pending.is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn same_second_readd_during_rejection_is_a_distinct_request() {
        let path = path("readd-rejection");
        let registry = Registry::open(&path).unwrap();
        let now = Timestamp::now();
        assert_eq!(
            registry.ledger.add(&rid(RID2), &nid(), now).unwrap(),
            Added::Requested
        );
        let ledger = path.clone();
        let mut node = RecordingNode::new(&[OTHER]);
        node.hook = Some(Box::new(move |step, rid| {
            if step == "unseed" {
                let readd = Registry::open(&ledger).unwrap();
                assert_eq!(
                    readd.ledger.add(rid, &nid(), now).unwrap(),
                    Added::Requested
                );
            }
        }));

        let report = reconcile(&registry, &node);

        assert_eq!(report.outcomes[0].result, ResultKind::Pending);
        assert_eq!(
            report.outcomes[0].error.as_ref().unwrap().code(),
            ErrorCode::Superseded
        );
        let (repositories, pending) = ledger_rows(&path);
        assert_eq!(repositories.len(), 1);
        assert_eq!(pending[0].1.as_deref(), Some(NID));
        assert_eq!(pending[0].2, now.next_second().unwrap().to_string());

        let converged = reconcile(&registry, &RecordingNode::new(&[NID]));
        assert_eq!(converged.outcomes[0].result, ResultKind::Verified);
        assert!(ledger_rows(&path).1.is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Seeds slowly on the first call and records whether each later call
    /// still had budget left.
    struct SlowNode {
        budget_left: Mutex<Vec<bool>>,
    }

    impl Identities for SlowNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            panic!("failed seed must not inspect identity")
        }
    }

    impl Node for SlowNode {
        fn seed(
            &self,
            _rid: &Rid,
            deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            let mut budget_left = self.budget_left.lock().unwrap();
            budget_left.push(deadline > Instant::now());
            if budget_left.len() == 1 {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                return Err(NodeError::TimedOut);
            }
            Err(exit(21))
        }

        fn policy(&self, _rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            panic!("failed seed must not read policy")
        }

        fn fetch(
            &self,
            _rid: &Rid,
            _requester: Option<&Nid>,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("failed seed must not fetch")
        }

        fn unseed(
            &self,
            _rid: &Rid,
            _deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            panic!("add must not unseed")
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            panic!("add must not delete storage")
        }
    }

    #[test]
    fn each_row_receives_a_fresh_budget() {
        let path = path("budget");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID1), &nid(), &cancel).unwrap();
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        let node = SlowNode {
            budget_left: Mutex::new(Vec::new()),
        };

        let report = registry.reconcile(&node, seconds(1), &cancel).unwrap();

        assert_eq!(*node.budget_left.lock().unwrap(), [true, true]);
        assert_eq!(report.totals.pending, 2);
        assert_eq!(
            report.outcomes[0].error.as_ref().unwrap().code(),
            ErrorCode::RadicleCommandTimeout
        );
        assert_eq!(
            report.outcomes[1].error.as_ref().unwrap().code(),
            ErrorCode::PolicyApplyFailed
        );
        assert_eq!(ledger_rows(&path).1.len(), 2);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A node recording the budget each action receives. Policy reads
    /// answer allow/all, fetch fails, and removal succeeds.
    struct BudgetNode {
        budgets: Mutex<Vec<(&'static str, Duration)>>,
    }

    impl BudgetNode {
        fn record(&self, step: &'static str, deadline: Instant) {
            self.budgets
                .lock()
                .unwrap()
                .push((step, deadline.saturating_duration_since(Instant::now())));
        }
    }

    impl Identities for BudgetNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            panic!("a failed fetch must not inspect identity")
        }
    }

    impl Node for BudgetNode {
        fn seed(
            &self,
            _rid: &Rid,
            deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.record("seed", deadline);
            Ok(())
        }

        fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            Ok(Some(SeedPolicy {
                rid: *rid,
                policy: SeedingPolicy::Allow { scope: Scope::All },
            }))
        }

        fn fetch(
            &self,
            _rid: &Rid,
            _requester: Option<&Nid>,
            deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.record("fetch", deadline);
            Err(exit(1))
        }

        fn unseed(
            &self,
            _rid: &Rid,
            deadline: Instant,
            _cancel: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.record("unseed", deadline);
            Ok(())
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            Ok(true)
        }
    }

    #[test]
    fn seed_and_unseed_are_capped_at_ten_seconds_of_the_row_budget() {
        let path = path("policy-cap");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID1), &nid(), &cancel).unwrap();
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        let removal = registry.ledger.pending().unwrap()[1].request.clone();
        assert!(registry.ledger.begin_rejection(&removal).unwrap());
        let node = BudgetNode {
            budgets: Mutex::new(Vec::new()),
        };

        let report = registry.reconcile(&node, seconds(180), &cancel).unwrap();

        assert_eq!(report.outcomes[1].result, ResultKind::Removed);
        let budgets = node.budgets.lock().unwrap();
        let steps = budgets.iter().map(|(step, _)| *step).collect::<Vec<_>>();
        assert_eq!(steps, ["seed", "fetch", "unseed"]);
        for (step, budget) in budgets.iter() {
            if *step == "fetch" {
                assert!(*budget > Duration::from_secs(170), "{step}: {budget:?}");
            } else {
                assert!(*budget <= Duration::from_secs(10), "{step}: {budget:?}");
                assert!(*budget > Duration::from_secs(9), "{step}: {budget:?}");
            }
        }
        drop(budgets);

        let node = BudgetNode {
            budgets: Mutex::new(Vec::new()),
        };
        registry.reconcile(&node, seconds(2), &cancel).unwrap();
        let budgets = node.budgets.lock().unwrap();
        assert!(budgets[0].1 <= Duration::from_secs(2), "{budgets:?}");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn busy_reconciler_does_no_work_and_restore_only_marks() {
        let path = path("busy");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        registry.add(&rid(RID1), &nid(), &cancel).unwrap();
        settle_all(&registry);
        registry.add(&rid(RID2), &nid(), &cancel).unwrap();
        let before = ledger_rows(&path);
        let lock = fs::File::create(crate::operations::lock_path(&path)).unwrap();
        lock.try_lock().unwrap();
        let node = RecordingNode::new(&[NID]);

        let busy = registry.reconcile(&node, seconds(5), &cancel).unwrap();
        assert!(busy.busy);
        assert!(busy.outcomes.is_empty());
        assert_eq!(busy.totals, Totals::default());
        assert_eq!(ledger_rows(&path), before);

        let restore = registry.restore(&node, seconds(5), &cancel).unwrap();
        assert!(restore.busy);
        assert!(node.steps().is_empty());
        let pending = ledger_rows(&path).1;
        assert_eq!(pending.len(), 2);
        assert_eq!(
            (pending[0].0.as_str(), pending[0].1.as_deref()),
            (RID1, None)
        );
        assert_eq!(pending[1].1.as_deref(), Some(NID));
        drop(lock);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn empty_reconcile_does_not_audit_unselected_repository_rows() {
        let path = path("unselected");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        for value in [RID1, RID2] {
            registry.add(&rid(value), &nid(), &cancel).unwrap();
        }
        settle_all(&registry);
        ledger_sql(
            &path,
            &format!("UPDATE repositories SET added_at = 'yesterday' WHERE rid = '{RID1}'"),
        );
        let node = RecordingNode::new(&[NID]);

        let report = reconcile(&registry, &node);

        assert_eq!(report.totals, Totals::default());
        assert!(node.steps().is_empty());
        let profile = seed_radicle::Profile::open(path.parent().unwrap(), "rad").unwrap();
        let corrupt = registry
            .status(&rid(RID1), &profile, None, &cancel)
            .unwrap_err();
        assert_eq!(corrupt.code(), ErrorCode::CorruptState);
        assert_eq!(ledger_rows(&path).0[0].1, "yesterday");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn storage_that_reappears_leaves_only_its_row_pending() {
        let path = path("reappeared");
        let registry = Registry::open(&path).unwrap();
        let cancel = CancellationToken::new();
        for value in [RID1, RID2] {
            registry.add(&rid(value), &nid(), &cancel).unwrap();
        }
        settle_all(&registry);
        for value in [RID1, RID2] {
            registry
                .ledger
                .mark_remove(&rid(value), Timestamp::now())
                .unwrap();
        }
        let mut node = RecordingNode::new(&[NID]);
        node.storage_gone = false;

        let report = reconcile(&registry, &node);

        assert_eq!(report.outcomes.len(), 2);
        for outcome in &report.outcomes {
            assert_eq!(outcome.action, Action::Remove);
            assert_eq!(outcome.result, ResultKind::Pending);
            let error = outcome.error.as_ref().unwrap();
            assert_eq!(error.code(), ErrorCode::StorageFailed);
            assert!(error.retryable());
        }
        assert_eq!(ledger_rows(&path).1.len(), 2);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
