//! The v1 baseline and how clients read it.
//!
//! The fixtures below are the replies a `/registry/v1` server sent when the
//! baseline was fixed, kept as literal JSON. Never edit them: every client
//! must keep reading them, which stops a member added within v1 from becoming
//! required. A member added within v1 is listed in `ADDED` instead, and the
//! server may send it; a fixture without it still has to read.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use weforge_registry_api::{
    Added, ChallengeReply, Delegate, ErrorCode, ErrorReply, Pending, Policy, ReceivedCode, Removed,
    Scope, Seeding, Status, TargetResult, Verification, canonical_nid, canonical_rid,
};

const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const OID: &str = "0123456789abcdef0123456789abcdef01234567";
const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const URL: &str = "https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

const CHALLENGE: &str = r#"{"challenge":"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08","expires_in":60}"#;
const ADDED_NEW: &str = r#"{"rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","signer":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","registered":false,"added":true}"#;
const ADDED_REPEATED: &str = r#"{"rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","signer":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","registered":true,"added":false}"#;
const REMOVED: &str = r#"{"rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","signer":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","registered":false,"removed":true}"#;
const REMOVED_NOTHING: &str = r#"{"rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","signer":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","registered":false,"removed":false}"#;
const STATUS_UNREGISTERED: &str = r#"{"registered":false,"added_at":null,"pending":null,"seeding":null,"delegates":[],"target":null,"url":"https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"}"#;
const STATUS_PENDING: &str = r#"{"registered":false,"added_at":"2026-09-26T00:00:00Z","pending":{"requested_at":"2026-09-26T00:00:00Z","unverified":true},"seeding":{"policy":"allow","scope":"all"},"delegates":[],"target":null,"url":"https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"}"#;
const STATUS_REGISTERED: &str = r#"{"registered":true,"added_at":"2026-09-26T00:00:00Z","pending":null,"seeding":{"policy":"allow","scope":"all"},"delegates":[{"nid":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","branches":{"refs/heads/main":"0123456789abcdef0123456789abcdef01234567"}}],"target":{"verification":"verified","error_code":null},"url":"https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"}"#;
const STATUS_FAILED_TARGET: &str = r#"{"registered":true,"added_at":"2026-09-26T00:00:00Z","pending":null,"seeding":{"policy":"allow","scope":"all"},"delegates":[],"target":{"verification":"failed","error_code":"content-unavailable"},"url":"https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"}"#;
const ERROR: &str = r#"{"error":{"code":"not-delegate","message":"z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj is not a delegate of rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","retryable":false}}"#;

/// Members added within v1, by reply, as JSON pointers. A server may send
/// them; a client must accept their absence.
const ADDED: &[(&str, &[&str])] = &[
    ("challenge", &[]),
    ("added", &[]),
    ("removed", &[]),
    ("status", &[]),
    ("error", &[]),
];

fn added(reply: &str) -> &'static [&'static str] {
    ADDED
        .iter()
        .find(|(name, _)| *name == reply)
        .map(|(_, members)| *members)
        .expect("every reply is listed")
}

fn value(fixture: &str) -> Value {
    serde_json::from_str(fixture).expect("fixture JSON")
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
        ("status", STATUS_UNREGISTERED, reads::<Status<ReceivedCode>>),
        ("status", STATUS_PENDING, reads::<Status<ReceivedCode>>),
        ("status", STATUS_REGISTERED, reads::<Status<ReceivedCode>>),
        (
            "status",
            STATUS_FAILED_TARGET,
            reads::<Status<ReceivedCode>>,
        ),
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
    let challenge: ChallengeReply = serde_json::from_str(CHALLENGE).expect("challenge");
    assert_eq!(challenge.challenge.to_string(), HEX);
    assert_eq!(challenge.expires_in, 60);
    assert_eq!(
        serde_json::from_str::<Added>(ADDED_NEW).expect("new add"),
        Added {
            rid,
            signer: nid,
            registered: false,
            added: true,
        }
    );
    let repeated: Added = serde_json::from_str(ADDED_REPEATED).expect("repeated add");
    assert!(repeated.registered && !repeated.added);
    let removed: Removed = serde_json::from_str(REMOVED).expect("remove");
    assert!(removed.removed && !removed.registered);
    assert!(
        !serde_json::from_str::<Removed>(REMOVED_NOTHING)
            .expect("no-op")
            .removed
    );
    let unregistered: Status<ReceivedCode> =
        serde_json::from_str(STATUS_UNREGISTERED).expect("unregistered");
    assert!(!unregistered.registered);
    assert_eq!(unregistered.added_at, None);
    let pending: Status<ReceivedCode> = serde_json::from_str(STATUS_PENDING).expect("pending");
    assert!(!pending.registered);
    assert_eq!(pending.added_at.as_deref(), Some("2026-09-26T00:00:00Z"));
    assert_eq!(
        pending.pending,
        Some(Pending {
            requested_at: "2026-09-26T00:00:00Z".to_owned(),
            unverified: true,
        })
    );
    let registered: Status<ReceivedCode> =
        serde_json::from_str(STATUS_REGISTERED).expect("registered");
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
            target: Some(TargetResult {
                verification: Verification::Verified,
                error_code: None,
            }),
            url: URL.to_owned(),
        }
    );
    let failed: Status<ReceivedCode> =
        serde_json::from_str(STATUS_FAILED_TARGET).expect("failed target");
    assert_eq!(
        failed.target.and_then(|target| target.error_code),
        Some(ReceivedCode::Known(ErrorCode::ContentUnavailable))
    );
    let error: ErrorReply<ReceivedCode> = serde_json::from_str(ERROR).expect("error");
    assert_eq!(error.error.code, ErrorCode::NotDelegate);
    assert!(!error.error.retryable);
}

#[test]
fn a_server_sends_the_baseline_and_only_declared_additions() {
    let rid = canonical_rid(RID).expect("RID");
    let nid = canonical_nid(NID).expect("NID");
    let sent: [(&str, &str, Value); 6] = [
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
            serde_json::to_value(Status::<ErrorCode> {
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
                target: Some(TargetResult {
                    verification: Verification::Verified,
                    error_code: None,
                }),
                url: URL.to_owned(),
            }),
        ),
        (
            "status",
            STATUS_PENDING,
            serde_json::to_value(Status::<ErrorCode> {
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
                target: None,
                url: URL.to_owned(),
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
    for (reply, fixture, mut sent) in sent {
        for pointer in added(reply) {
            remove(&mut sent, pointer);
        }
        assert_eq!(
            sent,
            value(fixture),
            "{reply}: an undeclared member changed"
        );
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
fn an_unknown_code_is_kept_and_not_verified() {
    let mut error = value(ERROR);
    error["error"]["code"] = json!("teapot");
    let error: ErrorReply<ReceivedCode> = serde_json::from_value(error).expect("unknown code");
    assert_eq!(error.error.code, ReceivedCode::Unknown("teapot".to_owned()));

    let mut status = value(STATUS_FAILED_TARGET);
    status["target"]["error_code"] = json!("content-moved");
    let status: Status<ReceivedCode> = serde_json::from_value(status).expect("unknown target code");
    let target = status.target.expect("target");
    assert_eq!(target.verification, Verification::Failed);
    assert_eq!(
        target.error_code,
        Some(ReceivedCode::Unknown("content-moved".to_owned()))
    );
}

#[test]
fn closed_enumerations_and_member_types_are_enforced() {
    let refused = |fixture: &str, pointer: &str, replacement: Value| {
        let mut changed = value(fixture);
        *changed.pointer_mut(pointer).expect("member") = replacement;
        serde_json::from_value::<Status<ReceivedCode>>(changed).is_err()
    };
    assert!(refused(
        STATUS_REGISTERED,
        "/target/verification",
        json!("partial")
    ));
    assert!(refused(STATUS_REGISTERED, "/seeding/policy", json!("deny")));
    assert!(refused(STATUS_REGISTERED, "/seeding/scope", json!("none")));
    assert!(refused(STATUS_REGISTERED, "/registered", json!("true")));
    assert!(refused(
        STATUS_REGISTERED,
        "/delegates/0/nid",
        json!("z6Mk")
    ));
    assert!(refused(STATUS_REGISTERED, "/url", Value::Null));
    assert!(refused(STATUS_REGISTERED, "/target/error_code", json!(1)));
    let duplicate = STATUS_UNREGISTERED.replacen('{', "{\"registered\":true,", 1);
    assert!(serde_json::from_str::<Status<ReceivedCode>>(&duplicate).is_err());
}
