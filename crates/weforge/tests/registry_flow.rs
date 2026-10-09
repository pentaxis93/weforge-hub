#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use radicle::crypto::{Seed, SigningKey, signature::Signer as _};
use support::registry::{self, Recorded, Script, StubRegistry};
use weforge::{
    process::Processes,
    registry::{
        flow::{
            self, AddStep, Announce, AnnounceError, FinalCause, Observed, RemoveStep, SeedRemoval,
            TargetStep,
        },
        sign::{self, RequestSigner},
        transport::Client,
        wire::{Pending, Status, TargetResult, Verification},
    },
    report::{Error, ErrorCode},
    state::SeedTarget,
};

const RID: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
const URL: &str = "https://seed.example/nodes/seed/repository";
/// A signer other than the test signer.
const OTHER_NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

fn status(registered: bool, pending: Option<bool>) -> Status {
    Status {
        registered,
        added_at: registered.then(|| "now".into()),
        pending: pending.map(|unverified| Pending {
            requested_at: "now".into(),
            unverified,
        }),
        seeding: None,
        delegates: vec![],
        target: None,
        url: URL.into(),
    }
}

#[test]
fn add_steps_cover_every_row() {
    for (registered, pending, accepted, want) in [
        (false, Some(true), false, AddStep::Wait),
        (true, Some(false), false, AddStep::Wait),
        (false, Some(true), true, AddStep::Wait),
        (true, None, false, AddStep::TargetStatus),
        (true, None, true, AddStep::TargetStatus),
        (false, None, true, AddStep::Rejected),
        (false, None, false, AddStep::Add),
    ] {
        assert_eq!(flow::add_step(&status(registered, pending), accepted), want);
    }
}

#[test]
fn target_steps_cover_every_predicate_code() {
    use registry_api::ErrorCode::*;
    use registry_api::ReceivedCode;
    assert_eq!(
        flow::target_step(&TargetResult {
            verification: Verification::Verified,
            error_code: None
        }),
        TargetStep::Complete
    );
    for (code, want) in [
        (ContentUnavailable, TargetStep::Retry),
        (Timeout, TargetStep::Retry),
        (IdentityInspectionFailed, TargetStep::Retry),
        (GitCommandFailed, TargetStep::Retry),
        (OperationFailed, TargetStep::Retry),
        (
            TargetNotInBranch,
            TargetStep::Final(FinalCause::HistoryRewritten),
        ),
        (NotPublic, TargetStep::Final(FinalCause::NotThisRepository)),
        (
            IdentityMismatch,
            TargetStep::Final(FinalCause::NotThisRepository),
        ),
        (
            ContentInvalid,
            TargetStep::Final(FinalCause::SeedCopyUnusable),
        ),
        (
            UnsupportedExternalObjects,
            TargetStep::Final(FinalCause::SeedCopyUnusable),
        ),
        (
            UnsafeStorage,
            TargetStep::Final(FinalCause::SeedCopyUnusable),
        ),
    ] {
        assert_eq!(
            flow::target_step(&TargetResult {
                verification: Verification::Failed,
                error_code: Some(ReceivedCode::Known(code))
            }),
            want
        );
    }
    for code in [
        ReceivedCode::Known(NotDelegate),
        ReceivedCode::Unknown("content-moved".into()),
    ] {
        assert_eq!(
            flow::target_step(&TargetResult {
                verification: Verification::Failed,
                error_code: Some(code)
            }),
            TargetStep::Retry
        );
    }
}

#[test]
fn remove_steps_cover_every_row() {
    for (registered, pending, accepted, at_start, want) in [
        (true, None, false, false, RemoveStep::Remove),
        (true, Some(true), false, true, RemoveStep::Wait),
        (false, Some(false), false, true, RemoveStep::Wait),
        (
            false,
            None,
            true,
            false,
            RemoveStep::Done(SeedRemoval::Removed),
        ),
        (
            false,
            None,
            false,
            true,
            RemoveStep::Done(SeedRemoval::Removed),
        ),
        (
            false,
            None,
            false,
            false,
            RemoveStep::Done(SeedRemoval::NotRegistered),
        ),
    ] {
        assert_eq!(
            flow::remove_step(&status(registered, pending), accepted, at_start),
            want
        );
    }
}

#[test]
fn polling_doubles_to_five_seconds_and_resets_on_change() {
    let mut delay = flow::POLL_START;
    for want in [2, 4, 5, 5] {
        delay = flow::next_poll(delay, false);
        assert_eq!(delay, Duration::from_secs(want));
    }
    assert_eq!(flow::next_poll(delay, true), Duration::from_secs(1));
}

#[test]
fn error_backoff_doubles_to_eight_seconds_with_bounded_jitter() {
    for (attempt, jitter, millis) in [
        (0, -0.2, 800),
        (0, 0.0, 1000),
        (0, 0.2, 1200),
        (3, 0.0, 8000),
        (40, 0.0, 8000),
        (0, 0.9, 1200),
    ] {
        assert_eq!(
            flow::error_backoff(attempt, jitter),
            Duration::from_millis(millis)
        );
    }
}

#[test]
fn waits_never_pass_the_deadline() {
    let now = Instant::now();
    let deadline = now + Duration::from_secs(2);
    assert_eq!(
        flow::wait_until(now, deadline, Duration::from_secs(5)),
        deadline
    );
    assert_eq!(
        flow::wait_until(now, deadline, Duration::from_secs(1)),
        now + Duration::from_secs(1)
    );
}

#[test]
fn announcing_is_due_every_ten_seconds() {
    let now = Instant::now();
    assert!(flow::announce_due(now, None));
    assert!(!flow::announce_due(now + Duration::from_secs(9), Some(now)));
    assert!(flow::announce_due(now + Duration::from_secs(10), Some(now)));
}

#[test]
fn observations_describe_the_last_state() {
    for (observed, want) in [
        (Observed::Unreached, "the seed could not be reached"),
        (Observed::Busy, "the seed was busy"),
        (
            Observed::NotFetched,
            "the seed has not fetched the repository yet",
        ),
        (
            Observed::Processing,
            "the seed is still processing earlier requests",
        ),
        (
            Observed::MissingContent,
            "the seed holds the repository but not yet the initial commit",
        ),
        (
            Observed::Deleting,
            "the seed has not finished deleting its copy",
        ),
    ] {
        assert_eq!(observed.describe(), want);
    }
}

struct TestSigner(SigningKey);
impl TestSigner {
    fn new() -> Self {
        Self(SigningKey::from_seed(Seed::new([7; 32])))
    }
}
impl RequestSigner for TestSigner {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.0.to_keypair_bytes()[32..].try_into().unwrap()
    }
    fn sign_before(&self, message: &[u8], _: Instant) -> Result<[u8; 64], Error> {
        Ok(self.0.try_sign(message).unwrap().to_bytes())
    }
}
struct Recorder {
    calls: usize,
    retry_once: bool,
    signal: Option<Arc<AtomicUsize>>,
}
impl Recorder {
    fn new() -> Self {
        Self {
            calls: 0,
            retry_once: false,
            signal: None,
        }
    }
}
impl Announce for Recorder {
    fn announce(&mut self, _: &Processes, _: Instant) -> Result<(), AnnounceError> {
        self.calls += 1;
        if let Some(signal) = &self.signal {
            signal.fetch_add(1, Ordering::SeqCst);
        }
        if std::mem::take(&mut self.retry_once) {
            Err(AnnounceError::Retryable(Error::new(
                ErrorCode::NodeUnavailable,
                "retry",
            )))
        } else {
            Ok(())
        }
    }
}
fn target() -> SeedTarget {
    SeedTarget {
        rid: RID.into(),
        creator_nid: "z6MkCreator".into(),
        branch: "refs/heads/main+new".into(),
        initial_commit: "abc123".into(),
    }
}
fn fixture(stub: &StubRegistry) -> (Client, tempfile::TempDir, Processes) {
    let temp = tempfile::Builder::new()
        .prefix("wf-flow-")
        .tempdir_in("/tmp")
        .unwrap();
    let processes = Processes::new(temp.path());
    (Client::new(&stub.config()).unwrap(), temp, processes)
}
fn response(status: u16, body: String) -> Script {
    Script::Respond { status, body }
}
fn plain(registered: bool, pending: Option<bool>) -> Script {
    response(200, registry::status_body(registered, pending, None, URL))
}
fn verified() -> Script {
    response(
        200,
        registry::status_body(true, None, Some(("verified", None)), URL),
    )
}
fn issued_challenge(request: &Recorded) -> String {
    let auth = request.header("Authorization").unwrap();
    assert!(auth.starts_with("WeForge-SSHSIG challenge=\""));
    assert!(auth.contains("\", signature=\""));
    assert!(auth.ends_with('"'));
    auth.split("challenge=\"").nth(1).unwrap()[..64].to_owned()
}
fn add(
    client: &Client,
    processes: &Processes,
    recorder: &mut Recorder,
    seconds: u64,
) -> Result<flow::Confirmed, Error> {
    flow::confirm_add(
        client,
        &TestSigner::new(),
        &target(),
        recorder,
        processes,
        Instant::now() + Duration::from_secs(seconds),
    )
}

#[test]
fn a_registered_verified_repository_confirms_without_an_add() {
    let stub = StubRegistry::start(|request| {
        if request.query().is_some() {
            verified()
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut recorder = Recorder::new();
    assert_eq!(add(&client, &processes, &mut recorder, 3).unwrap().url, URL);
    assert_eq!(stub.count("POST"), 0);
    assert_eq!(stub.count("PUT"), 0);
    assert_eq!(recorder.calls, 0);
}

#[test]
fn an_unregistered_target_status_is_dispatched_to_add_without_another_plain_status() {
    let signer = sign::signer_nid(&TestSigner::new());
    let mut added = false;
    let mut target_gets = 0;
    let mut plain_gets = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => {
            target_gets += 1;
            if target_gets == 1 {
                response(
                    200,
                    registry::status_body(
                        false,
                        None,
                        Some(("failed", Some("content-unavailable"))),
                        URL,
                    ),
                )
            } else {
                verified()
            }
        }
        "GET" => {
            plain_gets += 1;
            if plain_gets == 1 || added {
                plain(true, None)
            } else {
                plain(false, None)
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            added = true;
            response(200, registry::added_body(RID, &signer, true))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 3).is_ok());
    let requests = stub.requests();
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["GET", "GET", "POST", "PUT", "GET", "GET"]
    );
    assert_eq!(stub.count("PUT"), 1);
}

#[test]
fn an_added_false_reply_still_requires_a_verified_target() {
    let signer = sign::signer_nid(&TestSigner::new());
    let mut added = false;
    let mut targets = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => {
            targets += 1;
            if targets == 1 {
                response(
                    200,
                    registry::status_body(
                        true,
                        None,
                        Some(("failed", Some("content-unavailable"))),
                        URL,
                    ),
                )
            } else {
                verified()
            }
        }
        "GET" => {
            if added {
                plain(true, None)
            } else {
                plain(false, None)
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            added = true;
            response(200, registry::added_body(RID, &signer, false))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut recorder = Recorder::new();
    assert_eq!(add(&client, &processes, &mut recorder, 8).unwrap().url, URL);
    assert_eq!(stub.count("PUT"), 1);
    assert_eq!(
        stub.requests()
            .iter()
            .filter(|r| r.query().is_some())
            .count(),
        2
    );
    assert!(recorder.calls >= 1);
}

#[test]
fn an_unregistered_repository_is_announced_then_added_once_then_verified() {
    let mut gets = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let announced = Arc::new(AtomicUsize::new(0));
    let before_put = announced.clone();
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => verified(),
        "GET" => {
            gets += 1;
            match gets {
                1 => plain(false, None),
                2 | 3 => plain(false, Some(true)),
                _ => plain(true, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            assert!(
                before_put.load(Ordering::SeqCst) >= 1,
                "add preceded announcement"
            );
            response(200, registry::added_body(RID, &signer, true))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut recorder = Recorder::new();
    recorder.signal = Some(announced);
    assert_eq!(add(&client, &processes, &mut recorder, 5).unwrap().url, URL);
    assert_eq!(stub.count("PUT"), 1);
    assert!(recorder.calls >= 1);
    let requests = stub.requests();
    let put = requests.iter().find(|r| r.method == "PUT").unwrap();
    assert_eq!(issued_challenge(put), "01".repeat(32));
    let target_get = requests.iter().find(|r| r.query().is_some()).unwrap();
    assert_eq!(
        target_get.query(),
        Some("creator_nid=z6MkCreator&branch=refs%2Fheads%2Fmain%2Bnew&initial_commit=abc123")
    );
}

#[test]
fn a_lost_add_response_leads_to_status_before_any_second_add() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => verified(),
        "GET" => {
            gets += 1;
            match gets {
                1 => plain(false, None),
                2 => plain(false, Some(true)),
                _ => plain(true, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => Script::Close,
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 5).is_ok());
    assert_eq!(stub.count("PUT"), 1);
}

#[test]
fn a_lost_add_that_never_arrived_is_sent_once_more() {
    let mut gets = 0;
    let mut posts = 0;
    let mut puts = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => verified(),
        "GET" => {
            gets += 1;
            if gets < 3 {
                plain(false, None)
            } else {
                plain(true, None)
            }
        }
        "POST" => {
            posts += 1;
            response(201, registry::challenge_body(posts))
        }
        "PUT" => {
            puts += 1;
            if puts == 1 {
                Script::Close
            } else {
                response(200, registry::added_body(RID, &signer, true))
            }
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 6).is_ok());
    let puts: Vec<_> = stub
        .requests()
        .into_iter()
        .filter(|r| r.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 2);
    assert_ne!(issued_challenge(&puts[0]), issued_challenge(&puts[1]));
}

#[test]
fn invalid_challenge_is_resigned_with_a_new_challenge() {
    let mut posts = 0;
    let mut puts = 0;
    let mut gets = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => verified(),
        "GET" => {
            gets += 1;
            if gets == 1 {
                plain(false, None)
            } else {
                plain(true, None)
            }
        }
        "POST" => {
            posts += 1;
            response(201, registry::challenge_body(posts))
        }
        "PUT" => {
            puts += 1;
            if puts == 1 {
                response(401, registry::error_body("invalid-challenge", true))
            } else {
                response(200, registry::added_body(RID, &signer, true))
            }
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 3).is_ok());
    let requests = stub.requests();
    assert_eq!(stub.count("POST"), 2);
    assert_eq!(stub.count("PUT"), 2);
    let puts: Vec<_> = requests.iter().filter(|r| r.method == "PUT").collect();
    assert_ne!(issued_challenge(puts[0]), issued_challenge(puts[1]));
}

#[test]
fn unverified_add_waits_for_the_other_signers_add() {
    let mut gets = 0;
    let mut puts = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => verified(),
        "GET" => {
            gets += 1;
            match gets {
                1 | 3 => plain(false, None),
                2 => plain(false, Some(true)),
                _ => plain(true, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            puts += 1;
            if puts == 1 {
                response(409, registry::error_body("unverified-add", true))
            } else {
                response(200, registry::added_body(RID, &signer, true))
            }
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 6).is_ok());
    assert_eq!(stub.count("PUT"), 2);
}

#[test]
fn busy_is_waited_out() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| {
        if request.query().is_some() {
            return verified();
        }
        gets += 1;
        if gets == 1 {
            response(503, registry::error_body("busy", true))
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 3).is_ok());
}

fn assert_escalating_attempts(attempts: &[Instant]) {
    assert!(attempts.len() >= 4, "only {} attempts", attempts.len());
    for (gap, minimum) in attempts.windows(2).take(3).zip([0.75, 1.5, 3.0]) {
        assert!(
            gap[1].duration_since(gap[0]).as_secs_f64() >= minimum,
            "retry gaps did not grow: {attempts:?}"
        );
    }
}

#[test]
fn repeated_busy_target_status_escalates_backoff() {
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let observed = attempts.clone();
    let stub = StubRegistry::start(move |request| {
        if request.query().is_some() {
            observed.lock().unwrap().push(Instant::now());
            response(503, registry::error_body("busy", true))
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = add(&client, &processes, &mut Recorder::new(), 10).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert_escalating_attempts(&attempts.lock().unwrap());
}

#[test]
fn repeated_busy_put_escalates_backoff() {
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let observed = attempts.clone();
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => plain(false, None),
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            observed.lock().unwrap().push(Instant::now());
            response(503, registry::error_body("busy", true))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = add(&client, &processes, &mut Recorder::new(), 10).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert_escalating_attempts(&attempts.lock().unwrap());
}

#[test]
fn a_rejected_add_is_final_only_after_an_accepted_add() {
    let mut gets = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => {
            gets += 1;
            if gets == 2 {
                plain(false, Some(true))
            } else {
                plain(false, None)
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => response(200, registry::added_body(RID, &signer, true)),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = add(&client, &processes, &mut Recorder::new(), 4).unwrap_err();
    assert_eq!(error.code, ErrorCode::PublicUnavailable);
    assert!(error.message.contains("delegate"));
    assert!(error.message.contains("public"));
    assert_eq!(stub.count("PUT"), 1);
}

#[test]
fn added_false_then_removed_by_another_delegate_gets_one_more_add() {
    let signer = sign::signer_nid(&TestSigner::new());
    let mut plain_gets = 0;
    let mut puts = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => response(
            200,
            registry::status_body(
                false,
                None,
                Some(("failed", Some("content-unavailable"))),
                URL,
            ),
        ),
        "GET" => {
            plain_gets += 1;
            plain(plain_gets == 2, None)
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            puts += 1;
            response(200, registry::added_body(RID, &signer, puts != 1))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = add(&client, &processes, &mut Recorder::new(), 3).unwrap_err();
    assert_eq!(error.code, ErrorCode::PublicUnavailable);
    assert_eq!(stub.count("PUT"), 2);
}

#[test]
fn each_final_predicate_code_ends_confirmation() {
    for code in [
        "target-not-in-branch",
        "not-public",
        "identity-mismatch",
        "content-invalid",
        "unsupported-external-objects",
        "unsafe-storage",
    ] {
        let stub = StubRegistry::start(move |request| {
            if request.query().is_some() {
                response(
                    200,
                    registry::status_body(true, None, Some(("failed", Some(code))), URL),
                )
            } else {
                plain(true, None)
            }
        });
        let (client, _temp, processes) = fixture(&stub);
        let error = add(&client, &processes, &mut Recorder::new(), 2).unwrap_err();
        assert_eq!(error.code, ErrorCode::PublicUnavailable, "{code}");
        assert!(error.message.contains(if code == "target-not-in-branch" {
            "abc123"
        } else {
            code
        }));
    }
}

#[test]
fn missing_content_is_retried_until_verified() {
    let mut targets = 0;
    let stub = StubRegistry::start(move |request| {
        if request.query().is_some() {
            targets += 1;
            if targets == 1 {
                response(
                    200,
                    registry::status_body(
                        true,
                        None,
                        Some(("failed", Some("content-unavailable"))),
                        URL,
                    ),
                )
            } else {
                verified()
            }
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut recorder = Recorder::new();
    assert!(add(&client, &processes, &mut recorder, 8).is_ok());
    assert!(recorder.calls >= 1);
    assert_eq!(
        stub.requests()
            .iter()
            .filter(|r| r.query().is_some())
            .count(),
        2
    );
}

#[test]
fn a_proxy_error_page_is_retried_until_the_registry_answers() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| {
        if request.query().is_some() {
            return verified();
        }
        gets += 1;
        if gets < 3 {
            response(502, "<html>proxy restart</html>".into())
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 6).is_ok());
    assert_eq!(stub.count("GET"), 4);
}

#[test]
fn hostile_or_malformed_bodies_never_confirm() {
    for body in [
        registry::status_body(true, None, None, URL).replace("\"url\":", "\"extra\":1,\"url\":"),
        registry::status_body(true, None, Some(("verified", None)), URL),
        registry::status_body(true, None, Some(("verified", Some("content-invalid"))), URL),
    ] {
        let stub = StubRegistry::start(move |_| response(200, body.clone()));
        let (client, _temp, processes) = fixture(&stub);
        let error = add(&client, &processes, &mut Recorder::new(), 2).unwrap_err();
        assert_eq!(error.code, ErrorCode::ToolVerificationFailed);
        assert_eq!(stub.count("PUT"), 0);
    }
    for (status, body, code) in [
        (
            200,
            registry::added_body(RID, OTHER_NID, true),
            ErrorCode::ToolVerificationFailed,
        ),
        (
            401,
            registry::error_body("bad-signature", false),
            ErrorCode::PublicUnavailable,
        ),
    ] {
        let body = body.clone();
        let stub = StubRegistry::start(move |request| match request.method.as_str() {
            "GET" => plain(false, None),
            "POST" => response(201, registry::challenge_body(1)),
            "PUT" => response(status, body.clone()),
            _ => panic!("unexpected"),
        });
        let (client, _temp, processes) = fixture(&stub);
        let error = add(&client, &processes, &mut Recorder::new(), 2).unwrap_err();
        assert_eq!(error.code, code);
        assert_eq!(stub.count("PUT"), 1);
        assert_eq!(stub.count("GET"), 1);
    }
    let stub = StubRegistry::start(|request| {
        if request.query().is_some() {
            response(
                200,
                registry::status_body(true, None, Some(("verified", Some("content-invalid"))), URL),
            )
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = add(&client, &processes, &mut Recorder::new(), 2).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolVerificationFailed);
    assert_eq!(stub.count("PUT"), 0);
}

#[test]
fn a_target_timeout_reports_the_last_registered_observation() {
    let stub = StubRegistry::start(|request| {
        if request.query().is_some() {
            Script::Hang(Duration::from_secs(1))
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = flow::confirm_add(
        &client,
        &TestSigner::new(),
        &target(),
        &mut Recorder::new(),
        &processes,
        Instant::now() + Duration::from_millis(300),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(
        error
            .message
            .contains("holds the repository but not yet the initial commit"),
        "{}",
        error.message
    );
}

#[test]
fn the_deadline_reports_the_last_observation() {
    let stub = StubRegistry::start(|_| plain(false, Some(true)));
    let (client, _temp, processes) = fixture(&stub);
    let error = flow::confirm_add(
        &client,
        &TestSigner::new(),
        &target(),
        &mut Recorder::new(),
        &processes,
        Instant::now() + Duration::from_millis(1500),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(error.message.contains("has not fetched the repository yet"));
}

#[test]
fn add_polls_double_on_repeats_and_reset_on_change() {
    let mut gets = 0;
    let times = Arc::new(Mutex::new(Vec::new()));
    let observed = times.clone();
    let stub = StubRegistry::start(move |request| {
        if request.query().is_some() {
            return verified();
        }
        observed.lock().unwrap().push(Instant::now());
        gets += 1;
        match gets {
            1 | 2 => plain(false, Some(true)),
            3 => response(
                200,
                registry::status_body(false, Some(true), None, URL)
                    .replace("2026-09-26T00:00:00Z", "2026-09-26T00:00:01Z"),
            ),
            _ => plain(true, None),
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 7).is_ok());
    assert_poll_intervals(&times.lock().unwrap());
}

fn assert_poll_intervals(times: &[Instant]) {
    assert_eq!(times.len(), 4);
    let gaps: Vec<_> = times
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]))
        .collect();
    assert!(
        gaps[0] >= Duration::from_millis(800) && gaps[0] < Duration::from_millis(1900),
        "first gap: {:?}",
        gaps[0]
    );
    assert!(
        gaps[1] >= Duration::from_millis(1700) && gaps[1] <= Duration::from_millis(3200),
        "unchanged gap: {:?}",
        gaps[1]
    );
    assert!(
        gaps[2] >= Duration::from_millis(800) && gaps[2] < Duration::from_millis(1900),
        "changed gap: {:?}",
        gaps[2]
    );
}

#[test]
fn removal_polls_double_on_repeats_and_reset_on_change() {
    let mut gets = 0;
    let times = Arc::new(Mutex::new(Vec::new()));
    let observed = times.clone();
    let stub = StubRegistry::start(move |_| {
        observed.lock().unwrap().push(Instant::now());
        gets += 1;
        match gets {
            1 | 2 => plain(true, Some(false)),
            3 => plain(false, Some(false)),
            _ => plain(false, None),
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert_eq!(
        flow::remove(
            &client,
            &TestSigner::new(),
            RID,
            true,
            &processes,
            Instant::now() + Duration::from_secs(7)
        )
        .unwrap(),
        SeedRemoval::Removed
    );
    assert_poll_intervals(&times.lock().unwrap());
    assert_eq!(stub.count("DELETE"), 0);
}

#[test]
fn an_unreachable_registry_times_out_as_unreached() {
    let stub = StubRegistry::start(|_| Script::Close);
    let (client, _temp, processes) = fixture(&stub);
    let error = flow::confirm_add(
        &client,
        &TestSigner::new(),
        &target(),
        &mut Recorder::new(),
        &processes,
        Instant::now() + Duration::from_millis(300),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(error.message.contains("could not be reached"));
}

struct FailingSigner;
impl RequestSigner for FailingSigner {
    fn public_key_bytes(&self) -> [u8; 32] {
        TestSigner::new().public_key_bytes()
    }
    fn sign_before(&self, _: &[u8], _: Instant) -> Result<[u8; 64], Error> {
        Err(Error::new(ErrorCode::CredentialRequired, "locked"))
    }
}
#[test]
fn a_signer_failure_is_not_retried() {
    let stub = StubRegistry::start(|request| {
        if request.method == "GET" {
            plain(false, None)
        } else {
            response(201, registry::challenge_body(1))
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = flow::confirm_add(
        &client,
        &FailingSigner,
        &target(),
        &mut Recorder::new(),
        &processes,
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::CredentialRequired);
    assert_eq!(stub.count("POST"), 1);
    assert_eq!(stub.count("PUT"), 0);
}

#[test]
fn removal_removes_a_registered_repository_and_waits_until_deleted() {
    let mut gets = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => {
            gets += 1;
            match gets {
                1 => plain(true, None),
                2 => plain(false, Some(false)),
                _ => plain(false, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "DELETE" => response(200, registry::removed_body(RID, &signer, true)),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert_eq!(
        flow::remove(
            &client,
            &TestSigner::new(),
            RID,
            true,
            &processes,
            Instant::now() + Duration::from_secs(4)
        )
        .unwrap(),
        SeedRemoval::Removed
    );
    assert_eq!(stub.count("DELETE"), 1);
}

#[test]
fn removal_of_an_unregistered_repository_is_not_registered() {
    let stub = StubRegistry::start(|_| plain(false, None));
    let (client, _temp, processes) = fixture(&stub);
    assert_eq!(
        flow::remove(
            &client,
            &TestSigner::new(),
            RID,
            false,
            &processes,
            Instant::now() + Duration::from_secs(2)
        )
        .unwrap(),
        SeedRemoval::NotRegistered
    );
    assert_eq!(stub.count("POST"), 0);
    assert_eq!(stub.count("DELETE"), 0);
}

#[test]
fn removal_waits_while_work_is_pending() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |_| {
        gets += 1;
        if gets == 1 {
            plain(false, Some(false))
        } else {
            plain(false, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert_eq!(
        flow::remove(
            &client,
            &TestSigner::new(),
            RID,
            true,
            &processes,
            Instant::now() + Duration::from_secs(3)
        )
        .unwrap(),
        SeedRemoval::Removed
    );
    assert_eq!(stub.count("DELETE"), 0);
}

#[test]
fn a_non_delegate_removal_names_the_key() {
    let stub = StubRegistry::start(|request| match request.method.as_str() {
        "GET" => plain(true, None),
        "POST" => response(201, registry::challenge_body(1)),
        "DELETE" => response(403, registry::error_body("not-delegate", false)),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = flow::remove(
        &client,
        &TestSigner::new(),
        RID,
        true,
        &processes,
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::PublicUnavailable);
    assert!(
        error
            .message
            .contains(&sign::signer_nid(&TestSigner::new()))
    );
}

#[test]
fn lookup_retries_transport_until_the_deadline() {
    let stub = StubRegistry::start(|_| Script::Close);
    let (client, _temp, processes) = fixture(&stub);
    let error = flow::lookup(
        &client,
        RID,
        &processes,
        Instant::now() + Duration::from_millis(300),
    )
    .unwrap_err()
    .into_error();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(error.message.contains(RID));
    assert!(error.message.contains("could not be reached"));
}

#[test]
fn a_non_canonical_repository_id_is_refused_before_any_request() {
    let stub = StubRegistry::start(|_| panic!("nothing may be sent"));
    let (client, _temp, processes) = fixture(&stub);
    for rid in [RID.trim_start_matches("rad:"), "rad:not-a-rid"] {
        let deadline = Instant::now() + Duration::from_secs(2);
        let error = flow::lookup(&client, rid, &processes, deadline)
            .unwrap_err()
            .into_error();
        assert_eq!(error.code, ErrorCode::InvalidInput, "{rid}");
        let error =
            flow::remove(&client, &TestSigner::new(), rid, true, &processes, deadline).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidInput, "{rid}");
    }
    assert!(stub.requests().is_empty());
}

#[test]
fn an_unknown_target_code_never_confirms() {
    let stub = StubRegistry::start(|request| {
        if request.query().is_some() {
            response(
                200,
                registry::status_body(true, None, Some(("failed", Some("content-moved"))), URL),
            )
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = add(&client, &processes, &mut Recorder::new(), 2).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(
        error
            .message
            .contains("holds the repository but not yet the initial commit"),
        "{}",
        error.message
    );
    assert_eq!(stub.count("PUT"), 0);
}

#[test]
fn a_retryable_code_this_client_does_not_know_is_waited_out() {
    let signer = sign::signer_nid(&TestSigner::new());
    let mut posts = 0;
    let mut added = false;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if request.query().is_some() => verified(),
        "GET" => plain(added, None),
        "POST" => {
            posts += 1;
            if posts == 1 {
                response(503, registry::error_body("rate-limited", true))
            } else {
                response(201, registry::challenge_body(1))
            }
        }
        "PUT" => {
            added = true;
            response(200, registry::added_body(RID, &signer, true))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert_eq!(
        add(&client, &processes, &mut Recorder::new(), 8)
            .unwrap()
            .url,
        URL
    );
    assert_eq!(stub.count("POST"), 2);
    assert_eq!(stub.count("PUT"), 1);
}

fn register(
    client: &Client,
    processes: &Processes,
    recorder: &mut Recorder,
    seconds: u64,
) -> Result<flow::Registered, flow::Stop> {
    flow::register(
        client,
        || Ok(TestSigner::new()),
        RID,
        recorder,
        processes,
        Instant::now() + Duration::from_secs(seconds),
    )
}

fn failed(stop: flow::Stop) -> Error {
    match stop {
        flow::Stop::Failed(error) => error,
        flow::Stop::Resumable(error) => panic!("a terminal failure is not resumable: {error:?}"),
    }
}

fn resumable(stop: flow::Stop) -> Error {
    match stop {
        flow::Stop::Resumable(error) => error,
        flow::Stop::Failed(error) => panic!("an unknown remote outcome is resumable: {error:?}"),
    }
}

fn no_target_query(stub: &StubRegistry) {
    assert!(
        stub.requests().iter().all(|r| r.query().is_none()),
        "{:?}",
        stub.requests()
    );
}

#[test]
fn a_registered_repository_is_already_registered_without_an_add() {
    let stub = StubRegistry::start(|_| plain(true, None));
    let (client, _temp, processes) = fixture(&stub);
    let mut recorder = Recorder::new();
    let registered = register(&client, &processes, &mut recorder, 3).unwrap();
    assert_eq!(registered.url, URL);
    assert!(registered.already);
    assert_eq!(
        (stub.count("POST"), stub.count("PUT"), recorder.calls),
        (0, 0, 0)
    );
    no_target_query(&stub);
}

#[test]
fn an_unregistered_repository_is_announced_added_once_and_registered() {
    let signer = sign::signer_nid(&TestSigner::new());
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => {
            gets += 1;
            match gets {
                1 => plain(false, None),
                2 | 3 => plain(false, Some(true)),
                _ => plain(true, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => response(200, registry::added_body(RID, &signer, true)),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut recorder = Recorder::new();
    let registered = register(&client, &processes, &mut recorder, 10).unwrap();
    assert!(!registered.already);
    assert_eq!(stub.count("PUT"), 1);
    assert!(recorder.calls >= 1);
    no_target_query(&stub);
}

#[test]
fn a_pending_registration_is_waited_out_without_an_add() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => {
            gets += 1;
            if gets == 1 {
                plain(false, Some(true))
            } else {
                plain(true, None)
            }
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let registered = register(&client, &processes, &mut Recorder::new(), 10).unwrap();
    assert!(!registered.already);
    assert_eq!(stub.count("PUT"), 0);
}

#[test]
fn a_lost_registration_response_reads_status_before_any_second_add() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => {
            gets += 1;
            match gets {
                1 => plain(false, None),
                2 => plain(false, Some(true)),
                _ => plain(true, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => Script::Close,
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(register(&client, &processes, &mut Recorder::new(), 10).is_ok());
    assert_eq!(stub.count("PUT"), 1);
}

#[test]
fn a_registration_the_seed_did_not_keep_is_public_unavailable() {
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" => plain(false, None),
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => response(200, registry::added_body(RID, &signer, true)),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = failed(register(&client, &processes, &mut Recorder::new(), 10).unwrap_err());
    assert_eq!(error.code, ErrorCode::PublicUnavailable);
    assert!(
        error.message.contains("did not keep it"),
        "{}",
        error.message
    );
}

#[test]
fn a_registration_timeout_names_the_repository_and_the_last_observation() {
    let stub = StubRegistry::start(|_| plain(false, Some(true)));
    let (client, _temp, processes) = fixture(&stub);
    let error = resumable(register(&client, &processes, &mut Recorder::new(), 2).unwrap_err());
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(error.message.contains(RID), "{}", error.message);
    assert!(
        error.message.contains(Observed::NotFetched.describe()),
        "{}",
        error.message
    );
}

#[test]
fn a_challenge_timeout_names_the_last_successful_status_observation() {
    let stub = StubRegistry::start(|request| match request.method.as_str() {
        "GET" => plain(false, None),
        "POST" => Script::Hang(Duration::from_secs(1)),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let error = resumable(
        flow::register(
            &client,
            || Ok(TestSigner::new()),
            RID,
            &mut Recorder::new(),
            &processes,
            Instant::now() + Duration::from_millis(300),
        )
        .unwrap_err(),
    );
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(
        error.message.contains(Observed::NotFetched.describe()),
        "{}",
        error.message
    );
    assert_eq!(stub.count("GET"), 1);
    assert_eq!(stub.count("POST"), 1);
}

#[test]
fn an_unreachable_registry_until_the_deadline_is_a_resumable_stop() {
    let stub = StubRegistry::start(|_| Script::Close);
    let (client, _temp, processes) = fixture(&stub);
    let error = resumable(register(&client, &processes, &mut Recorder::new(), 2).unwrap_err());
    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert!(
        error.message.contains(Observed::Unreached.describe()),
        "{}",
        error.message
    );
}

#[test]
fn a_cancelled_registration_is_a_resumable_stop() {
    let stub = StubRegistry::start(|_| plain(false, Some(true)));
    let (client, _temp, processes) = fixture(&stub);
    processes.stop.request();
    let error = resumable(register(&client, &processes, &mut Recorder::new(), 10).unwrap_err());
    assert_eq!(error.code, ErrorCode::Interrupted);
}

#[test]
fn a_lookup_unanswered_at_the_deadline_is_a_resumable_stop() {
    let stub = StubRegistry::start(|_| Script::Close);
    let (client, _temp, processes) = fixture(&stub);
    let error = resumable(
        flow::lookup(
            &client,
            RID,
            &processes,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap_err(),
    );
    assert_eq!(error.code, ErrorCode::ToolFailed);
    let stub = StubRegistry::start(|_| plain(true, None));
    let (client, _temp, processes) = fixture(&stub);
    assert!(
        flow::lookup(
            &client,
            RID,
            &processes,
            Instant::now() + Duration::from_secs(2)
        )
        .unwrap()
        .registered
    );
}

#[test]
fn the_signer_is_made_only_when_an_add_is_sent() {
    let stub = StubRegistry::start(|_| plain(true, None));
    let (client, _temp, processes) = fixture(&stub);
    let registered = flow::register(
        &client,
        || -> Result<TestSigner, Error> { panic!("a registered repository needs no signature") },
        RID,
        &mut Recorder::new(),
        &processes,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert!(registered.already);
}
