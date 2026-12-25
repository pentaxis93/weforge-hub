//! The long-running reconcile worker: pending work one request at a time,
//! requests not yet attempted first in the order they arrived, then retries
//! least recently attempted first, with a request that stays pending cooling
//! down before its next attempt so newer requests are not held up behind it.

use std::time::{Duration, Instant};

use seed_radicle::CancellationToken;

use crate::ledger::PendingWork;
use crate::operations::acquire_lock;
use crate::reconciler::deadline_after;
use crate::{Error, Node, Outcome, Registry, Request, ResultKind, Timeout};

/// How the worker paces itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkOptions {
    /// The budget for one request, as for [`Registry::reconcile`].
    pub timeout: Timeout,
    /// How long to wait before looking again when no request is ready.
    pub idle: Duration,
    /// How long a request whose outcome is pending waits before its next
    /// attempt.
    pub retry_after: Duration,
}

impl WorkOptions {
    /// The deployed pacing: look again after a second, retry after ten seconds.
    #[must_use]
    pub const fn new(timeout: Timeout) -> Self {
        Self {
            timeout,
            idle: Duration::from_secs(1),
            retry_after: Duration::from_secs(10),
        }
    }
}

/// How often a waiting worker checks for cancellation.
const WAIT_STEP: Duration = Duration::from_millis(50);

/// What this run remembers about the requests it attempted.
#[derive(Default)]
struct Attempts {
    /// Each attempted request with the time its last attempt started.
    last: Vec<(Request, Instant)>,
    /// Each request left pending, with the time its cool-down ends.
    cooling: Vec<(Request, Instant)>,
}

impl Attempts {
    /// Forget requests that are no longer pending and cool-downs that
    /// have ended.
    fn prune(&mut self, pending: &[PendingWork], now: Instant) {
        let is_pending = |request: &Request| pending.iter().any(|work| work.request == *request);
        self.last.retain(|(request, _)| is_pending(request));
        self.cooling
            .retain(|(request, until)| *until > now && is_pending(request));
    }

    fn last_attempt(&self, request: &Request) -> Option<Instant> {
        self.last
            .iter()
            .find(|(attempted, _)| attempted == request)
            .map(|(_, at)| *at)
    }

    /// Among the work not cooling down, the first in `pending` (arrival
    /// order) that this run has not attempted, or else the least recently
    /// attempted one.
    fn select<'work>(&self, pending: &'work [PendingWork]) -> Option<&'work PendingWork> {
        let ready = pending.iter().filter(|work| {
            self.cooling
                .iter()
                .all(|(request, _)| *request != work.request)
        });
        ready.min_by_key(|work| self.last_attempt(&work.request))
    }

    fn started(&mut self, request: &Request, at: Instant) {
        self.last.retain(|(attempted, _)| attempted != request);
        self.last.push((request.clone(), at));
    }
}

impl Registry {
    /// Process pending work one request at a time until cancelled.
    ///
    /// Requests this run has not attempted come first, oldest `requested_at`
    /// first with ties broken by recording order; then requests it attempted
    /// before, least recently attempted first. Each is handled exactly as
    /// [`Registry::reconcile`] handles it, and `observe` receives its
    /// outcome. A request whose outcome is pending is not selected again
    /// for `options.retry_after`; a changed request for the same RID is
    /// new work and is not held back. The reconcile lock is held for the
    /// whole run.
    ///
    /// # Errors
    ///
    /// Returns `lock-failed` when another process holds the reconcile lock
    /// and this registry does not, and any ledger, storage-deletion or
    /// unsafe-storage failure that would stop [`Registry::reconcile`].
    /// Cancellation, including one that interrupts a request, returns `Ok(())`
    /// and leaves that request pending.
    pub fn work<N: Node>(
        &self,
        node: &N,
        options: WorkOptions,
        cancellation: &CancellationToken,
        mut observe: impl FnMut(&Outcome),
    ) -> Result<(), Error> {
        let _operation_lock = if self.held_lock.is_some() {
            None
        } else {
            acquire_lock(self.ledger.path(), false)?
        };
        let mut attempts = Attempts::default();
        loop {
            if cancellation.is_cancelled() {
                return Ok(());
            }
            let pending = self.ledger.pending_by_arrival()?;
            attempts.prune(&pending, Instant::now());
            let Some(work) = attempts.select(&pending) else {
                wait(options.idle, cancellation);
                continue;
            };
            attempts.started(&work.request, Instant::now());
            match self.reconcile_one(node, work, options.timeout, cancellation) {
                Ok(outcome) => {
                    if outcome.result == ResultKind::Pending {
                        attempts
                            .cooling
                            .push((work.request.clone(), deadline_after(options.retry_after)));
                    }
                    observe(&outcome);
                }
                Err(Error::Interrupted(_)) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }
}

fn wait(duration: Duration, cancellation: &CancellationToken) {
    let end = deadline_after(duration);
    while !cancellation.is_cancelled() {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        std::thread::sleep(remaining.min(WAIT_STEP));
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::str::FromStr as _;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use seed_radicle::{
        CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Rid, Scope, SeedPolicy,
        SeedingPolicy, Visibility,
    };

    use super::WorkOptions;
    use crate::fixture::TempDir;
    use crate::{ErrorCode, Identities, Node, Registry, ResultKind, Timeout};

    const RID1: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    const RID2: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const RID3: &str = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";
    const NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";

    /// A node on which every fetch is recorded, fetches of `failing` RIDs
    /// fail after `failure_delay`, deletion is refused when `unsafe_storage`
    /// is set, and the worker is cancelled once `stop_after` fetches or
    /// unseeds happened.
    struct QueueNode {
        calls: Mutex<Vec<(Rid, Instant)>>,
        failing: Vec<Rid>,
        failure_delay: Duration,
        unsafe_storage: bool,
        stop_after: usize,
        cancellation: CancellationToken,
    }

    impl QueueNode {
        fn new(stop_after: usize, cancellation: &CancellationToken) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                failing: Vec::new(),
                failure_delay: Duration::ZERO,
                unsafe_storage: false,
                stop_after,
                cancellation: cancellation.clone(),
            }
        }

        fn record(&self, rid: &Rid) {
            let mut calls = self.calls.lock().expect("calls lock");
            calls.push((*rid, Instant::now()));
            if calls.len() >= self.stop_after {
                self.cancellation.cancel();
            }
        }

        fn rids(&self) -> Vec<Rid> {
            self.calls
                .lock()
                .expect("calls lock")
                .iter()
                .map(|(rid, _)| *rid)
                .collect()
        }
    }

    impl Identities for QueueNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            Ok(CanonicalIdentity {
                delegates: vec![Nid::from_str(NID).expect("NID")],
                visibility: Visibility::Public,
            })
        }
    }

    impl Node for QueueNode {
        fn seed(&self, _: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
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
            _: Option<&Nid>,
            _: Instant,
            _: &CancellationToken,
        ) -> Result<(), NodeError> {
            self.record(rid);
            if self.failing.contains(rid) {
                std::thread::sleep(self.failure_delay);
                return Err(NodeError::Read {
                    context: "fetch",
                    detail: "peer unreachable".to_owned(),
                });
            }
            Ok(())
        }

        fn unseed(&self, rid: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
            self.record(rid);
            Ok(())
        }

        fn delete_storage(&self, _rid: &Rid) -> Result<bool, NodeError> {
            if self.unsafe_storage {
                return Err(NodeError::UnsafeStorage("storage is a symlink".to_owned()));
            }
            Ok(true)
        }
    }

    /// A ledger path in a fresh directory that is removed on drop, so a test
    /// leaves nothing behind even when it panics.
    struct TempLedger {
        _directory: TempDir,
        path: PathBuf,
    }

    impl std::ops::Deref for TempLedger {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.path
        }
    }

    impl AsRef<Path> for TempLedger {
        fn as_ref(&self) -> &Path {
            &self.path
        }
    }

    fn ledger(name: &str) -> TempLedger {
        let directory = TempDir::new(name);
        let path = directory.0.join("ledger.sqlite3");
        TempLedger {
            _directory: directory,
            path,
        }
    }

    /// Fast pacing with a five-second budget for each request.
    fn quick() -> WorkOptions {
        WorkOptions {
            timeout: Timeout::from_secs(5).expect("timeout"),
            idle: Duration::from_millis(10),
            retry_after: Duration::from_millis(300),
        }
    }

    /// Align every pending row's `requested_at` to the same, current second,
    /// so ordering can only be decided by arrival (`rowid`), not the clock.
    fn same_second(path: &Path) {
        let now = crate::Timestamp::now();
        sqlite::open(path)
            .expect("open ledger")
            .execute(format!("UPDATE pending SET requested_at = '{now}'"))
            .expect("align requested_at");
    }

    #[test]
    fn deployed_pacing_is_one_second_idle_and_ten_second_retry() {
        let options = WorkOptions::new(Timeout::DEFAULT);
        assert_eq!(options.timeout, Timeout::DEFAULT);
        assert_eq!(options.idle, Duration::from_secs(1));
        assert_eq!(options.retry_after, Duration::from_secs(10));
    }

    #[test]
    fn arrival_order_breaks_same_second_ties_by_recording_order() {
        let path = ledger("worker-arrival");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        let nid = Nid::from_str(NID).expect("NID");
        let (first, second) = (
            Rid::from_str(RID1).expect("RID"),
            Rid::from_str(RID2).expect("RID"),
        );
        registry.add(&second, &nid, &cancel).expect("add second");
        registry.add(&first, &nid, &cancel).expect("add first");
        same_second(&path);

        let by_rid: Vec<Rid> = registry
            .ledger
            .pending()
            .expect("pending")
            .iter()
            .map(|row| row.request.rid)
            .collect();
        let by_arrival: Vec<Rid> = registry
            .ledger
            .pending_by_arrival()
            .expect("pending")
            .iter()
            .map(|row| row.request.rid)
            .collect();

        assert_eq!(by_rid, [first, second]);
        assert_eq!(by_arrival, [second, first]);
    }

    #[test]
    fn work_verifies_rows_in_arrival_order_and_stops_when_cancelled() {
        let path = ledger("worker-order");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        let nid = Nid::from_str(NID).expect("NID");
        let (first, second) = (
            Rid::from_str(RID1).expect("RID"),
            Rid::from_str(RID2).expect("RID"),
        );
        registry.add(&second, &nid, &cancel).expect("add second");
        registry.add(&first, &nid, &cancel).expect("add first");
        same_second(&path);
        let node = QueueNode::new(2, &cancel);
        let mut observed = Vec::new();

        registry
            .work(&node, quick(), &cancel, |outcome| {
                observed.push((outcome.rid, outcome.result));
            })
            .expect("work stops cleanly");

        assert_eq!(node.rids(), [second, first]);
        assert_eq!(
            observed,
            [
                (second, ResultKind::Verified),
                (first, ResultKind::Verified)
            ]
        );
        assert!(registry.ledger.pending().expect("pending").is_empty());
    }

    #[test]
    fn a_failing_row_cools_down_while_a_newer_row_proceeds() {
        let path = ledger("worker-cooling");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        let nid = Nid::from_str(NID).expect("NID");
        let (failing, healthy) = (
            Rid::from_str(RID1).expect("RID"),
            Rid::from_str(RID2).expect("RID"),
        );
        registry.add(&failing, &nid, &cancel).expect("add failing");
        registry.add(&healthy, &nid, &cancel).expect("add healthy");
        same_second(&path);
        let mut node = QueueNode::new(3, &cancel);
        node.failing = vec![failing];
        let mut observed = Vec::new();

        registry
            .work(&node, quick(), &cancel, |outcome| {
                observed.push((
                    outcome.rid,
                    outcome.result,
                    outcome.error.as_ref().map(crate::Error::code),
                ));
            })
            .expect("work stops cleanly");

        let calls = node.calls.lock().expect("calls lock").clone();
        assert_eq!(
            calls.iter().map(|(rid, _)| *rid).collect::<Vec<_>>(),
            [failing, healthy, failing]
        );
        assert!(calls[2].1.duration_since(calls[0].1) >= Duration::from_millis(300));
        assert_eq!(
            observed,
            [
                (
                    failing,
                    ResultKind::Pending,
                    Some(ErrorCode::FetchIncomplete)
                ),
                (healthy, ResultKind::Verified, None),
                (
                    failing,
                    ResultKind::Pending,
                    Some(ErrorCode::FetchIncomplete)
                ),
            ]
        );
    }

    #[test]
    fn failing_rows_slower_than_their_cool_down_do_not_starve_a_newer_row() {
        let path = ledger("worker-fair");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        let nid = Nid::from_str(NID).expect("NID");
        let [first, second, healthy] =
            [RID1, RID2, RID3].map(|rid| Rid::from_str(rid).expect("RID"));
        for rid in [first, second, healthy] {
            registry.add(&rid, &nid, &cancel).expect("add");
        }
        same_second(&path);
        let mut node = QueueNode::new(3, &cancel);
        node.failing = vec![first, second];
        node.failure_delay = Duration::from_millis(400);

        registry
            .work(&node, quick(), &cancel, |_| {})
            .expect("work stops cleanly");

        assert_eq!(node.rids(), [first, second, healthy]);
    }

    #[test]
    fn work_holds_the_reconcile_lock_so_reconcile_reports_busy() {
        let path = ledger("worker-lock");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        let nid = Nid::from_str(NID).expect("NID");
        registry
            .add(&Rid::from_str(RID1).expect("RID"), &nid, &cancel)
            .expect("add");
        let node = QueueNode::new(1, &cancel);
        let mut busy = None;

        registry
            .work(&node, quick(), &cancel, |_| {
                let other = Registry::open(&path).expect("open second handle");
                busy = Some(
                    other
                        .reconcile(
                            &node,
                            Timeout::from_secs(1).expect("timeout"),
                            &CancellationToken::new(),
                        )
                        .expect("busy reconcile")
                        .busy,
                );
            })
            .expect("work stops cleanly");

        assert_eq!(busy, Some(true));
    }

    #[test]
    fn work_refuses_a_lock_held_elsewhere() {
        let path = ledger("worker-refusals");
        let _held = Registry::open_for_reconcile(&path)
            .expect("open")
            .expect("lock is free");
        let other = Registry::open(&path).expect("open second handle");
        let cancel = CancellationToken::new();
        let node = QueueNode::new(usize::MAX, &cancel);

        let locked = other.work(&node, quick(), &cancel, |_| {});
        assert_eq!(
            locked.expect_err("lock is held").code(),
            ErrorCode::LockFailed
        );
    }

    #[test]
    fn a_cancelled_worker_returns_without_touching_the_node() {
        let path = ledger("worker-cancelled");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        registry
            .add(
                &Rid::from_str(RID1).expect("RID"),
                &Nid::from_str(NID).expect("NID"),
                &cancel,
            )
            .expect("add");
        cancel.cancel();
        let node = QueueNode::new(usize::MAX, &cancel);

        registry
            .work(&node, quick(), &cancel, |_| {})
            .expect("cancelled work is Ok");

        assert!(node.rids().is_empty());
        assert_eq!(registry.ledger.pending().expect("pending").len(), 1);
    }

    #[test]
    fn unsafe_storage_stops_the_worker_with_its_error() {
        let path = ledger("worker-unsafe");
        let registry = Registry::open(&path).expect("open ledger");
        let cancel = CancellationToken::new();
        registry
            .add(
                &Rid::from_str(RID1).expect("RID"),
                &Nid::from_str(NID).expect("NID"),
                &cancel,
            )
            .expect("add");
        let request = registry.ledger.pending().expect("pending")[0]
            .request
            .clone();
        assert!(
            registry
                .ledger
                .begin_rejection(&request)
                .expect("mark for removal")
        );
        let mut node = QueueNode::new(usize::MAX, &cancel);
        node.unsafe_storage = true;

        let stopped = registry.work(&node, quick(), &cancel, |_| {});

        assert_eq!(
            stopped.expect_err("unsafe storage").code(),
            ErrorCode::UnsafeStorage
        );
        assert_eq!(registry.ledger.pending().expect("pending").len(), 1);
    }
}
