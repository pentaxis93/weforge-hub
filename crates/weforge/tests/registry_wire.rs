#![allow(clippy::unwrap_used)]

//! How the client classifies each registry reply. The bodies themselves, the
//! signed text, the header and signing are tested in the `registry-api`
//! crate.

use std::time::{Duration, Instant};

use registry_api::{Action, Challenge, ErrorCode, NodeId, ReceivedCode, RepoId, canonical_rid};
use weforge::registry::{
    sign::{self, RequestSigner},
    wire::{self, Reply},
};

const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const OTHER_RID: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const OTHER_NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
const OID: &str = "0123456789abcdef0123456789abcdef01234567";
const URL: &str = "https://h/nodes/h/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

fn rid() -> RepoId {
    canonical_rid(RID).unwrap()
}
fn nid() -> NodeId {
    registry_api::canonical_nid(NID).unwrap()
}
fn challenge() -> Challenge {
    HEX.parse().unwrap()
}
fn json(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}
fn unregistered() -> serde_json::Value {
    serde_json::json!({"registered":false,"added_at":null,"pending":null,"seeding":null,"delegates":[],"url":URL})
}
/// An add awaiting verification: not registered, yet added.
fn pending() -> serde_json::Value {
    serde_json::json!({"registered":false,"added_at":"2026-09-26T00:00:00Z","pending":{"requested_at":"2026-09-26T00:00:00Z","unverified":true},"seeding":{"policy":"allow","scope":"all"},"delegates":[],"url":URL})
}
/// A registered repository.
fn ready() -> serde_json::Value {
    serde_json::json!({"registered":true,"added_at":"2026-09-26T00:00:00Z","pending":null,"seeding":{"policy":"allow","scope":"all"},"delegates":[{"nid":NID,"branches":{"refs/heads/main":OID}}],"url":URL})
}
fn add(registered: bool, added: bool) -> serde_json::Value {
    serde_json::json!({"rid":RID,"signer":NID,"registered":registered,"added":added})
}
fn remove(removed: bool) -> serde_json::Value {
    serde_json::json!({"rid":RID,"signer":NID,"registered":false,"removed":removed})
}
fn broken<T: std::fmt::Debug>(reply: &Reply<T>) {
    assert!(matches!(reply, Reply::Broken { .. }), "{reply:?}");
}

#[test]
fn every_success_shape_of_the_current_contract_is_accepted() {
    assert_eq!(
        wire::classify_challenge(
            201,
            &json(&serde_json::json!({"challenge":HEX,"expires_in":60}))
        ),
        Reply::Ok(challenge())
    );
    for (registered, added) in [(false, true), (false, false), (true, false)] {
        let Reply::Ok(reply) =
            wire::classify_add(200, &json(&add(registered, added)), &rid(), &nid())
        else {
            panic!("add registered={registered} added={added} refused")
        };
        assert_eq!((reply.registered, reply.added), (registered, added));
    }
    for removed in [true, false] {
        let Reply::Ok(reply) = wire::classify_remove(200, &json(&remove(removed)), &rid(), &nid())
        else {
            panic!("remove removed={removed} refused")
        };
        assert_eq!(reply.removed, removed);
    }
    let Reply::Ok(status) = wire::classify_status(200, &json(&unregistered())) else {
        panic!("unregistered status refused")
    };
    assert!(!status.registered);
    let Reply::Ok(status) = wire::classify_status(200, &json(&pending())) else {
        panic!("a pending add's status refused")
    };
    assert!(!status.registered);
    assert_eq!(status.added_at.as_deref(), Some("2026-09-26T00:00:00Z"));
    assert!(status.pending.unwrap().unverified);
    for unverified in [true, false] {
        let mut body = pending();
        body["added_at"] = serde_json::Value::Null;
        body["pending"]["unverified"] = unverified.into();
        assert!(matches!(
            wire::classify_status(200, &json(&body)),
            Reply::Ok(_)
        ));
    }
    let Reply::Ok(status) = wire::classify_status(200, &json(&ready())) else {
        panic!("ready status refused")
    };
    assert!(status.registered && status.pending.is_none());
    assert_eq!(status.url, URL);
}

#[test]
fn unknown_members_are_tolerated() {
    let mut body = ready();
    body["receipt"] = serde_json::json!({"verified": true});
    body["seeding"]["x"] = 1.into();
    body["delegates"][0]["x"] = 1.into();
    assert!(matches!(
        wire::classify_status(200, &json(&body)),
        Reply::Ok(_)
    ));
    let mut extra = add(false, true);
    extra["x"] = 1.into();
    assert!(matches!(
        wire::classify_add(200, &json(&extra), &rid(), &nid()),
        Reply::Ok(_)
    ));
}

#[test]
fn each_success_shape_rejects_missing_duplicated_and_mistyped_members() {
    let shapes = [
        (201, serde_json::json!({"challenge":HEX,"expires_in":60})),
        (200, add(false, true)),
        (200, remove(true)),
        (200, unregistered()),
    ];
    let check = |index: usize, status: u16, bytes: &[u8]| match index {
        0 => broken(&wire::classify_challenge(status, bytes)),
        1 => broken(&wire::classify_add(status, bytes, &rid(), &nid())),
        2 => broken(&wire::classify_remove(status, bytes, &rid(), &nid())),
        _ => broken(&wire::classify_status(status, bytes)),
    };
    for (index, (status, body)) in shapes.iter().enumerate() {
        let object = body.as_object().unwrap();
        for key in object.keys() {
            let mut missing = body.clone();
            missing.as_object_mut().unwrap().remove(key);
            check(index, *status, &json(&missing));
            let mut mistyped = body.clone();
            mistyped[key] = match &body[key] {
                serde_json::Value::Bool(_) => serde_json::json!("wrong"),
                serde_json::Value::String(_) => serde_json::json!(false),
                serde_json::Value::Number(_) => serde_json::json!({}),
                _ => serde_json::json!(1),
            };
            check(index, *status, &json(&mistyped));
        }
        let text = String::from_utf8(json(body)).unwrap();
        let first = object.keys().next().unwrap();
        let duplicate = format!(
            "{{{}:{},{}",
            serde_json::to_string(first).unwrap(),
            body[first],
            &text[1..]
        );
        check(index, *status, duplicate.as_bytes());
        check(index, *status, &[json(body), b"x".to_vec()].concat());
        let mut invalid_utf8 = json(body);
        let string_value = match index {
            0 => HEX,
            1 | 2 => RID,
            _ => URL,
        };
        let offset = invalid_utf8
            .windows(string_value.len())
            .position(|window| window == string_value.as_bytes())
            .unwrap();
        invalid_utf8[offset] = 0xff;
        check(index, *status, &invalid_utf8);
        check(
            index,
            *status,
            &vec![
                b'x';
                if index == 3 {
                    wire::MAX_STATUS_BYTES + 1
                } else {
                    wire::MAX_BODY_BYTES + 1
                }
            ],
        );
    }
    for body in [
        serde_json::json!({"challenge":HEX,"expires_in":0}),
        serde_json::json!({"challenge":HEX,"expires_in":60.5}),
        serde_json::json!({"challenge":HEX.to_uppercase(),"expires_in":60}),
    ] {
        broken(&wire::classify_challenge(201, &json(&body)));
    }
    broken(&wire::classify_challenge(200, &json(&shapes[0].1)));
    broken(&wire::classify_status(204, &json(&unregistered())));
}

#[test]
fn a_reply_that_contradicts_the_request_or_itself_is_broken() {
    for (key, other) in [("rid", OTHER_RID), ("signer", OTHER_NID)] {
        let mut body = add(false, true);
        body[key] = serde_json::json!(other);
        broken(&wire::classify_add(200, &json(&body), &rid(), &nid()));
        let mut body = remove(true);
        body[key] = serde_json::json!(other);
        broken(&wire::classify_remove(200, &json(&body), &rid(), &nid()));
    }
    let mut registered_remove = remove(true);
    registered_remove["registered"] = true.into();
    broken(&wire::classify_remove(
        200,
        &json(&registered_remove),
        &rid(),
        &nid(),
    ));
    let mut registered_without_added_at = unregistered();
    registered_without_added_at["registered"] = true.into();
    broken(&wire::classify_status(
        200,
        &json(&registered_without_added_at),
    ));
}

#[test]
fn a_new_add_cannot_already_be_registered() {
    assert_eq!(
        wire::classify_add(200, &json(&add(true, true)), &rid(), &nid()),
        Reply::Broken {
            detail: "Registry add response disagrees with the request".into(),
        }
    );
}

#[test]
fn a_settled_unregistered_status_cannot_retain_added_at() {
    let mut body = unregistered();
    body["added_at"] = "2026-09-26T00:00:00Z".into();
    assert_eq!(
        wire::classify_status(200, &json(&body)),
        Reply::Broken {
            detail: "Registry status response has inconsistent fields".into(),
        }
    );
}

fn error(code: &str, retryable: bool) -> Vec<u8> {
    json(&serde_json::json!({"error":{"code":code,"message":"m\u{1b}[31m","retryable":retryable}}))
}

fn kind<T: std::fmt::Debug>(reply: &Reply<T>) -> &'static str {
    match reply {
        Reply::Ok(_) => "ok",
        Reply::Rechallenge => "rechallenge",
        Reply::Wait { .. } => "wait",
        Reply::Refused { .. } => "refused",
        Reply::Broken { .. } => "broken",
        Reply::Transport { .. } => "transport",
    }
}

#[test]
fn every_code_at_its_contract_status_maps_to_its_reply() {
    for code in ErrorCode::ALL {
        let (status, retryable) = (code.http_status(), code.retryable());
        let reply = wire::classify_add(status, &error(code.as_str(), retryable), &rid(), &nid());
        let expected = match code {
            ErrorCode::InvalidChallenge => "rechallenge",
            ErrorCode::InvalidRequest | ErrorCode::InvalidRid => "broken",
            _ if retryable => "wait",
            _ => "refused",
        };
        assert_eq!(kind(&reply), expected, "{status} {code}");
        match reply {
            Reply::Wait { code: actual } => assert_eq!(actual, *code),
            Reply::Refused {
                code: actual,
                message,
            } => {
                assert_eq!(actual, *code);
                assert_eq!(message, "m[31m");
            }
            _ => {}
        }
    }
    for status in [404, 405] {
        broken(&wire::classify_add(
            status,
            &error("invalid-request", false),
            &rid(),
            &nid(),
        ));
    }
    assert_eq!(
        wire::classify_add(401, &error("bad-signature", false), &rid(), &nid()),
        Reply::Refused {
            code: ErrorCode::BadSignature.into(),
            message: "m[31m".into(),
        }
    );
    for (status, code, reply) in [
        (503, "busy", "wait"),
        (403, "not-delegate", "refused"),
        (401, "invalid-challenge", "rechallenge"),
    ] {
        let code: ErrorCode = code.parse().unwrap();
        let body = error(code.as_str(), code.retryable());
        assert_eq!(
            kind(&wire::classify_remove(status, &body, &rid(), &nid())),
            reply
        );
        assert_eq!(kind(&wire::classify_challenge(status, &body)), reply);
    }
}

#[test]
fn a_retired_code_is_an_unknown_code() {
    for (status, text, retryable) in [
        (400, "invalid-target", false),
        (503, "git-command-failed", true),
        (500, "content-unavailable", false),
    ] {
        let reply = wire::classify_add(status, &error(text, retryable), &rid(), &nid());
        assert_eq!(
            kind(&reply),
            if retryable { "wait" } else { "refused" },
            "{text}"
        );
        if let Reply::Wait { code } | Reply::Refused { code, .. } = reply {
            assert_eq!(code, ReceivedCode::Unknown(text.into()));
        }
    }
}

#[test]
fn an_unknown_code_is_acted_on_by_status_and_retryable() {
    for (status, retryable, expected) in [
        (401, true, "rechallenge"),
        (409, true, "wait"),
        (503, true, "wait"),
        (400, false, "refused"),
        (403, false, "refused"),
        (500, false, "refused"),
        (302, false, "broken"),
    ] {
        let reply = wire::classify_add(status, &error("teapot", retryable), &rid(), &nid());
        assert_eq!(kind(&reply), expected, "{status} {retryable}");
        if let Reply::Wait { code } | Reply::Refused { code, .. } = reply {
            assert_eq!(code, ReceivedCode::Unknown("teapot".into()));
        }
    }
}

#[test]
fn a_known_code_with_the_wrong_status_or_retryability_is_broken() {
    for (status, code, retryable) in [
        (401, "invalid-challenge", false),
        (500, "busy", true),
        (409, "not-delegate", false),
        (500, "not-delegate", false),
        (500, "invalid-rid", false),
        (503, "corrupt-state", true),
        (409, "unverified-add", false),
        (403, "bad-signature", false),
    ] {
        broken(&wire::classify_add(
            status,
            &error(code, retryable),
            &rid(),
            &nid(),
        ));
    }
    let duplicated = b"{\"error\":{\"code\":\"not-delegate\",\"code\":\"not-delegate\",\"message\":\"m\",\"retryable\":false}}";
    broken(&wire::classify_add(403, duplicated, &rid(), &nid()));
    let extra = b"{\"error\":{\"code\":\"not-delegate\",\"message\":\"m\",\"retryable\":false,\"x\":1},\"x\":1}";
    assert_eq!(
        kind(&wire::classify_add(403, extra, &rid(), &nid())),
        "refused"
    );
}

#[test]
fn status_never_asks_for_a_new_challenge() {
    broken(&wire::classify_status(
        401,
        &error("invalid-challenge", true),
    ));
}

#[test]
fn proxy_errors_without_a_contract_body_are_transport() {
    for status in [502, 503, 504] {
        for body in [
            b"<html>bad gateway</html>".to_vec(),
            vec![],
            vec![b'x'; 20 * 1024],
        ] {
            assert!(
                matches!(wire::classify_add(status, &body, &rid(), &nid()), Reply::Transport { detail } if detail == format!("HTTP {status} without a registry response"))
            );
        }
    }
    for status in [500, 404] {
        broken(&wire::classify_add(
            status,
            b"<html>bad gateway</html>",
            &rid(),
            &nid(),
        ));
    }
    broken(&wire::classify_add(302, b"", &rid(), &nid()));
}

#[test]
fn sanitize_message_strips_controls_and_bounds_length() {
    assert_eq!(wire::sanitize_message("a\u{7}b\nc"), "abc");
    assert_eq!(wire::sanitize_message(&"x".repeat(1000)), "x".repeat(300));
}

#[test]
fn signer_failures_keep_their_own_code() {
    struct Failing;
    impl RequestSigner for Failing {
        fn public_key_bytes(&self) -> [u8; 32] {
            [0; 32]
        }
        fn sign_before(&self, _: &[u8], _: Instant) -> Result<[u8; 64], weforge::report::Error> {
            Err(weforge::report::Error::new(
                weforge::report::ErrorCode::CredentialRequired,
                "locked",
            ))
        }
    }
    let error = sign::authorization(
        &Failing,
        "seed.weforge.build",
        Action::Add,
        &rid(),
        &challenge(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert_eq!(error.code.as_str(), "credential-required");
    assert!(error.message.contains("locked"));
}

#[test]
fn a_status_with_a_target_member_is_read() {
    for target in [
        serde_json::Value::Null,
        serde_json::json!({"verification":"verified","error_code":null}),
        serde_json::json!({"verification":"partial","error_code":"content-moved"}),
    ] {
        let mut body = ready();
        body["target"] = target.clone();
        assert!(
            matches!(wire::classify_status(200, &json(&body)), Reply::Ok(_)),
            "{target}"
        );
    }
}

#[test]
fn a_discovery_document_is_read_and_its_absence_is_not_an_error() {
    let served = r#"{"service":"registry","version":"0.1.0","commit":null,"contracts":["weforge-registry-v1"],"later":1}"#;
    match wire::classify_discovery(200, served.as_bytes()) {
        Reply::Ok(Some(discovery)) => assert!(discovery.serves(registry_api::CONTRACT)),
        other => panic!("{other:?}"),
    }
    for (status, body) in [
        (404, "Not Found"),
        (
            404,
            r#"{"error":{"code":"invalid-request","message":"no","retryable":false}}"#,
        ),
        (200, "{}"),
        (200, "not JSON"),
        (
            200,
            r#"{"service":"registry","version":"0","commit":null,"contracts":"weforge-registry-v1"}"#,
        ),
        (
            200,
            r#"{"service":"registry","version":"0","commit":null,"contracts":[1]}"#,
        ),
    ] {
        assert_eq!(
            wire::classify_discovery(status, body.as_bytes()),
            Reply::Ok(None),
            "{status} {body}"
        );
    }
    let oversized = format!(
        r#"{{"contracts":[],"x":"{}"}}"#,
        "x".repeat(wire::MAX_BODY_BYTES)
    );
    assert_eq!(
        wire::classify_discovery(200, oversized.as_bytes()),
        Reply::Ok(None)
    );
    assert!(matches!(
        wire::classify_discovery(
            503,
            br#"{"error":{"code":"busy","message":"full","retryable":true}}"#
        ),
        Reply::Wait { .. }
    ));
    assert!(matches!(
        wire::classify_discovery(502, b"bad gateway"),
        Reply::Transport { .. }
    ));
    assert!(matches!(
        wire::classify_discovery(204, b""),
        Reply::Broken { .. }
    ));
}
