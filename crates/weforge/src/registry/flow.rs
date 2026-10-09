//! Observation-driven confirmation of registration and removal on the seed.

use std::time::{Duration, Instant};

use registry_api::{self as api, Action, ReceivedCode, RepoId, TargetQuery};

use crate::{
    process::Processes,
    registry::{
        sign::{self, RequestSigner},
        transport::{Client, Failure, Response},
        wire::{self, Reply, Status, TargetResult, Verification},
    },
    report::{Error, ErrorCode},
    state::{self, SeedTarget},
};

pub const POLL_START: Duration = Duration::from_secs(1);
pub(crate) const POLL_MAX: Duration = Duration::from_secs(5);
pub(crate) const ERROR_START: Duration = Duration::from_secs(1);
pub(crate) const ERROR_MAX: Duration = Duration::from_secs(8);
pub(crate) const JITTER: f64 = 0.2;
pub(crate) const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(10);
pub(crate) const TARGET_RETRY_MIN: Duration = Duration::from_secs(5);
pub(crate) const RECHALLENGE_LIMIT: u32 = 2;

#[derive(Debug)]
pub struct Confirmed {
    pub url: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedRemoval {
    Removed,
    NotRegistered,
}

pub enum AnnounceError {
    Retryable(Error),
    Fatal(Error),
}
pub trait Announce {
    /// Announce the repository through its native node before the deadline.
    ///
    /// # Errors
    ///
    /// Errors depend on the announcer and are classified as retryable or fatal. The
    /// `init` announcer returns `node-unavailable` for an unavailable node or expired
    /// deadline, and passes through cancellation (`interrupted`).
    fn announce(&mut self, processes: &Processes, deadline: Instant) -> Result<(), AnnounceError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddStep {
    Wait,
    TargetStatus,
    Rejected,
    Add,
}
#[must_use]
pub fn add_step(status: &Status, accepted_add: bool) -> AddStep {
    if status.pending.is_some() {
        AddStep::Wait
    } else if status.registered {
        AddStep::TargetStatus
    } else if accepted_add {
        AddStep::Rejected
    } else {
        AddStep::Add
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalCause {
    HistoryRewritten,
    NotThisRepository,
    SeedCopyUnusable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetStep {
    Complete,
    Retry,
    Final(FinalCause),
}
#[must_use]
pub fn target_step(result: &TargetResult) -> TargetStep {
    if result.verification == Verification::Verified {
        return TargetStep::Complete;
    }
    // A failed target without a code is broken on the wire, and an unknown
    // code says nothing this client understands: neither is verification,
    // and waiting claims nothing about either.
    let Some(ReceivedCode::Known(code)) = result.error_code.as_ref() else {
        return TargetStep::Retry;
    };
    match code {
        api::ErrorCode::TargetNotInBranch => TargetStep::Final(FinalCause::HistoryRewritten),
        api::ErrorCode::NotPublic | api::ErrorCode::IdentityMismatch => {
            TargetStep::Final(FinalCause::NotThisRepository)
        }
        api::ErrorCode::ContentInvalid
        | api::ErrorCode::UnsupportedExternalObjects
        | api::ErrorCode::UnsafeStorage => TargetStep::Final(FinalCause::SeedCopyUnusable),
        // `content-unavailable`, `timeout`, `identity-inspection-failed`,
        // `git-command-failed`, `operation-failed`, and any code that is not
        // a predicate result.
        _ => TargetStep::Retry,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoveStep {
    Remove,
    Wait,
    Done(SeedRemoval),
}
#[must_use]
pub fn remove_step(
    status: &Status,
    accepted_remove: bool,
    registered_at_start: bool,
) -> RemoveStep {
    if status.pending.is_some() {
        RemoveStep::Wait
    } else if status.registered {
        RemoveStep::Remove
    } else if accepted_remove || registered_at_start {
        RemoveStep::Done(SeedRemoval::Removed)
    } else {
        RemoveStep::Done(SeedRemoval::NotRegistered)
    }
}

#[must_use]
pub fn next_poll(previous: Duration, changed: bool) -> Duration {
    if changed {
        POLL_START
    } else {
        previous.saturating_mul(2).min(POLL_MAX)
    }
}
#[must_use]
pub fn error_backoff(attempt: u32, jitter: f64) -> Duration {
    let multiplier = 2u32.saturating_pow(attempt);
    ERROR_START
        .saturating_mul(multiplier)
        .min(ERROR_MAX)
        .mul_f64(1.0 + jitter.clamp(-JITTER, JITTER))
}
#[must_use]
pub fn wait_until(now: Instant, deadline: Instant, delay: Duration) -> Instant {
    now.checked_add(delay).unwrap_or(deadline).min(deadline)
}
#[must_use]
pub fn announce_due(now: Instant, last: Option<Instant>) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= ANNOUNCE_INTERVAL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observed {
    Unreached,
    Busy,
    NotFetched,
    Processing,
    MissingContent,
    Deleting,
}
impl Observed {
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Unreached => "the seed could not be reached",
            Self::Busy => "the seed was busy",
            Self::NotFetched => "the seed has not fetched the repository yet",
            Self::Processing => "the seed is still processing earlier requests",
            Self::MissingContent => "the seed holds the repository but not yet the initial commit",
            Self::Deleting => "the seed has not finished deleting its copy",
        }
    }
}

fn jitter() -> f64 {
    (f64::from(uuid::Uuid::new_v4().as_bytes()[0]) / 255.0) * 2.0 * JITTER - JITTER
}
fn sleep_until(processes: &Processes, until: Instant) -> Result<(), Error> {
    loop {
        processes.check_cancelled()?;
        let Some(remaining) = until.checked_duration_since(Instant::now()) else {
            return Ok(());
        };
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}
fn request<T>(
    result: Result<Response, Failure>,
    classify: impl FnOnce(u16, &[u8]) -> Reply<T>,
) -> Result<Option<Reply<T>>, Error> {
    match result {
        Ok(response) => Ok(Some(classify(response.status, &response.body))),
        Err(Failure::Unreachable(detail)) => Ok(Some(Reply::Transport { detail })),
        Err(Failure::Deadline) => Ok(None),
        Err(Failure::Cancelled(error)) => Err(error),
    }
}
fn broken(detail: &str) -> Error {
    Error::new(
        ErrorCode::ToolVerificationFailed,
        format!(
            "The WeForge registry's response did not follow the registry contract: {detail}. Nothing further was sent."
        ),
    )
}
fn refused(code: &str, message: &str) -> Error {
    Error::new(
        ErrorCode::PublicUnavailable,
        format!(
            "The WeForge seed refused the request ({code}: {message}); the seed needs its operator."
        ),
    )
}
fn timeout_setup(last: Observed, detail: Option<&str>) -> Error {
    let suffix = if last == Observed::Unreached {
        detail
            .map(|value| format!(" ({value})"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    Error::new(
        ErrorCode::ToolFailed,
        format!(
            "Seed confirmation timed out: {}{suffix}; local public setup remains usable.",
            last.describe()
        ),
    )
}
fn timeout_lookup(timed_out: &std::cell::Cell<bool>, rid: &str, last: Observed) -> Error {
    timed_out.set(true);
    Error::new(
        ErrorCode::ToolFailed,
        format!(
            "The WeForge seed could not report on {rid} before the timeout: {}.",
            last.describe()
        ),
    )
}
fn timeout_remove(rid: &str, last: Observed) -> Error {
    Error::new(
        ErrorCode::ToolFailed,
        format!(
            "SeedRemoval of {rid} was not confirmed before the timeout: {}.",
            last.describe()
        ),
    )
}
fn pending_add(status: &Status) -> Observed {
    if status.pending.as_ref().is_some_and(|p| p.unverified) {
        Observed::NotFetched
    } else {
        Observed::Processing
    }
}
fn pending_remove(status: &Status) -> Observed {
    if status.registered {
        Observed::Processing
    } else {
        Observed::Deleting
    }
}
fn observation(status: &Status) -> (bool, Option<wire::Pending>) {
    (status.registered, status.pending.clone())
}
/// `rid` as the API's identifier: only a canonical `rad:z…` RID.
fn repository(rid: &str) -> Result<RepoId, Error> {
    registry_api::canonical_rid(rid).ok_or_else(|| {
        Error::new(
            ErrorCode::InvalidInput,
            "Repository ID must be a canonical rad:z… identifier.",
        )
    })
}
fn delay(processes: &Processes, deadline: Instant, duration: Duration) -> Result<(), Error> {
    sleep_until(processes, wait_until(Instant::now(), deadline, duration))
}
fn backoff(processes: &Processes, deadline: Instant, failures: &mut u32) -> Result<(), Error> {
    let duration = error_backoff(*failures, jitter());
    *failures = failures.saturating_add(1);
    delay(processes, deadline, duration)
}
fn announce_if_due(
    announcer: &mut dyn Announce,
    processes: &Processes,
    deadline: Instant,
    announced_at: &mut Option<Instant>,
) -> Result<(), Error> {
    if announce_due(Instant::now(), *announced_at) {
        *announced_at = Some(Instant::now());
        match announcer.announce(processes, deadline) {
            Ok(()) | Err(AnnounceError::Retryable(_)) => {}
            Err(AnnounceError::Fatal(error)) => return Err(error),
        }
    }
    Ok(())
}
fn check(
    processes: &Processes,
    deadline: Instant,
    timeout: impl FnOnce() -> Error,
) -> Result<(), Error> {
    processes.check_cancelled()?;
    if Instant::now() >= deadline {
        Err(timeout())
    } else {
        Ok(())
    }
}
fn terminal<T>(reply: Reply<T>, signer: Option<(&str, &str)>) -> Error {
    match (reply, signer) {
        (Reply::Broken { detail }, _) => broken(&detail),
        (Reply::Refused { code, .. }, Some((rid, nid))) if code == api::ErrorCode::NotDelegate => {
            Error::new(
                ErrorCode::PublicUnavailable,
                format!(
                    "Only a delegate of {rid} can remove it from the seed. This profile's key ({nid}) is not a delegate in the seed's copy."
                ),
            )
        }
        (Reply::Refused { code, message }, _) => refused(code.as_str(), &message),
        _ => unreachable!("only terminal replies reach this helper"),
    }
}

enum MutationAttempt {
    Acknowledged(bool),
    Retry(RetryReason),
}
enum RetryReason {
    Transport(String),
    Busy,
    RechallengeLimit,
}

struct MutationRequest<'a, S: RequestSigner + ?Sized> {
    client: &'a Client,
    signer: &'a S,
    action: Action,
    rid: &'a RepoId,
    processes: &'a Processes,
    deadline: Instant,
    rechallenges: &'a mut u32,
}

fn map_reply<T, U>(reply: Reply<T>, on_ok: impl FnOnce(T) -> U) -> Reply<U> {
    match reply {
        Reply::Ok(value) => Reply::Ok(on_ok(value)),
        Reply::Rechallenge => Reply::Rechallenge,
        Reply::Wait { code } => Reply::Wait { code },
        Reply::Refused { code, message } => Reply::Refused { code, message },
        Reply::Broken { detail } => Reply::Broken { detail },
        Reply::Transport { detail } => Reply::Transport { detail },
    }
}

/// One signed mutation, including bounded immediate rechallenges. Callers
/// restart from plain status after every retryable outcome.
fn signed_mutation<S: RequestSigner + ?Sized>(
    mutation: MutationRequest<'_, S>,
    timeout: impl Fn() -> Error,
) -> Result<MutationAttempt, Error> {
    let MutationRequest {
        client,
        signer,
        action,
        rid,
        processes,
        deadline,
        rechallenges,
    } = mutation;
    let signer_id = sign::signer_id(signer);
    let nid = signer_id.to_string();
    let rid_text = rid.to_string();
    loop {
        check(processes, deadline, &timeout)?;
        let Some(reply) = request(
            client.challenge(processes, deadline),
            wire::classify_challenge,
        )?
        else {
            return Err(timeout());
        };
        let challenge = match reply {
            Reply::Ok(challenge) => challenge,
            Reply::Transport { detail } => {
                return Ok(MutationAttempt::Retry(RetryReason::Transport(detail)));
            }
            Reply::Wait { .. } => return Ok(MutationAttempt::Retry(RetryReason::Busy)),
            Reply::Rechallenge => {
                *rechallenges = rechallenges.saturating_add(1);
                if *rechallenges < RECHALLENGE_LIMIT {
                    continue;
                }
                *rechallenges = 0;
                return Ok(MutationAttempt::Retry(RetryReason::RechallengeLimit));
            }
            other => return Err(terminal(other, None)),
        };
        let auth = sign::authorization(
            signer,
            client.config().host(),
            action,
            rid,
            &challenge,
            deadline,
        )?;
        let result = match action {
            Action::Add => client.add(rid, &auth, processes, deadline),
            Action::Remove => client.remove(rid, &auth, processes, deadline),
        };
        let Some(reply) = request(result, |status, body| match action {
            Action::Add => map_reply(wire::classify_add(status, body, rid, &signer_id), |r| {
                r.added
            }),
            Action::Remove => {
                map_reply(wire::classify_remove(status, body, rid, &signer_id), |_| {
                    true
                })
            }
        })?
        else {
            return Err(timeout());
        };
        match reply {
            Reply::Ok(added) => {
                *rechallenges = 0;
                return Ok(MutationAttempt::Acknowledged(added));
            }
            Reply::Rechallenge => {
                *rechallenges = rechallenges.saturating_add(1);
                if *rechallenges < RECHALLENGE_LIMIT {
                    continue;
                }
                *rechallenges = 0;
                return Ok(MutationAttempt::Retry(RetryReason::RechallengeLimit));
            }
            Reply::Transport { detail } => {
                return Ok(MutationAttempt::Retry(RetryReason::Transport(detail)));
            }
            Reply::Wait { .. } => return Ok(MutationAttempt::Retry(RetryReason::Busy)),
            other => {
                let delegate =
                    (action == Action::Remove).then_some((rid_text.as_str(), nid.as_str()));
                return Err(terminal(other, delegate));
            }
        }
    }
}

/// Confirm that the seed holds the public repository and its initial content.
///
/// # Errors
///
/// Returns `public-unavailable` when the seed rejects the repository or reports a
/// final target failure, and `tool-verification-failed` for missing target evidence.
/// Passes through registry protocol errors (`public-unavailable`,
/// `tool-verification-failed`), deadline errors (`tool-failed`), cancellation
/// (`interrupted`), signing errors and fatal announcement errors.
#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
pub fn confirm_add<S: RequestSigner + ?Sized>(
    client: &Client,
    signer: &S,
    target: &SeedTarget,
    announcer: &mut dyn Announce,
    processes: &Processes,
    deadline: Instant,
) -> Result<Confirmed, Error> {
    let mut accepted_add = false;
    let mut announced_at = None;
    let mut last = Observed::Unreached;
    let mut transport_detail = None;
    let mut poll = POLL_START;
    let mut previous = None;
    let mut errors = 0;
    let mut failed_plain_status = false;
    let mut rechallenges = 0;
    let rid = repository(&target.rid)?;
    'turn: loop {
        check(processes, deadline, || {
            timeout_setup(last, transport_detail.as_deref())
        })?;
        let Some(reply) = request(client.status(&rid, None, processes, deadline), |s, b| {
            wire::classify_status(s, b, false)
        })?
        else {
            return Err(timeout_setup(last, transport_detail.as_deref()));
        };
        let status = match reply {
            Reply::Ok(status) => {
                if failed_plain_status {
                    errors = 0;
                    failed_plain_status = false;
                }
                status
            }
            Reply::Transport { detail } => {
                failed_plain_status = true;
                last = Observed::Unreached;
                transport_detail = Some(detail);
                backoff(processes, deadline, &mut errors)?;
                continue;
            }
            Reply::Wait { .. } => {
                failed_plain_status = true;
                last = Observed::Busy;
                backoff(processes, deadline, &mut errors)?;
                continue;
            }
            other => return Err(terminal(other, None)),
        };
        let mut status = status;
        loop {
            let changed = previous.replace(observation(&status)) != Some(observation(&status));
            if changed {
                errors = 0;
            }
            match add_step(&status, accepted_add) {
                AddStep::Wait => {
                    last = pending_add(&status);
                    announce_if_due(announcer, processes, deadline, &mut announced_at)?;
                    poll = next_poll(poll, changed);
                    delay(processes, deadline, poll)?;
                    break;
                }
                AddStep::Rejected => {
                    return Err(Error::new(
                        ErrorCode::PublicUnavailable,
                        format!(
                            "The WeForge seed fetched {} and did not keep it. Only a delegate of the repository can add it, and the repository must be public.",
                            target.rid
                        ),
                    ));
                }
                AddStep::TargetStatus => {
                    last = Observed::MissingContent;
                    let requested = TargetQuery::new(
                        &target.creator_nid,
                        &target.branch,
                        &target.initial_commit,
                    );
                    let Some(reply) = request(
                        client.status(&rid, Some(&requested), processes, deadline),
                        |s, b| wire::classify_status(s, b, true),
                    )?
                    else {
                        return Err(timeout_setup(last, transport_detail.as_deref()));
                    };
                    let target_status = match reply {
                        Reply::Ok(status) => {
                            errors = 0;
                            status
                        }
                        Reply::Transport { detail } => {
                            failed_plain_status = false;
                            last = Observed::Unreached;
                            transport_detail = Some(detail);
                            backoff(processes, deadline, &mut errors)?;
                            continue 'turn;
                        }
                        Reply::Wait { .. } => {
                            failed_plain_status = false;
                            last = Observed::Busy;
                            backoff(processes, deadline, &mut errors)?;
                            continue 'turn;
                        }
                        other => return Err(terminal(other, None)),
                    };
                    if !target_status.registered || target_status.pending.is_some() {
                        status = target_status;
                        continue;
                    }
                    let Some(result) = target_status.target.as_ref() else {
                        return Err(broken(
                            "a registered, settled status carried no target result",
                        ));
                    };
                    match target_step(result) {
                        TargetStep::Complete => {
                            return Ok(Confirmed {
                                url: target_status.url,
                            });
                        }
                        TargetStep::Retry => {
                            last = Observed::MissingContent;
                            announce_if_due(announcer, processes, deadline, &mut announced_at)?;
                            poll = next_poll(poll, changed);
                            delay(processes, deadline, poll.max(TARGET_RETRY_MIN))?;
                            break;
                        }
                        TargetStep::Final(cause) => {
                            let Some(code) = result.error_code.as_ref() else {
                                return Err(broken("a failed target carried no error code"));
                            };
                            let code = code.as_str();
                            let message = match cause {
                                FinalCause::HistoryRewritten => format!(
                                    "The creator's branch {} on the WeForge seed no longer contains the initial commit {}; its history was rewritten after setup.",
                                    target.branch, target.initial_commit
                                ),
                                FinalCause::NotThisRepository => format!(
                                    "The WeForge seed's copy of {} is not the public repository this setup created ({code}).",
                                    target.rid
                                ),
                                FinalCause::SeedCopyUnusable => format!(
                                    "The WeForge seed's copy of {} is unusable ({code}) and needs its operator.",
                                    target.rid
                                ),
                            };
                            return Err(Error::new(ErrorCode::PublicUnavailable, message));
                        }
                    }
                }
                AddStep::Add => {
                    match announcer.announce(processes, deadline) {
                        Ok(()) => announced_at = Some(Instant::now()),
                        Err(AnnounceError::Retryable(_)) => {
                            failed_plain_status = false;
                            announced_at = Some(Instant::now());
                            backoff(processes, deadline, &mut errors)?;
                            continue 'turn;
                        }
                        Err(AnnounceError::Fatal(error)) => return Err(error),
                    }
                    match signed_mutation(
                        MutationRequest {
                            client,
                            signer,
                            action: Action::Add,
                            rid: &rid,
                            processes,
                            deadline,
                            rechallenges: &mut rechallenges,
                        },
                        || timeout_setup(last, transport_detail.as_deref()),
                    )? {
                        MutationAttempt::Acknowledged(added) => {
                            accepted_add |= added;
                            errors = 0;
                        }
                        MutationAttempt::Retry(reason) => {
                            failed_plain_status = false;
                            match reason {
                                RetryReason::Transport(detail) => {
                                    last = Observed::Unreached;
                                    transport_detail = Some(detail);
                                }
                                RetryReason::Busy => last = Observed::Busy,
                                RetryReason::RechallengeLimit => {}
                            }
                            backoff(processes, deadline, &mut errors)?;
                        }
                    }
                    break;
                }
            }
        }
    }
}

/// The registry's answer once the repository is registered.
#[derive(Debug)]
pub struct Registered {
    pub url: String,
    /// Whether the first status read found the repository registered.
    pub already: bool,
}

/// Why `register` stopped short of registered.
#[derive(Debug)]
pub enum Stop {
    /// The deadline passed, or the run was cancelled. The seed may hold an
    /// add whose acknowledgement never arrived, so rerunning continues from
    /// the status rather than repeating anything.
    Resumable(Error),
    /// A refusal, a broken reply, a signing or announcement failure:
    /// rerunning without a change repeats it.
    Failed(Error),
}

impl Stop {
    #[must_use]
    pub fn into_error(self) -> Error {
        match self {
            Self::Resumable(error) | Self::Failed(error) => error,
        }
    }
}

/// Register `rid` with the `WeForge` registry and wait until the seed reports
/// it registered. The status comes first: pending means keep waiting,
/// registered means done, unknown means add. The registry is keyed by RID,
/// so repeating the add is safe. `signer` is called at the first add and
/// not before: a registered repository needs no key.
///
/// # Errors
///
/// `Stop::Resumable` carries `tool-failed` when the deadline passes and
/// `interrupted` on cancellation. `Stop::Failed` carries
/// `public-unavailable` when the seed did not keep the repository, registry
/// reply errors (`public-unavailable`, `tool-verification-failed`), signer
/// construction and signing errors, and fatal announcement errors.
pub fn register<S: RequestSigner>(
    client: &Client,
    signer: impl FnOnce() -> Result<S, Error>,
    rid: &str,
    announcer: &mut dyn Announce,
    processes: &Processes,
    deadline: Instant,
) -> Result<Registered, Stop> {
    let timed_out = std::cell::Cell::new(false);
    attempt(
        client, signer, rid, announcer, processes, deadline, &timed_out,
    )
    .map_err(|error| {
        // `interrupted` is the one code only `Processes::check_cancelled`
        // produces; the deadline is recorded where its error is made.
        if timed_out.get() || error.code == ErrorCode::Interrupted {
            Stop::Resumable(error)
        } else {
            Stop::Failed(error)
        }
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
fn attempt<S: RequestSigner>(
    client: &Client,
    make_signer: impl FnOnce() -> Result<S, Error>,
    rid: &str,
    announcer: &mut dyn Announce,
    processes: &Processes,
    deadline: Instant,
    timed_out: &std::cell::Cell<bool>,
) -> Result<Registered, Error> {
    let repository = repository(rid)?;
    let mut make_signer = Some(make_signer);
    let mut signer: Option<S> = None;
    let mut accepted_add = false;
    let mut announced_at = None;
    let mut last = Observed::Unreached;
    let mut transport_detail = None;
    let mut poll = POLL_START;
    let mut previous = None;
    let mut errors = 0;
    let mut failed_plain_status = false;
    let mut rechallenges = 0;
    let mut first = true;
    loop {
        check(processes, deadline, || {
            timeout(timed_out, rid, last, transport_detail.as_deref())
        })?;
        let Some(reply) = request(
            client.status(&repository, None, processes, deadline),
            |s, b| wire::classify_status(s, b, false),
        )?
        else {
            return Err(timeout(timed_out, rid, last, transport_detail.as_deref()));
        };
        let status = match reply {
            Reply::Ok(status) => {
                if failed_plain_status {
                    errors = 0;
                    failed_plain_status = false;
                }
                status
            }
            Reply::Transport { detail } => {
                failed_plain_status = true;
                last = Observed::Unreached;
                transport_detail = Some(detail);
                backoff(processes, deadline, &mut errors)?;
                continue;
            }
            Reply::Wait { .. } => {
                failed_plain_status = true;
                last = Observed::Busy;
                backoff(processes, deadline, &mut errors)?;
                continue;
            }
            other => return Err(terminal(other, None)),
        };
        last = if status.pending.is_some() {
            pending_add(&status)
        } else {
            Observed::NotFetched
        };
        let already = std::mem::replace(&mut first, false);
        let changed = previous.replace(observation(&status)) != Some(observation(&status));
        if changed {
            errors = 0;
        }
        match add_step(&status, accepted_add) {
            AddStep::TargetStatus => {
                return Ok(Registered {
                    url: status.url,
                    already,
                });
            }
            AddStep::Wait => {
                last = pending_add(&status);
                announce_if_due(announcer, processes, deadline, &mut announced_at)?;
                poll = next_poll(poll, changed);
                delay(processes, deadline, poll)?;
            }
            AddStep::Rejected => {
                return Err(Error::new(
                    ErrorCode::PublicUnavailable,
                    format!(
                        "The WeForge seed fetched {rid} and did not keep it. Only a delegate of the repository can add it, and the repository must be public."
                    ),
                ));
            }
            AddStep::Add => {
                match announcer.announce(processes, deadline) {
                    Ok(()) => announced_at = Some(Instant::now()),
                    Err(AnnounceError::Retryable(_)) => {
                        failed_plain_status = false;
                        announced_at = Some(Instant::now());
                        backoff(processes, deadline, &mut errors)?;
                        continue;
                    }
                    Err(AnnounceError::Fatal(error)) => return Err(error),
                }
                if signer.is_none() {
                    let make = make_signer.take().ok_or_else(|| {
                        state::conflict("The registration signer was requested twice.")
                    })?;
                    signer = Some(make()?);
                }
                let Some(signer) = signer.as_ref() else {
                    return Err(state::conflict("The registration signer is missing."));
                };
                match signed_mutation(
                    MutationRequest {
                        client,
                        signer,
                        action: Action::Add,
                        rid: &repository,
                        processes,
                        deadline,
                        rechallenges: &mut rechallenges,
                    },
                    || timeout(timed_out, rid, last, transport_detail.as_deref()),
                )? {
                    MutationAttempt::Acknowledged(added) => {
                        accepted_add |= added;
                        errors = 0;
                    }
                    MutationAttempt::Retry(reason) => {
                        failed_plain_status = false;
                        match reason {
                            RetryReason::Transport(detail) => {
                                last = Observed::Unreached;
                                transport_detail = Some(detail);
                            }
                            RetryReason::Busy => last = Observed::Busy,
                            RetryReason::RechallengeLimit => {}
                        }
                        backoff(processes, deadline, &mut errors)?;
                    }
                }
            }
        }
    }
}

/// The deadline's error, recorded as such for `register`'s classification.
fn timeout(
    timed_out: &std::cell::Cell<bool>,
    rid: &str,
    last: Observed,
    detail: Option<&str>,
) -> Error {
    timed_out.set(true);
    timeout_register(rid, last, detail)
}

fn timeout_register(rid: &str, last: Observed, detail: Option<&str>) -> Error {
    let suffix = if last == Observed::Unreached {
        detail
            .map(|value| format!(" ({value})"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    Error::new(
        ErrorCode::ToolFailed,
        format!(
            "WeForge did not finish registering {rid} before the timeout: {}{suffix}.",
            last.describe()
        ),
    )
}

/// Read the repository status, retrying transient registry failures.
///
/// # Errors
///
/// `Stop::Resumable` carries deadline errors (`tool-failed`) and cancellation
/// (`interrupted`). `Stop::Failed` carries registry reply errors
/// (`public-unavailable`, `tool-verification-failed`) and invalid repository IDs
/// (`invalid-input`).
pub fn lookup(
    client: &Client,
    rid: &str,
    processes: &Processes,
    deadline: Instant,
) -> Result<Status, Stop> {
    let timed_out = std::cell::Cell::new(false);
    attempt_lookup(client, rid, processes, deadline, &timed_out).map_err(|error| {
        if timed_out.get() || error.code == ErrorCode::Interrupted {
            Stop::Resumable(error)
        } else {
            Stop::Failed(error)
        }
    })
}

fn attempt_lookup(
    client: &Client,
    rid: &str,
    processes: &Processes,
    deadline: Instant,
    timed_out: &std::cell::Cell<bool>,
) -> Result<Status, Error> {
    let repository = repository(rid)?;
    let mut last = Observed::Unreached;
    let mut errors = 0;
    loop {
        check(processes, deadline, || timeout_lookup(timed_out, rid, last))?;
        let Some(reply) = request(
            client.status(&repository, None, processes, deadline),
            |s, b| wire::classify_status(s, b, false),
        )?
        else {
            return Err(timeout_lookup(timed_out, rid, last));
        };
        match reply {
            Reply::Ok(status) => return Ok(status),
            Reply::Transport { .. } => last = Observed::Unreached,
            Reply::Wait { .. } => last = Observed::Busy,
            other => return Err(terminal(other, None)),
        }
        backoff(processes, deadline, &mut errors)?;
    }
}

/// Remove a repository from the seed and confirm that removal settled.
///
/// # Errors
///
/// Passes through registry reply errors (`public-unavailable`,
/// `tool-verification-failed`), deadline errors (`tool-failed`), cancellation
/// (`interrupted`) and authorization or signing errors.
pub fn remove<S: RequestSigner + ?Sized>(
    client: &Client,
    signer: &S,
    rid: &str,
    registered_at_start: bool,
    processes: &Processes,
    deadline: Instant,
) -> Result<SeedRemoval, Error> {
    let repository = repository(rid)?;
    let mut accepted_remove = false;
    let mut last = Observed::Unreached;
    let mut poll = POLL_START;
    let mut previous = None;
    let mut errors = 0;
    let mut failed_plain_status = false;
    let mut rechallenges = 0;
    loop {
        check(processes, deadline, || timeout_remove(rid, last))?;
        let Some(reply) = request(
            client.status(&repository, None, processes, deadline),
            |s, b| wire::classify_status(s, b, false),
        )?
        else {
            return Err(timeout_remove(rid, last));
        };
        let status = match reply {
            Reply::Ok(status) => {
                if failed_plain_status {
                    errors = 0;
                    failed_plain_status = false;
                }
                status
            }
            Reply::Transport { .. } => {
                failed_plain_status = true;
                last = Observed::Unreached;
                backoff(processes, deadline, &mut errors)?;
                continue;
            }
            Reply::Wait { .. } => {
                failed_plain_status = true;
                last = Observed::Busy;
                backoff(processes, deadline, &mut errors)?;
                continue;
            }
            other => return Err(terminal(other, None)),
        };
        let changed = previous.replace(observation(&status)) != Some(observation(&status));
        if changed {
            errors = 0;
        }
        match remove_step(&status, accepted_remove, registered_at_start) {
            RemoveStep::Done(removal) => return Ok(removal),
            RemoveStep::Wait => {
                last = pending_remove(&status);
                poll = next_poll(poll, changed);
                delay(processes, deadline, poll)?;
            }
            RemoveStep::Remove => {
                match signed_mutation(
                    MutationRequest {
                        client,
                        signer,
                        action: Action::Remove,
                        rid: &repository,
                        processes,
                        deadline,
                        rechallenges: &mut rechallenges,
                    },
                    || timeout_remove(rid, last),
                )? {
                    MutationAttempt::Acknowledged(_) => {
                        accepted_remove = true;
                        errors = 0;
                    }
                    MutationAttempt::Retry(reason) => {
                        failed_plain_status = false;
                        match reason {
                            RetryReason::Transport(_) => last = Observed::Unreached,
                            RetryReason::Busy => last = Observed::Busy,
                            RetryReason::RechallengeLimit => {}
                        }
                        backoff(processes, deadline, &mut errors)?;
                    }
                }
            }
        }
    }
}
