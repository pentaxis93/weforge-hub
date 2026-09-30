//! The long-running reconcile worker: pending rows one at a time, rows not
//! yet attempted first in the order they arrived, then retries least recently
//! attempted first, with a row that stays pending cooling down before its
//! next attempt so newer requests are not held up behind it.

use std::time::{Duration, Instant};

use weforge_seed_radicle::CancellationToken;

use crate::ledger::PendingRow;
use crate::operations::acquire_lock;
use crate::reconciler::deadline_after;
use crate::{Error, Generation, Node, Outcome, Registry, ResultKind};

/// How the worker paces itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkOptions {
    /// The budget for one row, as for [`Registry::reconcile`].
    pub timeout: Duration,
    /// How long to wait before looking again when no row is ready.
    pub idle: Duration,
    /// How long a row whose outcome is pending waits before its next attempt.
    pub retry_after: Duration,
}

impl WorkOptions {
    /// The deployed pacing: look again after a second, retry after a minute.
    #[must_use]
    pub const fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            idle: Duration::from_secs(1),
            retry_after: Duration::from_secs(60),
        }
    }
}

/// How often a waiting worker checks for cancellation.
const WAIT_STEP: Duration = Duration::from_millis(50);

/// What this run remembers about the generations it attempted.
#[derive(Default)]
struct Attempts {
    /// Each attempted generation with the time its last attempt started.
    last: Vec<(Generation, Instant)>,
    /// Each generation left pending, with the time its cool-down ends.
    cooling: Vec<(Generation, Instant)>,
}

impl Attempts {
    /// Forget generations that are no longer pending and cool-downs that
    /// have ended.
    fn prune(&mut self, rows: &[PendingRow], now: Instant) {
        let pending =
            |generation: &Generation| rows.iter().any(|row| row.pending.generation == *generation);
        self.last.retain(|(generation, _)| pending(generation));
        self.cooling
            .retain(|(generation, until)| *until > now && pending(generation));
    }

    fn last_attempt(&self, generation: &Generation) -> Option<Instant> {
        self.last
            .iter()
            .find(|(attempted, _)| attempted == generation)
            .map(|(_, at)| *at)
    }

    /// Among rows not cooling down, the first row in `rows` (arrival order)
    /// that this run has not attempted, or else the least recently
    /// attempted one.
    fn select<'rows>(&self, rows: &'rows [PendingRow]) -> Option<&'rows PendingRow> {
        let ready = rows.iter().filter(|row| {
            self.cooling
                .iter()
                .all(|(generation, _)| *generation != row.pending.generation)
        });
        ready.min_by_key(|row| self.last_attempt(&row.pending.generation))
    }

    fn started(&mut self, generation: &Generation, at: Instant) {
        self.last.retain(|(attempted, _)| attempted != generation);
        self.last.push((generation.clone(), at));
    }
}

impl Registry {
    /// Process pending rows one at a time until cancelled.
    ///
    /// Rows this run has not attempted come first, oldest `requested_at`
    /// first with ties broken by recording order; then rows it attempted
    /// before, least recently attempted first. Each row is handled exactly
    /// as [`Registry::reconcile`] handles it, and `observe` receives its
    /// outcome. A generation whose outcome is pending is not selected again
    /// for `options.retry_after`; a changed generation for the same RID is
    /// new work and is not held back. The reconcile lock is held for the
    /// whole run.
    ///
    /// # Errors
    ///
    /// Returns `invalid-option` for a zero timeout, `lock-failed` when another
    /// process holds the reconcile lock and this registry does not, and any
    /// ledger, storage-deletion or unsafe-storage failure that would stop
    /// [`Registry::reconcile`]. Cancellation, including one that interrupts a
    /// row, returns `Ok(())` and leaves that row pending.
    pub fn work<N: Node>(
        &self,
        node: &N,
        options: WorkOptions,
        cancellation: &CancellationToken,
        mut observe: impl FnMut(&Outcome),
    ) -> Result<(), Error> {
        if options.timeout.is_zero() {
            return Err(Error::InvalidOption(
                "timeout must be a positive integer".to_owned(),
            ));
        }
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
            let rows = self.ledger.pending_by_arrival()?;
            attempts.prune(&rows, Instant::now());
            let Some(row) = attempts.select(&rows) else {
                wait(options.idle, cancellation);
                continue;
            };
            attempts.started(&row.pending.generation, Instant::now());
            match self.reconcile_row(node, row, options.timeout, cancellation) {
                Ok(outcome) => {
                    if outcome.result == ResultKind::Pending {
                        attempts.cooling.push((
                            row.pending.generation.clone(),
                            deadline_after(options.retry_after),
                        ));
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

    use weforge_seed_radicle::{
        CancellationToken, CanonicalIdentity, Error as NodeError, Nid, Rid, Scope, SeedPolicy,
        SeedingPolicy, Visibility,
    };

    use super::WorkOptions;
    use crate::fixture::TempDir;
    use crate::{ErrorCode, Node, Registry, ResultKind};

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

    impl Node for QueueNode {
        fn identity(&self, _rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
            Ok(CanonicalIdentity {
                delegates: vec![Nid::from_str(NID).expect("NID")],
                visibility: Visibility::Public,
            })
        }

        fn seed(&self, _: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
            Ok(())
        }

        fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
            Ok(Some(SeedPolicy {
                rid: *rid,
                policy: SeedingPolicy::Allow { scope: Scope::All },
            }))
        }

        fn fetch(&self, rid: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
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

    fn quick(timeout: Duration) -> WorkOptions {
        WorkOptions {
            timeout,
            idle: Duration::from_millis(10),
            retry_after: Duration::from_millis(300),
        }
    }

    /// Align every pending row's `requested_at` to the same, current second,
    /// so ordering can only be decided by arrival (`rowid`), not the clock.
    fn same_second(path: &Path) {
        let now = crate::ledger::now_timestamp().expect("current time");
        sqlite::open(path)
            .expect("open ledger")
            .execute(format!("UPDATE pending SET requested_at = '{now}'"))
            .expect("align requested_at");
    }

    #[test]
    fn deployed_pacing_is_one_second_idle_and_one_minute_retry() {
        let options = WorkOptions::new(Duration::from_secs(180));
        assert_eq!(options.timeout, Duration::from_secs(180));
        assert_eq!(options.idle, Duration::from_secs(1));
        assert_eq!(options.retry_after, Duration::from_secs(60));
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
            .map(|row| row.pending.generation.rid)
            .collect();
        let by_arrival: Vec<Rid> = registry
            .ledger
            .pending_by_arrival()
            .expect("pending")
            .iter()
            .map(|row| row.pending.generation.rid)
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
            .work(&node, quick(Duration::from_secs(5)), &cancel, |outcome| {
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
            .work(&node, quick(Duration::from_secs(5)), &cancel, |outcome| {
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
            .work(&node, quick(Duration::from_secs(5)), &cancel, |_| {})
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
            .work(&node, quick(Duration::from_secs(5)), &cancel, |_| {
                let other = Registry::open(&path).expect("open second handle");
                busy = Some(
                    other
                        .reconcile(&node, Duration::from_secs(1), &CancellationToken::new())
                        .expect("busy reconcile")
                        .busy,
                );
            })
            .expect("work stops cleanly");

        assert_eq!(busy, Some(true));
    }

    #[test]
    fn work_refuses_a_lock_held_elsewhere_and_a_zero_timeout() {
        let path = ledger("worker-refusals");
        let held = Registry::open_for_reconcile(&path)
            .expect("open")
            .expect("lock is free");
        let other = Registry::open(&path).expect("open second handle");
        let cancel = CancellationToken::new();
        let node = QueueNode::new(usize::MAX, &cancel);

        let locked = other.work(&node, quick(Duration::from_secs(5)), &cancel, |_| {});
        assert_eq!(
            locked.expect_err("lock is held").code(),
            ErrorCode::LockFailed
        );

        let zero = held.work(&node, quick(Duration::ZERO), &cancel, |_| {});
        assert_eq!(
            zero.expect_err("zero timeout").code(),
            ErrorCode::InvalidOption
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
            .work(&node, quick(Duration::from_secs(5)), &cancel, |_| {})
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
        let generation = registry.ledger.pending().expect("pending")[0]
            .pending
            .generation
            .clone();
        assert!(
            registry
                .ledger
                .begin_rejection(&generation)
                .expect("mark for removal")
        );
        let mut node = QueueNode::new(usize::MAX, &cancel);
        node.unsafe_storage = true;

        let stopped = registry.work(&node, quick(Duration::from_secs(5)), &cancel, |_| {});

        assert_eq!(
            stopped.expect_err("unsafe storage").code(),
            ErrorCode::UnsafeStorage
        );
        assert_eq!(registry.ledger.pending().expect("pending").len(), 1);
    }
}
