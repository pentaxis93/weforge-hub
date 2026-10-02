#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use weforge::registry::{
    sign::{self, RequestSigner},
    wire::{self, Action, Challenge, PredicateCode, Reply, Verification},
};

const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const OID: &str = "0123456789abcdef0123456789abcdef01234567";
const URL: &str = "https://h/nodes/h/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

fn challenge() -> Challenge {
    HEX.parse().unwrap()
}
fn json(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}
fn unlisted() -> serde_json::Value {
    serde_json::json!({"listed":false,"added_at":null,"pending":null,"seeding":null,"delegates":[],"target":null,"url":URL})
}
fn listed() -> serde_json::Value {
    serde_json::json!({"listed":true,"added_at":"2026-09-26T00:00:00Z","pending":{"requested_at":"2026-09-26T00:00:00Z","unverified":true},"seeding":{"policy":"allow","scope":"all"},"delegates":[{"nid":NID,"branches":{"refs/heads/main":OID}}],"target":{"verification":"verified","error_code":null},"url":URL})
}
fn broken<T: std::fmt::Debug>(reply: &Reply<T>) {
    assert!(matches!(reply, Reply::Broken { .. }), "{reply:?}");
}

#[test]
fn signed_text_matches_the_contract_example_byte_for_byte() {
    assert_eq!(
        wire::signed_text("seed.weforge.build", Action::Add, RID, &challenge()),
        format!(
            "weforge-registry-v1\nhost seed.weforge.build\naction add\nrid {RID}\nchallenge {HEX}\n"
        )
        .into_bytes()
    );
    assert_eq!(
        wire::signed_text("127.0.0.1", Action::Remove, RID, &challenge()),
        format!("weforge-registry-v1\nhost 127.0.0.1\naction remove\nrid {RID}\nchallenge {HEX}\n")
            .into_bytes()
    );
}

#[test]
fn challenges_are_exactly_64_lowercase_hex_digits() {
    assert_eq!(challenge().to_string(), HEX);
    assert_eq!(
        Challenge::from_bytes([0xab; 32]).to_string(),
        "ab".repeat(32)
    );
    for invalid in [
        HEX.to_uppercase(),
        HEX[..63].to_owned(),
        format!("{HEX}0"),
        HEX.replace('9', "g"),
        String::new(),
    ] {
        assert!(invalid.parse::<Challenge>().is_err(), "{invalid}");
    }
}

#[test]
fn the_header_has_the_exact_grammar_and_limit() {
    assert_eq!(
        wire::authorization(&challenge(), "AQID").unwrap(),
        format!("WeForge-SSHSIG challenge=\"{HEX}\", signature=\"AQID\"")
    );
    let fixed = "WeForge-SSHSIG challenge=\"\", signature=\"\"".len() + 64;
    assert!(wire::authorization(&challenge(), &"A".repeat(2048 - fixed)).is_some());
    assert!(wire::authorization(&challenge(), &"A".repeat(2048 - fixed + 1)).is_none());
}

#[test]
fn the_status_query_is_form_encoded_in_contract_order() {
    for branch in [
        "refs/heads/main",
        "refs/heads/a+b",
        "refs/heads/a&b=c",
        "refs/heads/100%",
        "refs/heads/#1",
        "refs/heads/with space",
        "refs/heads/zweig-ä",
    ] {
        let query = wire::status_query(NID, branch, &"0".repeat(40));
        assert!(query.starts_with("creator_nid="), "{query}");
        let parsed = reqwest::Url::parse(&format!("http://q.invalid/?{query}")).unwrap();
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("creator_nid".into(), NID.into()),
                ("branch".into(), branch.into()),
                ("initial_commit".into(), "0".repeat(40))
            ]
        );
    }
    assert!(wire::status_query(NID, "refs/heads/a+b", &"0".repeat(40)).contains("a%2Bb"));
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn every_success_shape_is_accepted() {
    assert_eq!(
        wire::classify_challenge(
            201,
            &json(&serde_json::json!({"challenge":HEX,"expires_in":60}))
        ),
        Reply::Ok(challenge())
    );
    assert_eq!(
        wire::classify_add(
            200,
            &json(&serde_json::json!({"rid":RID,"signer":NID,"listed":true,"added":true})),
            RID,
            NID
        ),
        Reply::Ok(wire::Added { added: true })
    );
    assert_eq!(
        wire::classify_remove(
            200,
            &json(&serde_json::json!({"rid":RID,"signer":NID,"listed":false,"removed":false})),
            RID,
            NID
        ),
        Reply::Ok(wire::Removed { removed: false })
    );
    assert_eq!(
        wire::classify_status(200, &json(&unlisted()), false),
        Reply::Ok(wire::Status {
            listed: false,
            added_at: None,
            pending: None,
            seeding: None,
            delegates: vec![],
            target: None,
            url: URL.into()
        })
    );
    let Reply::Ok(status) = wire::classify_status(200, &json(&listed()), true) else {
        panic!("listed status refused")
    };
    assert!(status.listed);
    assert_eq!(status.added_at.as_deref(), Some("2026-09-26T00:00:00Z"));
    assert_eq!(
        status.pending,
        Some(wire::Pending {
            requested_at: "2026-09-26T00:00:00Z".into(),
            unverified: true
        })
    );
    assert_eq!(
        status.seeding,
        Some(wire::Seeding {
            policy: wire::SeedingPolicy::Allow,
            scope: wire::SeedingScope::All
        })
    );
    assert_eq!(
        status.delegates,
        vec![wire::Delegate {
            nid: NID.into(),
            branches: BTreeMap::from([("refs/heads/main".into(), OID.into())])
        }]
    );
    assert_eq!(
        status.target,
        Some(wire::TargetResult {
            verification: Verification::Verified,
            error_code: None
        })
    );
    assert_eq!(status.url, URL);
    for (code, variant) in [
        ("content-unavailable", PredicateCode::ContentUnavailable),
        ("content-invalid", PredicateCode::ContentInvalid),
        (
            "unsupported-external-objects",
            PredicateCode::UnsupportedExternalObjects,
        ),
        ("identity-mismatch", PredicateCode::IdentityMismatch),
        ("target-not-in-branch", PredicateCode::TargetNotInBranch),
        ("not-public", PredicateCode::NotPublic),
        ("timeout", PredicateCode::Timeout),
        ("unsafe-storage", PredicateCode::UnsafeStorage),
        (
            "identity-inspection-failed",
            PredicateCode::IdentityInspectionFailed,
        ),
        ("git-command-failed", PredicateCode::GitCommandFailed),
        ("operation-failed", PredicateCode::OperationFailed),
    ] {
        let mut body = listed();
        body["target"] = serde_json::json!({"verification":"failed","error_code":code});
        let Reply::Ok(status) = wire::classify_status(200, &json(&body), true) else {
            panic!("failed target {code} refused")
        };
        assert_eq!(
            status.target,
            Some(wire::TargetResult {
                verification: Verification::Failed,
                error_code: Some(variant.clone())
            })
        );
        assert_eq!(variant.as_str(), code);
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn each_success_shape_rejects_extra_missing_duplicated_and_mistyped_members() {
    let shapes = [
        (201, serde_json::json!({"challenge":HEX,"expires_in":60})),
        (
            200,
            serde_json::json!({"rid":RID,"signer":NID,"listed":true,"added":true}),
        ),
        (
            200,
            serde_json::json!({"rid":RID,"signer":NID,"listed":false,"removed":false}),
        ),
        (200, unlisted()),
    ];
    let check = |index: usize, status: u16, bytes: &[u8]| match index {
        0 => broken(&wire::classify_challenge(status, bytes)),
        1 => broken(&wire::classify_add(status, bytes, RID, NID)),
        2 => broken(&wire::classify_remove(status, bytes, RID, NID)),
        _ => broken(&wire::classify_status(status, bytes, false)),
    };
    for (index, (status, body)) in shapes.iter().enumerate() {
        let object = body.as_object().unwrap();
        let mut extra = body.clone();
        extra["x"] = 1.into();
        check(index, *status, &json(&extra));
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
    for (key, other) in [("rid", "other"), ("signer", "other"), ("listed", "false")] {
        let mut add = shapes[1].1.clone();
        add[key] = if key == "listed" {
            serde_json::json!(false)
        } else {
            serde_json::json!(other)
        };
        broken(&wire::classify_add(200, &json(&add), RID, NID));
        let mut remove = shapes[2].1.clone();
        remove[key] = if key == "listed" {
            serde_json::json!(true)
        } else {
            serde_json::json!(other)
        };
        broken(&wire::classify_remove(200, &json(&remove), RID, NID));
    }
    let mut body = unlisted();
    body["listed"] = true.into();
    broken(&wire::classify_status(200, &json(&body), false));
    broken(&wire::classify_status(200, &json(&unlisted()), true));
    broken(&wire::classify_status(200, &json(&listed()), false));
    for target in [
        serde_json::json!({"verification":"verified","error_code":"timeout"}),
        serde_json::json!({"verification":"failed","error_code":null}),
        serde_json::json!({"verification":"failed","error_code":"unknown"}),
    ] {
        let mut body = listed();
        body["target"] = target;
        broken(&wire::classify_status(200, &json(&body), true));
    }
    for path in ["pending", "seeding", "delegates", "target"] {
        let mut body = listed();
        if path == "delegates" {
            body[path][0]["x"] = 1.into();
        } else {
            body[path]["x"] = 1.into();
        }
        broken(&wire::classify_status(200, &json(&body), true));
    }
    broken(&wire::classify_challenge(200, &json(&shapes[0].1)));
    broken(&wire::classify_status(204, &json(&unlisted()), false));
}

fn error(code: &str, retryable: bool) -> Vec<u8> {
    json(&serde_json::json!({"error":{"code":code,"message":"m\u{1b}[31m","retryable":retryable}}))
}

#[test]
fn every_error_table_row_maps_to_its_reply() {
    let rows = [
        (401, "invalid-challenge", true, "rechallenge"),
        (409, "unverified-add", true, "wait"),
        (409, "reconciliation-pending", true, "wait"),
        (503, "busy", true, "wait"),
        (503, "ledger-contention", true, "wait"),
        (503, "ledger-failed", true, "wait"),
        (503, "lock-failed", true, "wait"),
        (503, "inspection-unavailable", true, "wait"),
        (503, "identity-inspection-failed", true, "wait"),
        (503, "policy-read-failed", true, "wait"),
        (503, "policy-apply-failed", true, "wait"),
        (503, "fetch-incomplete", true, "wait"),
        (503, "radicle-command-failed", true, "wait"),
        (503, "radicle-command-timeout", true, "wait"),
        (503, "git-command-failed", true, "wait"),
        (503, "superseded", true, "wait"),
        (503, "storage-failed", true, "wait"),
        (503, "operation-failed", true, "wait"),
        (503, "interrupted", true, "wait"),
        (403, "not-delegate", false, "refused"),
        (401, "bad-signature", false, "broken"),
        (400, "invalid-request", false, "broken"),
        (400, "invalid-rid", false, "broken"),
        (400, "invalid-target", false, "broken"),
        (404, "invalid-request", false, "broken"),
        (405, "invalid-request", false, "broken"),
        (500, "unsupported-schema", false, "refused"),
        (500, "corrupt-state", false, "refused"),
        (500, "unsafe-storage", false, "refused"),
        (500, "invalid-option", false, "refused"),
        (500, "invalid-input", false, "refused"),
        (500, "invalid-json", false, "refused"),
        (500, "invalid-schema", false, "refused"),
        (500, "invalid-nid", false, "refused"),
        (500, "invalid-host", false, "refused"),
    ];
    for (status, code, retryable, kind) in rows {
        let body = error(code, retryable);
        let reply = wire::classify_add(status, &body, RID, NID);
        match (kind, reply) {
            ("wait", Reply::Wait { code: actual }) if actual == code => {}
            (
                "refused",
                Reply::Refused {
                    code: actual,
                    message,
                },
            ) if actual == code && message == "m[31m" => {}
            ("rechallenge", Reply::Rechallenge) | ("broken", Reply::Broken { .. }) => {}
            (kind, other) => panic!("{status} {code} expected {kind}: {other:?}"),
        }
        if code == "busy" || code == "not-delegate" || code == "invalid-challenge" {
            assert!(matches!(
                wire::classify_remove(status, &body, RID, NID),
                Reply::Wait { .. } | Reply::Refused { .. } | Reply::Rechallenge
            ));
            assert!(matches!(
                wire::classify_challenge(status, &body),
                Reply::Wait { .. } | Reply::Refused { .. } | Reply::Rechallenge
            ));
        }
    }
}

#[test]
fn mismatched_status_code_and_retryable_combinations_are_violations() {
    for (status, code, retryable) in [
        (401, "invalid-challenge", false),
        (500, "busy", true),
        (409, "not-delegate", false),
        (500, "not-delegate", false),
        (500, "invalid-rid", false),
        (503, "corrupt-state", true),
        (409, "unverified-add", false),
        (503, "teapot", true),
    ] {
        broken(&wire::classify_add(
            status,
            &error(code, retryable),
            RID,
            NID,
        ));
    }
    assert_eq!(
        wire::classify_add(403, &error("not-delegate", false), RID, NID),
        Reply::Refused {
            code: "not-delegate".into(),
            message: "m[31m".into(),
        }
    );
    for body in [
        b"{\"error\":{\"code\":\"not-delegate\",\"message\":\"m\",\"retryable\":false},\"x\":1}".to_vec(),
        b"{\"error\":{\"code\":\"not-delegate\",\"message\":\"m\",\"retryable\":false,\"x\":1}}".to_vec(),
        b"{\"error\":{\"code\":\"not-delegate\",\"code\":\"not-delegate\",\"message\":\"m\",\"retryable\":false}}".to_vec(),
    ] {
        broken(&wire::classify_add(403, &body, RID, NID));
    }
}

#[test]
fn status_never_asks_for_a_new_challenge() {
    broken(&wire::classify_status(
        401,
        &error("invalid-challenge", true),
        false,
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
                matches!(wire::classify_add(status, &body, RID, NID), Reply::Transport { detail } if detail == format!("HTTP {status} without a registry response"))
            );
        }
    }
    for status in [500, 404] {
        broken(&wire::classify_add(
            status,
            b"<html>bad gateway</html>",
            RID,
            NID,
        ));
    }
    broken(&wire::classify_add(302, b"", RID, NID));
}

#[test]
fn sanitize_message_strips_controls_and_bounds_length() {
    assert_eq!(wire::sanitize_message("a\u{7}b\nc"), "abc");
    assert_eq!(wire::sanitize_message(&"x".repeat(1000)), "x".repeat(300));
}

struct KeySigner(ssh_key::PrivateKey);
impl RequestSigner for KeySigner {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.0.public_key().key_data().ed25519().unwrap().0
    }
    fn sign_before(&self, message: &[u8], _: Instant) -> Result<[u8; 64], weforge::report::Error> {
        use radicle::crypto::signature::Signer as _;
        let signature: ssh_key::Signature = self.0.try_sign(message).unwrap();
        Ok(signature.as_bytes().try_into().unwrap())
    }
}

#[test]
fn a_registry_signature_verifies_with_ssh_keygen_and_matches_its_encoding() {
    let temp = tempfile::Builder::new()
        .prefix("wf-")
        .tempdir_in("/tmp")
        .unwrap();
    let profile_path = temp.path().join("rad");
    let mut seed = [0; 32];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut seed)
        .unwrap();
    let profile = radicle::Profile::init(
        radicle::profile::Home::new(&profile_path).unwrap(),
        "alice".parse().unwrap(),
        None,
        radicle::crypto::Seed::new(seed),
    )
    .unwrap();
    let signer = KeySigner(
        ssh_key::PrivateKey::read_openssh_file(&profile_path.join("keys/radicle")).unwrap(),
    );
    let header = sign::authorization(
        &signer,
        "seed.weforge.build",
        Action::Add,
        RID,
        &challenge(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(header.len() <= 2048);
    assert_eq!(sign::signer_nid(&signer), profile.public_key.to_human());
    let base64 = header
        .split("signature=\"")
        .nth(1)
        .unwrap()
        .trim_end_matches('"');
    let sig = temp.path().join("sig");
    let msg = temp.path().join("msg");
    let allowed = temp.path().join("allowed_signers");
    fs::write(
        &sig,
        format!(
            "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
            base64
                .as_bytes()
                .chunks(70)
                .map(|chunk| std::str::from_utf8(chunk).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
        ),
    )
    .unwrap();
    let text = wire::signed_text("seed.weforge.build", Action::Add, RID, &challenge());
    fs::write(&msg, &text).unwrap();
    fs::write(
        &allowed,
        format!(
            "{} {}\n",
            sign::signer_nid(&signer),
            signer.0.public_key().to_openssh().unwrap()
        ),
    )
    .unwrap();
    let verify = |namespace: &str, message: &[u8]| {
        Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f"])
            .arg(&allowed)
            .args(["-I", &sign::signer_nid(&signer), "-n", namespace, "-s"])
            .arg(&sig)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(message)?;
                child.wait()
            })
            .unwrap()
            .success()
    };
    assert!(verify(wire::NAMESPACE, &text));
    assert!(!verify("other", &text));
    assert!(!verify(wire::NAMESPACE, b"changed message"));
    let output = Command::new("ssh-keygen")
        .args(["-Y", "sign", "-f"])
        .arg(profile_path.join("keys/radicle"))
        .args(["-n", wire::NAMESPACE])
        .arg(&msg)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let pem = fs::read_to_string(temp.path().join("msg.sig")).unwrap();
    let body = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<String>();
    assert_eq!(body, base64);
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
        RID,
        &challenge(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert_eq!(error.code.as_str(), "credential_required");
    assert!(error.message.contains("locked"));
}
