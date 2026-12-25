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
        flow::{self, AddStep, Announce, AnnounceError, Observed, RemoveStep, SeedRemoval},
        sign::{self, RequestSigner},
        transport::Client,
        wire::{Pending, Status},
    },
    report::{Error, ErrorCode},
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
        url: URL.into(),
    }
}

#[test]
fn add_steps_cover_every_row() {
    for (registered, pending, accepted, want) in [
        (false, Some(true), false, AddStep::Wait),
        (true, Some(false), false, AddStep::Wait),
        (false, Some(true), true, AddStep::Wait),
        (true, None, false, AddStep::Registered),
        (true, None, true, AddStep::Registered),
        (false, None, true, AddStep::Rejected),
        (false, None, false, AddStep::Add),
    ] {
        assert_eq!(flow::add_step(&status(registered, pending), accepted), want);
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
    response(200, registry::status_body(registered, pending, URL))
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

#[test]
fn a_lost_add_that_never_arrived_is_sent_once_more() {
    let mut gets = 0;
    let mut posts = 0;
    let mut puts = 0;
    let signer = sign::signer_nid(&TestSigner::new());
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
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
    let stub = StubRegistry::start(move |_| {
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
    let error = resumable(add(&client, &processes, &mut Recorder::new(), 10).unwrap_err());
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
    let error = failed(add(&client, &processes, &mut Recorder::new(), 4).unwrap_err());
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
        "GET" => {
            plain_gets += 1;
            plain(plain_gets >= 3, None)
        }
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            puts += 1;
            response(200, registry::added_body(RID, &signer, puts != 1))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 3).is_ok());
    assert_eq!(stub.count("PUT"), 2);
}

#[test]
fn a_proxy_error_page_is_retried_until_the_registry_answers() {
    let mut gets = 0;
    let stub = StubRegistry::start(move |_| {
        gets += 1;
        if gets < 3 {
            response(502, "<html>proxy restart</html>".into())
        } else {
            plain(true, None)
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(add(&client, &processes, &mut Recorder::new(), 6).is_ok());
    assert_eq!(stub.count("GET"), 3);
}

#[test]
fn hostile_or_malformed_bodies_never_confirm() {
    let duplicate =
        registry::status_body(true, None, URL).replace("\"url\":", "\"url\":1,\"url\":");
    let stub = StubRegistry::start(move |_| response(200, duplicate.clone()));
    let (client, _temp, processes) = fixture(&stub);
    let error = failed(add(&client, &processes, &mut Recorder::new(), 2).unwrap_err());
    assert_eq!(error.code, ErrorCode::ToolVerificationFailed);
    assert_eq!(stub.count("PUT"), 0);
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
        let error = failed(add(&client, &processes, &mut Recorder::new(), 2).unwrap_err());
        assert_eq!(error.code, code);
        assert_eq!(stub.count("PUT"), 1);
        assert_eq!(stub.count("GET"), 1);
    }
}

#[test]
fn add_polls_double_on_repeats_and_reset_on_change() {
    let mut gets = 0;
    let times = Arc::new(Mutex::new(Vec::new()));
    let observed = times.clone();
    let stub = StubRegistry::start(move |_| {
        observed.lock().unwrap().push(Instant::now());
        gets += 1;
        match gets {
            1 | 2 => plain(false, Some(true)),
            3 => response(
                200,
                registry::status_body(false, Some(true), URL)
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
    let error = flow::register(
        &client,
        || Ok(FailingSigner),
        RID,
        &mut Recorder::new(),
        &processes,
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    let error = failed(error);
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
fn a_retryable_code_this_client_does_not_know_is_waited_out() {
    let signer = sign::signer_nid(&TestSigner::new());
    let mut posts = 0;
    let mut added = false;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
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

fn lookup(client: &Client, processes: &Processes, seconds: u64) -> Result<Status, flow::Stop> {
    flow::lookup(
        client,
        RID,
        processes,
        Instant::now() + Duration::from_secs(seconds),
    )
}

/// The error a lookup stops with when the seed answers discovery with
/// `discovery`; nothing else may be requested.
fn stopped_by(discovery: impl FnMut(&Recorded) -> Script + Send + 'static) -> Error {
    let stub = StubRegistry::start(|request| panic!("unexpected request {}", request.target));
    stub.script_discovery(discovery);
    let (client, _temp, processes) = fixture(&stub);
    let error = failed(lookup(&client, &processes, 5).unwrap_err());
    assert_eq!(error.code, ErrorCode::IncompatibleSeed);
    assert!(stub.requests().is_empty());
    assert!(error.message.contains("127.0.0.1"), "{}", error.message);
    assert!(
        error.message.contains("weforge-registry-v1"),
        "{}",
        error.message
    );
    error
}

#[test]
fn the_seeds_contract_is_checked_once_per_run_before_its_first_request() {
    let stub = StubRegistry::start(|request| match request.method.as_str() {
        "GET" => plain(true, None),
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    lookup(&client, &processes, 5).unwrap();
    lookup(&client, &processes, 5).unwrap();
    let all = stub.all_requests();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].path(), "/registry");
    assert_eq!(stub.discoveries(), 1);
}

#[test]
fn a_seed_serving_a_newer_contract_advises_upgrading_weforge() {
    let error = stopped_by(|_| response(200, registry::discovery_body(&["weforge-registry-v2"])));
    assert!(
        error.message.contains("weforge-registry-v2"),
        "{}",
        error.message
    );
    assert!(
        error.recovery.contains("Upgrade weforge"),
        "{}",
        error.recovery
    );
}

#[test]
fn a_seed_serving_only_another_contract_has_not_been_upgraded() {
    for contracts in [
        &[] as &[&str],
        &["weforge-registry-v0"],
        &["another-contract"],
    ] {
        let error = stopped_by(move |_| response(200, registry::discovery_body(contracts)));
        assert!(
            error.recovery.contains("has not been upgraded"),
            "{contracts:?}: {}",
            error.recovery
        );
        assert!(!error.recovery.contains("Upgrade weforge"), "{contracts:?}");
    }
}

#[test]
fn a_seed_that_does_not_name_its_contracts_is_incompatible() {
    let oversized = format!(
        r#"{{"service":"registry","version":"0.1.0","commit":null,"contracts":["weforge-registry-v1"],"x":"{}"}}"#,
        "x".repeat(17 * 1024)
    );
    for (status, body) in [
        (404, "Not Found".to_owned()),
        (200, "{}".to_owned()),
        (200, "not JSON".to_owned()),
        (
            200,
            r#"{"service":"registry","version":"0","commit":null,"contracts":"weforge-registry-v1"}"#
                .to_owned(),
        ),
        (
            200,
            r#"{"service":"registry","version":"0","commit":null,"contracts":[1]}"#.to_owned(),
        ),
        (200, oversized),
    ] {
        let error = stopped_by(move |_| response(status, body.clone()));
        assert!(
            error
                .message
                .contains("does not say which registry contract it serves"),
            "{status}: {}",
            error.message
        );
    }
}

#[test]
fn an_unreachable_or_busy_seed_is_asked_again_until_it_answers() {
    let stub = StubRegistry::start(|request| match request.method.as_str() {
        "GET" => plain(true, None),
        _ => panic!("unexpected request"),
    });
    let mut asked = 0;
    stub.script_discovery(move |_| {
        asked += 1;
        match asked {
            1 => Script::Close,
            2 => response(503, registry::error_body("busy", true)),
            _ => response(200, registry::discovery_body(&["weforge-registry-v1"])),
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    assert!(lookup(&client, &processes, 15).is_ok());
    assert_eq!(stub.discoveries(), 3);
}

#[test]
fn a_seed_that_never_answers_the_check_stops_resumably_at_the_deadline() {
    let stub = StubRegistry::start(|request| panic!("unexpected request {}", request.target));
    stub.script_discovery(|_| Script::Close);
    let (client, _temp, processes) = fixture(&stub);
    match lookup(&client, &processes, 2) {
        Err(flow::Stop::Resumable(error)) => assert_eq!(error.code, ErrorCode::ToolFailed),
        other => panic!("{other:?}"),
    }
}

fn resumable(stop: flow::Stop) -> Error {
    match stop {
        flow::Stop::Resumable(error) => error,
        flow::Stop::Failed(error) => panic!("an unknown remote outcome is resumable: {error:?}"),
    }
}

fn status_has_no_query(stub: &StubRegistry) {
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
    status_has_no_query(&stub);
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
    status_has_no_query(&stub);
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

struct TracingAnnouncer {
    events: Arc<Mutex<Vec<&'static str>>>,
    calls: usize,
    interrupt: bool,
}

impl Announce for TracingAnnouncer {
    fn announce(&mut self, _: &Processes, _: Instant) -> Result<(), AnnounceError> {
        if self.interrupt {
            return Err(AnnounceError::Fatal(Error::interrupted()));
        }
        self.calls += 1;
        self.events.lock().unwrap().push("ANNOUNCE");
        Ok(())
    }
}

#[test]
fn an_uninvited_add_is_refused_without_announcing() {
    let signer = sign::signer_nid(&TestSigner::new());
    for refuse_at in ["POST", "PUT"] {
        let stub = StubRegistry::start(move |request| match request.method.as_str() {
            "GET" => plain(false, None),
            "POST" if refuse_at == "POST" => {
                response(403, registry::error_body("not-admitted", false))
            }
            "POST" => response(201, registry::challenge_body(1)),
            "PUT" => response(403, registry::error_body("not-admitted", false)),
            _ => panic!("unexpected request"),
        });
        let (client, _temp, processes) = fixture(&stub);
        let mut recorder = Recorder::new();
        let error = failed(register(&client, &processes, &mut recorder, 3).unwrap_err());
        assert_eq!(error.code, ErrorCode::PublicUnavailable, "{refuse_at}");
        assert_eq!(recorder.calls, 0, "{refuse_at}: nothing may be announced");
        assert!(
            error.message.contains("invited"),
            "{refuse_at}: {}",
            error.message
        );
        assert!(
            error.message.contains(&signer),
            "{refuse_at}: {}",
            error.message
        );
        assert!(
            error.message.contains(RID),
            "{refuse_at}: {}",
            error.message
        );
        assert!(
            !error.message.contains("needs its operator"),
            "{refuse_at}: {}",
            error.message
        );
        assert!(
            error.recovery.contains("This run did not seed or announce")
                && error.recovery.contains("machine"),
            "{refuse_at}: {}",
            error.recovery
        );
    }
}

#[test]
fn an_admitted_add_announces_only_after_the_registry_accepts_it() {
    let signer = sign::signer_nid(&TestSigner::new());
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = events.clone();
    let mut gets = 0;
    let stub = StubRegistry::start(move |request| {
        let method = match request.method.as_str() {
            "GET" => "GET",
            "POST" => "POST",
            "PUT" => "PUT",
            other => panic!("unexpected request {other}"),
        };
        observed.lock().unwrap().push(method);
        match method {
            "GET" => {
                gets += 1;
                match gets {
                    1 => plain(false, None),
                    2 => plain(false, Some(true)),
                    _ => plain(true, None),
                }
            }
            "POST" => response(201, registry::challenge_body(1)),
            "PUT" => response(200, registry::added_body(RID, &signer, true)),
            _ => unreachable!(),
        }
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut announcer = TracingAnnouncer {
        events: events.clone(),
        calls: 0,
        interrupt: false,
    };
    let registered = flow::register(
        &client,
        || Ok(TestSigner::new()),
        RID,
        &mut announcer,
        &processes,
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap();
    assert!(!registered.already);
    assert!(announcer.calls >= 1);
    let log = events.lock().unwrap();
    let put = log.iter().position(|e| *e == "PUT").unwrap();
    let announce = log.iter().position(|e| *e == "ANNOUNCE").unwrap();
    assert!(
        put < announce,
        "add must be admitted before announcing: {log:?}"
    );
}

#[test]
fn a_run_cut_off_between_add_and_announcement_resumes_and_announces() {
    let signer = sign::signer_nid(&TestSigner::new());
    let announced = Arc::new(AtomicUsize::new(0));
    let seen_announced = announced.clone();
    let mut added = false;
    let stub = StubRegistry::start(move |request| match request.method.as_str() {
        "GET" if !added => plain(false, None),
        "GET" if seen_announced.load(Ordering::SeqCst) == 0 => plain(false, Some(true)),
        "GET" => plain(true, None),
        "POST" => response(201, registry::challenge_body(1)),
        "PUT" => {
            added = true;
            response(200, registry::added_body(RID, &signer, true))
        }
        _ => panic!("unexpected request"),
    });
    let (client, _temp, processes) = fixture(&stub);
    let mut interrupted = TracingAnnouncer {
        events: Arc::new(Mutex::new(Vec::new())),
        calls: 0,
        interrupt: true,
    };
    let error = resumable(
        flow::register(
            &client,
            || Ok(TestSigner::new()),
            RID,
            &mut interrupted,
            &processes,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_err(),
    );
    assert_eq!(error.code, ErrorCode::Interrupted);
    assert_eq!(stub.count("PUT"), 1);
    assert_eq!(interrupted.calls, 0);

    let mut resumed = Recorder::new();
    resumed.signal = Some(announced.clone());
    let registered = register(&client, &processes, &mut resumed, 10).unwrap();
    assert!(!registered.already);
    assert_eq!(
        stub.count("PUT"),
        1,
        "resumed run must not send a second add"
    );
    assert!(resumed.calls >= 1);
}
