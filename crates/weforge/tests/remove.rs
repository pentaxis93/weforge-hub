#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, path::Path};

use support::{
    Fixture, create_profile,
    registry::{self, Script, StubRegistry},
};
use weforge::{cli::RemoveRequest, remove, report::ErrorCode};

const RID: &str = "rad:zp3u5PhN9wrNpsGCwfkeedq6MYc";
const STORAGE_ID: &str = "zp3u5PhN9wrNpsGCwfkeedq6MYc";

fn response(status: u16, body: String) -> Script {
    Script::Respond { status, body }
}
fn status(registered: bool, pending: Option<bool>) -> Script {
    response(
        200,
        registry::status_body(registered, pending, None, "https://seed.example/repo"),
    )
}
fn request(yes: bool) -> RemoveRequest {
    RemoveRequest {
        rid: Some(RID.into()),
        yes,
        json: false,
        timeout: None,
    }
}
fn environment(f: &Fixture, stub: &StubRegistry) -> weforge::setup::Environment {
    if !f.home.join(".radicle").exists() {
        create_profile(&f.home.join(".radicle"), "alice", None);
    }
    let mut env = f.env();
    env.registry = Some(stub.config());
    env
}
fn configure_cli(f: &Fixture, stub: &StubRegistry) {
    fs::write(
        f.registry_config(),
        serde_json::json!({
            "version": 1, "url": stub.url(), "seed_nid": registry::RECEIVER_NID,
            "seed_address": "127.0.0.1:8776"
        })
        .to_string(),
    )
    .unwrap();
    if !f.home.join(".radicle").exists() {
        create_profile(&f.home.join(".radicle"), "alice", None);
    }
}
fn git_ok(f: &Fixture, path: &Path, args: &[&str]) {
    let out = f.git(path, args);
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn removing_an_unregistered_repository_reports_not_registered() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| status(false, None));
    let mut env = environment(&f, &stub);
    let removed = remove::run(&request(false), &mut env).unwrap();
    assert_eq!(removed.report.status, "not_registered");
    assert_eq!(removed.exit, conventions::Exit::Done);
    assert_eq!(stub.count("GET"), 1);
    assert_eq!(stub.count("POST"), 0);
}

#[test]
fn a_delegate_removes_a_registered_repository_with_yes() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let info = create_profile(&profile, "alice", None);
    let key_before = fs::read(profile.join("keys/radicle")).unwrap();
    let config_path = profile.join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["node"]["connect"]
        .as_array_mut()
        .unwrap()
        .push(format!("{}@127.0.0.1:8776", registry::RECEIVER_NID).into());
    fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let config_before = fs::read(&config_path).unwrap();
    let mut gets = 0;
    let nid = info.did.trim_start_matches("did:key:").to_owned();
    let stub = StubRegistry::start(move |r| match r.method.as_str() {
        "GET" => {
            gets += 1;
            match gets {
                1 | 2 => status(true, None),
                3 => status(false, Some(false)),
                _ => status(false, None),
            }
        }
        "POST" => response(201, registry::challenge_body(1)),
        "DELETE" => response(200, registry::removed_body(RID, &nid, true)),
        _ => panic!("unexpected request"),
    });
    let mut env = f.env();
    env.registry = Some(stub.config());
    let removed = remove::run(&request(true), &mut env).unwrap();
    assert_eq!(removed.report.status, "removed");
    assert_eq!(removed.exit, conventions::Exit::Done);
    assert!(
        stub.requests()
            .iter()
            .find(|r| r.method == "DELETE")
            .unwrap()
            .header("Authorization")
            .is_some()
    );
    assert_eq!(fs::read(profile.join("keys/radicle")).unwrap(), key_before);
    assert_eq!(fs::read(config_path).unwrap(), config_before);
}

#[test]
fn a_non_delegate_is_told_to_use_a_delegate_key() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|r| match r.method.as_str() {
        "GET" => status(true, None),
        "POST" => response(201, registry::challenge_body(1)),
        "DELETE" => response(403, registry::error_body("not-delegate", false)),
        _ => panic!("unexpected request"),
    });
    let mut env = environment(&f, &stub);
    let nid = fs::read_to_string(f.home.join(".radicle/.test-nid")).unwrap();
    let error = remove::run(&request(true), &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::PublicUnavailable);
    assert!(error.message.contains(&nid));
    let report = error.report();
    assert_eq!(report.status, "error");
    assert_eq!(report.rid.as_deref(), Some(RID));
}

#[test]
fn confirmation_is_required_without_a_terminal() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| status(true, None));
    let mut env = environment(&f, &stub);
    let error = remove::run(&request(false), &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert_eq!(error.exit(), conventions::Exit::Usage);
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn json_output_requires_yes_even_at_a_terminal() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| status(true, None));
    let mut env = environment(&f, &stub);
    env.interactive = true;
    let mut req = request(false);
    req.json = true;
    let error = remove::run(&req, &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn remove_without_a_rid_needs_a_radicle_checkout() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| panic!("no registry request expected"));
    let mut env = environment(&f, &stub);
    let mut req = request(true);
    req.rid = None;
    let error = remove::run(&req, &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotGit);
    git_ok(&f, &f.parent, &["init"]);
    let error = remove::run(&req, &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(error.message.contains("remote.rad.url"));
    assert!(stub.requests().is_empty());
}

#[test]
fn the_checkout_selects_its_repository() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| status(false, None));
    let mut env = environment(&f, &stub);
    git_ok(&f, &f.parent, &["init"]);
    git_ok(
        &f,
        &f.parent,
        &["config", "remote.rad.url", &format!("rad://{STORAGE_ID}")],
    );
    fs::create_dir_all(f.home.join(".radicle/storage").join(STORAGE_ID)).unwrap();
    let mut req = request(false);
    req.rid = None;
    let removed = remove::run(&req, &mut env).unwrap();
    assert_eq!(removed.report.path.as_deref(), Some(f.parent.as_path()));
    assert_eq!(
        stub.requests()[0].path(),
        format!("/registry/v1/repositories/{RID}")
    );
}

#[test]
fn a_non_canonical_rid_is_invalid_input() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| panic!("no registry request expected"));
    let mut env = environment(&f, &stub);
    for rid in ["did:key:z6Mkbad", STORAGE_ID, "rad:zzz"] {
        let mut req = request(true);
        req.rid = Some(rid.into());
        let error = remove::run(&req, &mut env).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidInput, "{rid}");
    }
    assert!(stub.requests().is_empty());
}

#[test]
fn a_timeout_is_incomplete_with_a_resume_command() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| status(true, Some(false)));
    let mut env = environment(&f, &stub);
    let mut req = request(true);
    req.timeout = Some("100ms".into());
    let error = remove::run(&req, &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    assert_eq!(report.rid.as_deref(), Some(RID));
    let resume = report.resume.unwrap();
    assert_eq!(resume.cwd, f.parent);
    assert_eq!(resume.argv, ["weforge", "remove", "--yes", RID]);
}

#[test]
fn a_lookup_timeout_does_not_skip_confirmation_on_resume() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| response(503, registry::error_body("busy", true)));
    let mut env = environment(&f, &stub);
    let mut req = request(false);
    req.timeout = Some("100ms".into());
    let error = remove::run(&req, &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolFailed);
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    assert_eq!(report.resume.unwrap().argv, ["weforge", "remove", RID]);
}

#[test]
fn the_retired_variable_is_refused() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| panic!("no registry request expected"));
    let mut env = environment(&f, &stub);
    env.retired_seed_config = true;
    let error = remove::run(&request(true), &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(error.message.contains("WEFORGE_REGISTRY_CONFIG"));
    assert!(stub.requests().is_empty());
}

#[test]
fn pressing_enter_at_the_prompt_cancels() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| status(true, None));
    configure_cli(&f, &stub);
    let (exit, output) = support::terminal(&f, &["remove", RID], b"\n");
    assert_eq!(exit, 1, "{output}");
    assert!(
        output.contains("Remove it from the seed? [y/N]"),
        "{output}"
    );
    assert!(output.contains("Status: cancelled"), "{output}");
    assert_eq!(stub.count("POST"), 0);
    assert_eq!(stub.count("DELETE"), 0);
}

/// Declining at the prompt for an unregistered repository whose `pending`
/// is `unverified`, as `status` gives it, prints `first_line` and `declined`
/// and sends nothing.
fn declining_pending_work_sends_nothing(unverified: bool, first_line: &str, declined: &str) {
    let f = Fixture::new();
    let stub = StubRegistry::start(move |_| status(false, Some(unverified)));
    configure_cli(&f, &stub);
    let (exit, output) = support::terminal(&f, &["remove", RID], b"\n");
    assert_eq!(exit, 1, "{output}");
    let host = stub.config().host().to_owned();
    assert!(
        output.contains(&first_line.replace("{host}", &host)),
        "{output}"
    );
    assert!(
        output.contains("Remove it from the seed? [y/N]"),
        "{output}"
    );
    assert!(output.contains("Status: cancelled"), "{output}");
    assert!(output.contains(declined), "{output}");
    assert_eq!(stub.count("POST"), 0);
    assert_eq!(stub.count("DELETE"), 0);
}

#[test]
fn declining_removal_of_a_pending_registration_leaves_it_unchanged() {
    declining_pending_work_sends_nothing(
        true,
        &format!("The WeForge seed ({{host}}) has a registration of {RID} in progress."),
        &format!("Nothing was sent; the WeForge seed's registration of {RID} is unchanged."),
    );
}

#[test]
fn declining_while_the_seed_removes_its_copy_says_so() {
    declining_pending_work_sends_nothing(
        false,
        &format!("The WeForge seed ({{host}}) is already removing its copy of {RID}."),
        &format!("Nothing was sent; the WeForge seed is still removing its copy of {RID}."),
    );
}

#[test]
fn answering_yes_at_the_prompt_removes() {
    let f = Fixture::new();
    let info = create_profile(&f.home.join(".radicle"), "alice", None);
    let nid = info.did.trim_start_matches("did:key:").to_owned();
    let mut gets = 0;
    let stub = StubRegistry::start(move |r| match r.method.as_str() {
        "GET" => {
            gets += 1;
            status(gets <= 2, None)
        }
        "POST" => response(201, registry::challenge_body(1)),
        "DELETE" => response(200, registry::removed_body(RID, &nid, true)),
        _ => panic!("unexpected request"),
    });
    configure_cli(&f, &stub);
    let (exit, output) = support::terminal(&f, &["remove", RID], b"y\n");
    assert_eq!(exit, 0, "{output}");
    assert!(output.contains("Status: removed"), "{output}");
}

#[test]
fn remove_help_lists_yes_and_no_override() {
    let f = Fixture::new();
    let out = f.cli(&["remove", "--help"]);
    assert!(out.status.success(), "{out:?}");
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("--yes"));
    assert!(!help.contains("WEFORGE_REGISTRY_CONFIG"));
}
