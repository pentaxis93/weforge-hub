#![allow(clippy::unwrap_used)]

mod support;

use registry_api::{RepoId, TargetQuery, canonical_rid};
use std::{
    net::TcpListener,
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
use support::registry::*;
use weforge::{
    process::Processes,
    registry::{
        config::RegistryConfig,
        transport::{Client, Failure},
        wire,
    },
};

const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const NID: &str = RECEIVER_NID;
const AUTHORIZATION: &str = "WeForge-SSHSIG challenge=\"x\", signature=\"y\"";

fn processes() -> (tempfile::TempDir, Processes) {
    let temp = tempfile::Builder::new()
        .prefix("wf-")
        .tempdir_in("/tmp")
        .unwrap();
    let processes = Processes::new(temp.path());
    (temp, processes)
}

fn rid() -> RepoId {
    canonical_rid(RID).unwrap()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

#[test]
fn requests_have_the_contract_shape() {
    let stub = StubRegistry::start(|request| match request.method.as_str() {
        "POST" => Script::Respond {
            status: 201,
            body: challenge_body(1),
        },
        "PUT" => Script::Respond {
            status: 200,
            body: added_body(RID, NID, true),
        },
        "DELETE" => Script::Respond {
            status: 200,
            body: removed_body(RID, NID, true),
        },
        "GET" => Script::Respond {
            status: 200,
            body: status_body(false, None, None, "u"),
        },
        other => panic!("unexpected method {other}"),
    });
    let client = Client::new(&stub.config()).unwrap();
    let (_temp, processes) = processes();
    let commit = "0".repeat(40);
    let target = TargetQuery::new(NID, "refs/heads/a+b", &commit);
    let replies = [
        client.challenge(&processes, deadline()).unwrap(),
        client
            .add(&rid(), AUTHORIZATION, &processes, deadline())
            .unwrap(),
        client
            .remove(&rid(), AUTHORIZATION, &processes, deadline())
            .unwrap(),
        client.status(&rid(), None, &processes, deadline()).unwrap(),
        client
            .status(&rid(), Some(&target), &processes, deadline())
            .unwrap(),
    ];
    assert_eq!(client.config(), &stub.config());
    let expected_bodies = [
        challenge_body(1),
        added_body(RID, NID, true),
        removed_body(RID, NID, true),
        status_body(false, None, None, "u"),
        status_body(false, None, None, "u"),
    ];
    for (reply, (status, body)) in replies
        .iter()
        .zip([201, 200, 200, 200, 200].into_iter().zip(expected_bodies))
    {
        assert_eq!(reply.status, status);
        assert_eq!(reply.body, body.as_bytes());
    }
    let requests = stub.requests();
    assert_eq!(requests.len(), 5);
    let path = format!("/registry/v1/repositories/{RID}");
    for (index, request) in requests.iter().enumerate() {
        assert_eq!(
            request.method,
            ["POST", "PUT", "DELETE", "GET", "GET"][index]
        );
        assert_eq!(
            request.path(),
            if index == 0 {
                "/registry/v1/challenges"
            } else {
                &path
            }
        );
        assert_eq!(request.header("Accept"), Some("application/json"));
        assert_eq!(
            request.header("User-Agent"),
            Some(concat!("weforge/", env!("CARGO_PKG_VERSION")))
        );
        assert!(request.body.is_empty());
        if index == 0 || index == 1 {
            assert_eq!(request.header("Content-Length"), Some("0"));
            assert_eq!(request.header("Transfer-Encoding"), None);
        } else {
            assert_eq!(request.header("Content-Length"), None);
        }
        assert_eq!(
            request.header("Authorization"),
            if index == 1 || index == 2 {
                Some(AUTHORIZATION)
            } else {
                None
            }
        );
    }
    assert_eq!(requests[3].query(), None);
    assert_eq!(
        requests[4].query(),
        Some(
            format!("creator_nid={NID}&branch=refs%2Fheads%2Fa%2Bb&initial_commit={commit}")
                .as_str()
        )
    );
}

#[test]
fn redirects_are_not_followed() {
    let stub = StubRegistry::start(|_| Script::RespondWithHeaders {
        status: 302,
        body: String::new(),
        headers: vec![("Location".into(), "http://127.0.0.1:1/".into())],
    });
    let client = Client::new(&stub.config()).unwrap();
    let (_temp, processes) = processes();
    assert_eq!(
        client.challenge(&processes, deadline()).unwrap().status,
        302
    );
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn bodies_are_read_up_to_one_byte_past_their_cap() {
    let stub = StubRegistry::start(|_| Script::Respond {
        status: 200,
        body: "x".repeat(20 * 1024),
    });
    let client = Client::new(&stub.config()).unwrap();
    let (_temp, processes) = processes();
    assert_eq!(
        client.challenge(&processes, deadline()).unwrap().body.len(),
        wire::MAX_BODY_BYTES + 1
    );
    assert_eq!(
        client
            .status(&rid(), None, &processes, deadline())
            .unwrap()
            .body
            .len(),
        20 * 1024
    );
}

#[test]
fn an_unreachable_registry_is_retryable_transport() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = RegistryConfig::new(
        &format!("http://127.0.0.1:{port}/registry/v1"),
        NID,
        "127.0.0.1:8776",
    )
    .unwrap();
    let client = Client::new(&config).unwrap();
    let (_temp, processes) = processes();
    assert!(matches!(
        client.challenge(&processes, deadline()),
        Err(Failure::Unreachable(_))
    ));
}

#[test]
fn the_deadline_bounds_a_hanging_request() {
    let stub = StubRegistry::start(|_| Script::Hang(Duration::from_secs(10)));
    let client = Client::new(&stub.config()).unwrap();
    let (_temp, processes) = processes();
    let start = Instant::now();
    assert!(matches!(
        client.status(&rid(), None, &processes, start + Duration::from_millis(300)),
        Err(Failure::Deadline)
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn cancellation_abandons_a_hanging_request_promptly() {
    let stub = StubRegistry::start(|_| Script::Hang(Duration::from_secs(30)));
    let client = Client::new(&stub.config()).unwrap();
    let (_temp, processes) = processes();
    let commit = "0".repeat(40);
    let target = TargetQuery::new(NID, "refs/heads/main", &commit);
    let cancelled = processes.cancelled.clone();
    let signal_at = std::sync::Arc::new(std::sync::Mutex::new(None));
    let signal_at_worker = signal_at.clone();
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        *signal_at_worker.lock().unwrap() = Some(Instant::now());
        cancelled.store(
            usize::try_from(signal_hook::consts::SIGINT).unwrap(),
            Ordering::Relaxed,
        );
    });
    let result = client.status(
        &rid(),
        Some(&target),
        &processes,
        Instant::now() + Duration::from_secs(80),
    );
    let returned = Instant::now();
    trigger.join().unwrap();
    let signalled = signal_at.lock().unwrap().unwrap();
    assert!(matches!(result, Err(Failure::Cancelled(error)) if error.code == "interrupted"));
    assert!(returned.duration_since(signalled) < Duration::from_millis(700));
    assert!(stub.requests()[0].query().is_some());
}

#[test]
fn a_past_deadline_sends_nothing() {
    let stub = StubRegistry::start(|_| panic!("past deadline must not send"));
    let client = Client::new(&stub.config()).unwrap();
    let (_temp, processes) = processes();
    assert!(matches!(
        client.challenge(
            &processes,
            Instant::now()
                .checked_sub(Duration::from_millis(1))
                .unwrap()
        ),
        Err(Failure::Deadline)
    ));
    assert!(stub.requests().is_empty());
}

#[test]
fn building_the_production_client_sends_nothing() {
    let client = Client::new(&RegistryConfig::production()).unwrap();
    assert_eq!(
        client.config().url(),
        "https://seed.weforge.build/registry/v1"
    );
}
