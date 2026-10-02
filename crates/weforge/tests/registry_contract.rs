#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

//! The client's own transport and classifiers against the registry's own
//! router, served on a loopback port over a temporary ledger and profile.
//! Drift between the two sides fails here, in everyday checks: a stub can
//! only be as current as whoever wrote it, and this server is the one the
//! seed runs. No Radicle is needed: the site crafts the seed's copy of the
//! repository with `git` and settles the ledger directly.

use std::net::SocketAddr;
use std::str::FromStr as _;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use registry::http::api::{AuditSink, Config, Limits, router};
use registry::testing::Site;
use registry_api::{Action, ErrorCode, RepoId, TargetQuery, canonical_rid};
use ssh_key::PrivateKey;
use ssh_key::private::Ed25519Keypair;
use weforge::{
    process::Processes,
    registry::{
        config::RegistryConfig,
        flow::{self, AddStep, RemoveStep, TargetStep},
        sign::{self, RequestSigner},
        transport::Client,
        wire::{self, Reply, Verification},
    },
    report::Error,
};

/// The seed's public host: the loopback address the client signs for.
const HOST: &str = "127.0.0.1";

struct Silent;

impl AuditSink for Silent {
    fn record(&self, _: &str) {}
}

/// Serve `site` through the registry's router on a loopback port, on a
/// runtime of its own for the life of the test process.
fn serve(site: &Site) -> SocketAddr {
    let listener = std::net::TcpListener::bind((HOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let app = router(
        Config {
            ledger: site.ledger.clone(),
            rad_home: site.home.clone(),
            public_host: registry_core::Host::from_str(HOST).unwrap(),
            explorer_url: None,
        },
        Limits::default(),
        Arc::new(Silent),
    );
    thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, app).await.unwrap();
            });
    });
    address
}

/// An Ed25519 key that signs as the client's Radicle signer does.
struct KeySigner(PrivateKey);

impl KeySigner {
    fn new(seed: u8) -> Self {
        Self(PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32])))
    }
}

/// The raw Ed25519 signature of `message`: what a Radicle signer returns.
fn raw(key: &impl ssh_key::SigningKey, message: &[u8]) -> [u8; 64] {
    key.try_sign(message)
        .unwrap()
        .as_bytes()
        .try_into()
        .unwrap()
}

impl RequestSigner for KeySigner {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.0.public_key().key_data().ed25519().unwrap().0
    }
    fn sign_before(&self, message: &[u8], _: Instant) -> Result<[u8; 64], Error> {
        Ok(raw(&self.0, message))
    }
}

/// Claims one key and signs with another.
struct WrongKey(KeySigner, KeySigner);

impl RequestSigner for WrongKey {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.0.public_key_bytes()
    }
    fn sign_before(&self, message: &[u8], deadline: Instant) -> Result<[u8; 64], Error> {
        self.1.sign_before(message, deadline)
    }
}

struct Contract {
    site: Site,
    address: SocketAddr,
    client: Client,
    processes: Processes,
    _temp: tempfile::TempDir,
}

impl Contract {
    fn start() -> Self {
        let site = Site::new();
        let address = serve(&site);
        let client = Client::new(&config(address, "")).unwrap();
        let temp = tempfile::Builder::new()
            .prefix("wf-contract-")
            .tempdir_in("/tmp")
            .unwrap();
        let processes = Processes::new(temp.path());
        Self {
            site,
            address,
            client,
            processes,
            _temp: temp,
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    fn challenge(&self) -> registry_api::Challenge {
        let response = self
            .client
            .challenge(&self.processes, Self::deadline())
            .unwrap();
        match wire::classify_challenge(response.status, &response.body) {
            Reply::Ok(challenge) => challenge,
            other => panic!("challenge: {other:?}"),
        }
    }

    /// A fresh challenge's `Authorization` header for `action` on `rid`.
    fn authorization(&self, signer: &impl RequestSigner, action: Action, rid: &RepoId) -> String {
        sign::authorization(
            signer,
            self.client.config().host(),
            action,
            rid,
            &self.challenge(),
            Self::deadline(),
        )
        .unwrap()
    }

    fn add(
        &self,
        signer: &impl RequestSigner,
        rid: &RepoId,
        header: &str,
    ) -> Reply<registry_api::Added> {
        let response = self
            .client
            .add(rid, header, &self.processes, Self::deadline())
            .unwrap();
        wire::classify_add(
            response.status,
            &response.body,
            rid,
            &sign::signer_id(signer),
        )
    }

    fn remove(&self, signer: &impl RequestSigner, rid: &RepoId) -> Reply<registry_api::Removed> {
        let header = self.authorization(signer, Action::Remove, rid);
        let response = self
            .client
            .remove(rid, &header, &self.processes, Self::deadline())
            .unwrap();
        wire::classify_remove(
            response.status,
            &response.body,
            rid,
            &sign::signer_id(signer),
        )
    }

    fn status(&self, rid: &RepoId, target: Option<&TargetQuery>) -> wire::Status {
        let response = self
            .client
            .status(rid, target, &self.processes, Self::deadline())
            .unwrap();
        match wire::classify_status(response.status, &response.body, target.is_some()) {
            Reply::Ok(status) => status,
            other => panic!("status: {other:?}"),
        }
    }
}

/// The client's configuration for the registry at `address`, mounted below
/// `mount`.
fn config(address: SocketAddr, mount: &str) -> RegistryConfig {
    RegistryConfig::new(
        &format!("http://{address}{mount}/registry/v1"),
        "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj",
        "127.0.0.1:8776",
    )
    .unwrap()
}

#[test]
fn a_registration_runs_from_add_to_ready_to_removed() {
    let contract = Contract::start();
    let delegate = KeySigner::new(1);
    let delegate_nid = sign::signer_nid(&delegate);
    let (rid, initial) = contract.site.public_repository(&delegate_nid);
    let rid = canonical_rid(&rid).unwrap();

    let header = contract.authorization(&delegate, Action::Add, &rid);
    let Reply::Ok(added) = contract.add(&delegate, &rid, &header) else {
        panic!("the add was refused")
    };
    assert_eq!((added.added, added.registered), (true, false));

    let header = contract.authorization(&delegate, Action::Add, &rid);
    let Reply::Ok(repeated) = contract.add(&delegate, &rid, &header) else {
        panic!("the repeated add was refused")
    };
    assert_eq!((repeated.added, repeated.registered), (false, false));

    let pending = contract.status(&rid, None);
    assert!(!pending.registered);
    assert!(pending.added_at.is_some());
    assert!(pending.pending.as_ref().unwrap().unverified);
    assert_eq!(flow::add_step(&pending, true), AddStep::Wait);

    contract.site.settle(&rid.to_string());
    let target = TargetQuery::new(&delegate_nid, "refs/heads/main", &initial);
    let ready = contract.status(&rid, Some(&target));
    assert!(ready.registered);
    assert_eq!(ready.pending, None);
    assert_eq!(flow::add_step(&ready, true), AddStep::TargetStatus);
    assert_eq!(
        flow::target_step(ready.target.as_ref().unwrap()),
        TargetStep::Complete
    );
    assert_eq!(ready.url, format!("https://{HOST}/nodes/{HOST}/{rid}"));

    let Reply::Ok(removed) = contract.remove(&delegate, &rid) else {
        panic!("the delegate's remove was refused")
    };
    assert_eq!((removed.removed, removed.registered), (true, false));
    let deleting = contract.status(&rid, None);
    assert!(!deleting.registered);
    assert!(!deleting.pending.as_ref().unwrap().unverified);
    assert_eq!(flow::remove_step(&deleting, true, true), RemoveStep::Wait);
}

#[test]
fn removing_an_unregistered_repository_changes_nothing() {
    let contract = Contract::start();
    let signer = KeySigner::new(1);
    let rid = canonical_rid("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();

    let Reply::Ok(removed) = contract.remove(&signer, &rid) else {
        panic!("the remove was refused")
    };

    assert_eq!((removed.removed, removed.registered), (false, false));
    let status = contract.status(&rid, None);
    assert!(!status.registered && status.pending.is_none());
}

#[test]
fn a_spent_challenge_asks_for_a_new_one() {
    let contract = Contract::start();
    let signer = KeySigner::new(1);
    let rid = canonical_rid("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
    let header = contract.authorization(&signer, Action::Add, &rid);
    assert!(matches!(contract.add(&signer, &rid, &header), Reply::Ok(_)));

    assert_eq!(contract.add(&signer, &rid, &header), Reply::Rechallenge);
}

#[test]
fn a_signature_by_another_key_is_refused() {
    let contract = Contract::start();
    let signer = WrongKey(KeySigner::new(1), KeySigner::new(2));
    let rid = canonical_rid("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
    let header = contract.authorization(&signer, Action::Add, &rid);

    let reply = contract.add(&signer, &rid, &header);

    let Reply::Refused { code, .. } = reply else {
        panic!("a wrong-key signature was not refused: {reply:?}")
    };
    assert_eq!(code, registry_api::ErrorCode::BadSignature);
}

#[test]
fn an_unrouted_path_or_method_is_a_rejected_request() {
    let contract = Contract::start();
    let elsewhere = Client::new(&config(contract.address, "/elsewhere")).unwrap();
    let response = elsewhere
        .challenge(&contract.processes, Contract::deadline())
        .unwrap();
    assert_eq!(response.status, 404);
    assert!(matches!(
        wire::classify_challenge(response.status, &response.body),
        Reply::Broken { detail } if detail == "The registry rejected the request"
    ));

    let rid = canonical_rid("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
    let response = reqwest::blocking::Client::new()
        .patch(
            contract
                .client
                .config()
                .endpoint(&registry_api::repository_path(&rid)),
        )
        .send()
        .unwrap();
    let status = response.status().as_u16();
    let body = response.bytes().unwrap();
    assert_eq!(status, 405);
    assert!(matches!(
        wire::classify_status(status, &body, false),
        Reply::Broken { detail } if detail == "The registry rejected the request"
    ));
}

#[test]
fn a_branch_name_survives_form_encoding_to_the_router() {
    let contract = Contract::start();
    let delegate = KeySigner::new(1);
    let delegate_nid = sign::signer_nid(&delegate);
    let (rid, initial) = contract.site.public_repository(&delegate_nid);
    let rid = canonical_rid(&rid).unwrap();
    // Each name is a valid branch the repository lacks. A name the router
    // decoded differently, such as `+` read as a space, would not be a valid
    // branch at all, and the status would be refused as `invalid-target`.
    for branch in ["refs/heads/a+b", "refs/heads/100%", "refs/heads/zweig-ä"] {
        let target = TargetQuery::new(&delegate_nid, branch, &initial);
        let result = contract.status(&rid, Some(&target)).target.unwrap();
        assert_eq!(result.verification, Verification::Failed, "{branch}");
        assert_eq!(
            result.error_code,
            Some(ErrorCode::ContentUnavailable.into()),
            "{branch}"
        );
    }
}
