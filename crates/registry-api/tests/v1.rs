//! The v1 baseline and how clients read it.
//!
//! The files in `tests/v1/` are the replies a `/registry/v1` server sent
//! when the baseline was fixed, one reply per file. Never edit or delete one.
//! Every client must keep reading them, which stops a member added within
//! v1 from becoming required, and `cargo xtask check-versions` fails a patch
//! that changes a fixture already on `main`. A member added within v1 is
//! listed in `ADDED` instead, and the server may send it; a fixture without
//! it still has to read. An endpoint added within v1 fixes its reply's
//! baseline in new files when it is added. The discovery document,
//! `GET /registry`, is held to the same files and never adds a breaking
//! change.

use std::collections::BTreeMap;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use weforge_registry_api::{
    Added, CONTRACT, ChallengeReply, Delegate, Discovery, ErrorCode, ErrorReply, PAGES, Pending,
    Policy, ReceivedCode, Removed, Scope, Seeding, Service, ServiceAddresses, Status,
    canonical_nid, canonical_rid,
};

const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const LAST_RID: &str = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
const DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const OID: &str = "0123456789abcdef0123456789abcdef01234567";
const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const URL: &str = "https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

const CHALLENGE: &str = "challenge.json";
const ADDED_NEW: &str = "added-new.json";
const ADDED_REPEATED: &str = "added-repeated.json";
const REMOVED: &str = "removed.json";
const REMOVED_NOTHING: &str = "removed-nothing.json";
const STATUS_UNREGISTERED: &str = "status-unregistered.json";
const STATUS_PENDING: &str = "status-pending.json";
const STATUS_REGISTERED: &str = "status-registered.json";
const SERVICE_CI: &str = "service-ci.json";
const SERVICE_CI_UNSET: &str = "service-ci-unset.json";
const ERROR: &str = "error.json";
const DISCOVERY: &str = "discovery.json";
const DISCOVERY_UNSTAMPED: &str = "discovery-unstamped.json";

/// The text of the fixture file `name`.
fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/v1")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// Members added within v1, by reply, as JSON pointers. A server may send
/// them; a client must accept their absence.
const ADDED: &[(&str, &[&str])] = &[
    ("challenge", &[]),
    ("added", &[]),
    ("removed", &[]),
    ("status", &[]),
    // GET /registry/v1/services/{service} was added within v1; its reply's
    // members are its baseline and these two files fix it.
    ("service", &[]),
    ("discovery", &["/services"]),
    ("error", &[]),
];

fn added(reply: &str) -> &'static [&'static str] {
    ADDED
        .iter()
        .find(|(name, _)| *name == reply)
        .map(|(_, members)| *members)
        .expect("every reply is listed")
}

fn value(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).expect("fixture JSON")
}

/// Whether a client type reads a reply.
type Reads = fn(&Value) -> bool;

/// Every fixture with the client type that reads it.
fn readers() -> Vec<(&'static str, &'static str, Reads)> {
    fn reads<T: DeserializeOwned>(value: &Value) -> bool {
        serde_json::from_value::<T>(value.clone()).is_ok()
    }
    vec![
        ("challenge", CHALLENGE, reads::<ChallengeReply>),
        ("added", ADDED_NEW, reads::<Added>),
        ("added", ADDED_REPEATED, reads::<Added>),
        ("removed", REMOVED, reads::<Removed>),
        ("removed", REMOVED_NOTHING, reads::<Removed>),
        ("status", STATUS_UNREGISTERED, reads::<Status>),
        ("status", STATUS_PENDING, reads::<Status>),
        ("status", STATUS_REGISTERED, reads::<Status>),
        ("service", SERVICE_CI, reads::<Service>),
        ("service", SERVICE_CI_UNSET, reads::<Service>),
        ("discovery", DISCOVERY, reads::<Discovery>),
        ("discovery", DISCOVERY_UNSTAMPED, reads::<Discovery>),
        ("error", ERROR, reads::<ErrorReply<ReceivedCode>>),
    ]
}

/// The pointer of every member in `value`, nested ones included. The
/// entries of `branches` are data, not members.
fn members(value: &Value, at: &str, into: &mut Vec<String>) {
    match value {
        Value::Object(object) if !at.ends_with("/branches") => {
            for (key, member) in object {
                let pointer = format!("{at}/{key}");
                into.push(pointer.clone());
                members(member, &pointer, into);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                members(item, &format!("{at}/{index}"), into);
            }
        }
        _ => {}
    }
}

fn remove(value: &mut Value, pointer: &str) {
    let (parent, key) = pointer.rsplit_once('/').expect("a member pointer");
    value
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .expect("parent object")
        .remove(key)
        .expect("member present");
}

#[test]
fn the_client_types_read_every_fixture() {
    let rid = canonical_rid(RID).expect("RID");
    let nid = canonical_nid(NID).expect("NID");
    let challenge: ChallengeReply = serde_json::from_str(&fixture(CHALLENGE)).expect("challenge");
    assert_eq!(challenge.challenge.to_string(), HEX);
    assert_eq!(challenge.expires_in, 60);
    assert_eq!(
        serde_json::from_str::<Added>(&fixture(ADDED_NEW)).expect("new add"),
        Added {
            rid,
            signer: nid,
            registered: false,
            added: true,
        }
    );
    let repeated: Added = serde_json::from_str(&fixture(ADDED_REPEATED)).expect("repeated add");
    assert!(repeated.registered && !repeated.added);
    let removed: Removed = serde_json::from_str(&fixture(REMOVED)).expect("remove");
    assert!(removed.removed && !removed.registered);
    assert!(
        !serde_json::from_str::<Removed>(&fixture(REMOVED_NOTHING))
            .expect("no-op")
            .removed
    );
    let unregistered: Status =
        serde_json::from_str(&fixture(STATUS_UNREGISTERED)).expect("unregistered");
    assert!(!unregistered.registered);
    assert_eq!(unregistered.added_at, None);
    let pending: Status = serde_json::from_str(&fixture(STATUS_PENDING)).expect("pending");
    assert!(!pending.registered);
    assert_eq!(pending.added_at.as_deref(), Some("2026-09-26T00:00:00Z"));
    assert_eq!(
        pending.pending,
        Some(Pending {
            requested_at: "2026-09-26T00:00:00Z".to_owned(),
            unverified: true,
        })
    );
    let registered: Status = serde_json::from_str(&fixture(STATUS_REGISTERED)).expect("registered");
    assert_eq!(
        registered,
        Status {
            registered: true,
            added_at: Some("2026-09-26T00:00:00Z".to_owned()),
            pending: None,
            seeding: Some(Seeding {
                policy: Policy::Allow,
                scope: Scope::All,
            }),
            delegates: vec![Delegate {
                nid,
                branches: BTreeMap::from([("refs/heads/main".to_owned(), OID.to_owned())]),
            }],
            url: URL.to_owned(),
        }
    );
    assert_eq!(
        serde_json::from_str::<Service>(&fixture(SERVICE_CI)).expect("service"),
        Service {
            service: "ci".into(),
            node: Some(DID.parse().expect("DID")),
            repositories: vec![rid, canonical_rid(LAST_RID).expect("last RID")],
        }
    );
    assert_eq!(
        serde_json::from_str::<Service>(&fixture(SERVICE_CI_UNSET)).expect("unset service"),
        Service {
            service: "ci".into(),
            node: None,
            repositories: vec![],
        }
    );
    let error: ErrorReply<ReceivedCode> = serde_json::from_str(&fixture(ERROR)).expect("error");
    assert_eq!(error.error.code, ErrorCode::NotDelegate);
    assert!(!error.error.retryable);
    assert_eq!(
        serde_json::from_str::<Discovery>(&fixture(DISCOVERY)).expect("discovery"),
        Discovery {
            service: "registry".to_owned(),
            version: "0.1.0".to_owned(),
            commit: Some(OID.to_owned()),
            contracts: vec![CONTRACT.to_owned()],
            services: BTreeMap::new(),
        }
    );
    let unstamped: Discovery =
        serde_json::from_str(&fixture(DISCOVERY_UNSTAMPED)).expect("unstamped");
    assert_eq!(unstamped.commit, None);
    assert!(unstamped.serves(CONTRACT));
    assert!(!unstamped.serves("weforge-registry-v2"));
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "all reply baselines are checked together"
)]
fn a_server_sends_the_baseline_and_only_declared_additions() {
    let rid = canonical_rid(RID).expect("RID");
    let nid = canonical_nid(NID).expect("NID");
    let sent: [(&str, &str, Value); 9] = [
        (
            "challenge",
            CHALLENGE,
            serde_json::to_value(ChallengeReply {
                challenge: HEX.parse().expect("challenge"),
                expires_in: 60,
            }),
        ),
        (
            "added",
            ADDED_NEW,
            serde_json::to_value(Added {
                rid,
                signer: nid,
                registered: false,
                added: true,
            }),
        ),
        (
            "removed",
            REMOVED,
            serde_json::to_value(Removed {
                rid,
                signer: nid,
                registered: false,
                removed: true,
            }),
        ),
        (
            "status",
            STATUS_REGISTERED,
            serde_json::to_value(Status {
                registered: true,
                added_at: Some("2026-09-26T00:00:00Z".to_owned()),
                pending: None,
                seeding: Some(Seeding {
                    policy: Policy::Allow,
                    scope: Scope::All,
                }),
                delegates: vec![Delegate {
                    nid,
                    branches: BTreeMap::from([("refs/heads/main".to_owned(), OID.to_owned())]),
                }],
                url: URL.to_owned(),
            }),
        ),
        (
            "status",
            STATUS_PENDING,
            serde_json::to_value(Status {
                registered: false,
                added_at: Some("2026-09-26T00:00:00Z".to_owned()),
                pending: Some(Pending {
                    requested_at: "2026-09-26T00:00:00Z".to_owned(),
                    unverified: true,
                }),
                seeding: Some(Seeding {
                    policy: Policy::Allow,
                    scope: Scope::All,
                }),
                delegates: Vec::new(),
                url: URL.to_owned(),
            }),
        ),
        (
            "service",
            SERVICE_CI,
            serde_json::to_value(Service {
                service: "ci".into(),
                node: Some(DID.parse().expect("DID")),
                repositories: vec![rid, canonical_rid(LAST_RID).expect("last RID")],
            }),
        ),
        (
            "service",
            SERVICE_CI_UNSET,
            serde_json::to_value(Service {
                service: "ci".into(),
                node: None,
                repositories: vec![],
            }),
        ),
        (
            "discovery",
            DISCOVERY,
            serde_json::to_value(Discovery {
                service: "registry".to_owned(),
                version: "0.1.0".to_owned(),
                commit: Some(OID.to_owned()),
                contracts: vec![CONTRACT.to_owned()],
                services: BTreeMap::from([(
                    PAGES.to_owned(),
                    ServiceAddresses {
                        status: Some("https://pages.weforge.build/status/".to_owned()),
                    },
                )]),
            }),
        ),
        (
            "error",
            ERROR,
            serde_json::to_value(ErrorReply::new(
                ErrorCode::NotDelegate,
                format!("{NID} is not a delegate of {RID}"),
            )),
        ),
    ]
    .map(|(reply, fixture, sent)| (reply, fixture, sent.expect("serialize")));
    for (reply, name, mut sent) in sent {
        for pointer in added(reply) {
            remove(&mut sent, pointer);
        }
        assert_eq!(sent, value(name), "{reply}: an undeclared member changed");
    }
}

#[test]
fn every_baseline_member_is_required_even_when_null() {
    for (reply, fixture, reads) in readers() {
        let fixture = value(fixture);
        assert!(reads(&fixture), "{reply}: {fixture}");
        let mut pointers = Vec::new();
        members(&fixture, "", &mut pointers);
        assert!(!pointers.is_empty());
        for pointer in pointers {
            let mut missing = fixture.clone();
            remove(&mut missing, &pointer);
            assert!(
                !reads(&missing),
                "{reply} read without {pointer}: {missing}"
            );
        }
    }
}

#[test]
fn an_unknown_member_is_ignored_at_every_level() {
    for (reply, fixture, reads) in readers() {
        let fixture = value(fixture);
        let mut objects = vec![String::new()];
        let mut pointers = Vec::new();
        members(&fixture, "", &mut pointers);
        objects.extend(
            pointers
                .into_iter()
                .filter(|pointer| fixture.pointer(pointer).is_some_and(Value::is_object))
                .filter(|pointer| !pointer.ends_with("/branches")),
        );
        objects.extend(
            ["/delegates/0"]
                .into_iter()
                .filter(|pointer| fixture.pointer(pointer).is_some())
                .map(str::to_owned),
        );
        for object in objects {
            let mut extended = fixture.clone();
            extended
                .pointer_mut(&object)
                .and_then(Value::as_object_mut)
                .expect("object")
                .insert("x".to_owned(), json!({"verified": true}));
            assert!(
                reads(&extended),
                "{reply} refused an extra member at {object:?}"
            );
        }
    }
}

#[test]
fn an_unknown_error_code_is_kept() {
    let mut error = value(ERROR);
    error["error"]["code"] = json!("teapot");
    let error: ErrorReply<ReceivedCode> = serde_json::from_value(error).expect("unknown code");
    assert_eq!(error.error.code, ReceivedCode::Unknown("teapot".to_owned()));
}

#[test]
fn closed_enumerations_and_member_types_are_enforced() {
    let refused = |fixture: &str, pointer: &str, replacement: Value| {
        let mut changed = value(fixture);
        *changed.pointer_mut(pointer).expect("member") = replacement;
        serde_json::from_value::<Status>(changed).is_err()
    };
    assert!(refused(STATUS_REGISTERED, "/seeding/policy", json!("deny")));
    assert!(refused(STATUS_REGISTERED, "/seeding/scope", json!("none")));
    assert!(refused(STATUS_REGISTERED, "/registered", json!("true")));
    assert!(refused(
        STATUS_REGISTERED,
        "/delegates/0/nid",
        json!("z6Mk")
    ));
    assert!(refused(STATUS_REGISTERED, "/url", Value::Null));
    let refused_service = |pointer: &str, replacement: Value| {
        let mut changed = value(SERVICE_CI);
        *changed.pointer_mut(pointer).expect("member") = replacement;
        serde_json::from_value::<Service>(changed).is_err()
    };
    assert!(refused_service("/node", json!(NID)));
    assert!(refused_service("/node", json!("did:key:z6Mk")));
    assert!(refused_service(
        "/repositories/0",
        json!(RID.trim_start_matches("rad:"))
    ));
    assert!(refused_service("/service", Value::Null));
    let duplicate = fixture(STATUS_UNREGISTERED).replacen('{', "{\"registered\":true,", 1);
    assert!(serde_json::from_str::<Status>(&duplicate).is_err());
}

#[test]
fn a_status_with_a_target_member_reads_as_the_same_status() {
    let plain: Status = serde_json::from_str(&fixture(STATUS_REGISTERED)).expect("status");
    for target in [
        Value::Null,
        json!({"verification": "verified", "error_code": null}),
        json!({"verification": "partial", "error_code": "content-moved"}),
    ] {
        let mut extended = value(STATUS_REGISTERED);
        extended["target"] = target;
        assert_eq!(
            serde_json::from_value::<Status>(extended).expect("status with target"),
            plain
        );
    }
}

#[test]
fn every_fixture_file_is_read() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/v1");
    let mut files: Vec<String> = std::fs::read_dir(&directory)
        .expect("read tests/v1")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    files.sort_unstable();
    let mut read: Vec<String> = readers()
        .into_iter()
        .map(|(_, name, _)| name.to_owned())
        .collect();
    read.push(CHALLENGE.to_owned());
    read.sort_unstable();
    read.dedup();
    assert_eq!(files, read, "a fixture file is not read by readers()");
}

#[test]
fn the_discovery_document_names_contracts_by_exact_string() {
    let mut document = value(DISCOVERY);
    document["contracts"] = json!(["weforge-registry-v2", "Weforge-Registry-V1"]);
    let read: Discovery = serde_json::from_value(document).expect("discovery");
    assert!(!read.serves(CONTRACT));
    let mut document = value(DISCOVERY);
    document["contracts"] = json!("weforge-registry-v1");
    assert!(serde_json::from_value::<Discovery>(document).is_err());
}

#[test]
fn the_discovery_document_s_services_are_read_tolerantly() {
    let mut document = value(DISCOVERY);
    document["services"] = json!({
        "pages": {"status": "https://pages.weforge.build/status/", "explorer": "https://x"},
        "ci": {"node": "did:key:z6Mk"},
    });
    let read: Discovery = serde_json::from_value(document).expect("discovery with services");
    assert_eq!(
        read.services.get(PAGES),
        Some(&ServiceAddresses {
            status: Some("https://pages.weforge.build/status/".to_owned()),
        })
    );
    assert_eq!(read.services.get("ci"), Some(&ServiceAddresses::default()));
    let without: Discovery = serde_json::from_value(value(DISCOVERY)).expect("discovery");
    assert!(without.services.is_empty());
    // Nothing in `services` stops a client reading the rest.
    for services in [
        json!({"pages": {"status": 3}, "ci": "did:key:z6Mk"}),
        json!(["pages"]),
        json!("pages"),
        Value::Null,
    ] {
        let mut document = value(DISCOVERY);
        document["services"] = services.clone();
        let read: Discovery = serde_json::from_value(document).expect("discovery");
        assert!(read.services.is_empty(), "{services}");
        assert!(read.serves(CONTRACT));
    }
}
