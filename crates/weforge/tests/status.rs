#![allow(clippy::unwrap_used)]

//! `weforge status` against the stub registry, which serves the discovery
//! document and the registry's status, and here also `WeForge` Pages' status
//! documents under `/status/` and `WeForge` releases' under `/releases/`.

mod support;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use support::{
    Fixture,
    registry::{self, Script, StubRegistry},
};
use weforge::{
    cli::StatusRequest,
    report::{ErrorCode, Report, render},
    status,
};

const RID: &str = "rad:zp3u5PhN9wrNpsGCwfkeedq6MYc";
const DERIVED: &str = "zp3u5phn9wrnpsgcwfkeedq6myc.weforge.page";
const HOLDER: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const TIP: &str = "8fa0b0e5b1f3c0d4e6a7b8c9d0e1f2a3b4c5d6e7";
const RUN: &str = "2026-10-30T18:20:11Z";
const FRESH: &str = "2999-01-01T00:00:00Z";
const URL: &str = "https://weforge.build/nodes/seed.weforge.build/rad:zp3u5PhN9wrNpsGCwfkeedq6MYc";
const TAG: &str = "5c1f0e2d3b4a59687766554433221100ffeeddcc";
const CID: &str = "bafkr4ihkr4ld3m4gqkjf4reryxsy2s5tkbxprqkow6fin2iiyvreuzzab4";
const FETCHING: &str = "https://ci.example.com/linux-arm64 answered HTTP 503";
const TOO_LARGE: &str = "the file is larger than the 256 MiB a file may hold";
const UNTAKEN: &str = "release 3f2a: its tag v0.3.0 is not a canonical reference";

fn request(timeout: Option<&str>) -> StatusRequest {
    StatusRequest {
        rid: Some(RID.into()),
        json: true,
        timeout: timeout.map(Into::into),
    }
}

fn name(name: &str, kind: &str, state: &str, tip: Option<&str>, reason: Option<&str>) -> Value {
    json!({"name": name, "kind": kind, "state": state, "tip": tip, "reason": reason})
}

fn serving(host: &str, kind: &str) -> Value {
    name(host, kind, "serving", Some(TIP), None)
}

fn document(names: &[Value], stale_after: &str) -> String {
    json!({"schema_version": 1, "rid": RID, "run": RUN, "stale_after": stale_after,
           "declared": true, "names": names, "notes": []})
    .to_string()
}

/// A seed whose registry answers `registered` and whose Pages answers each
/// status document with `pages`.
fn seed(registered: bool, pages: impl Fn() -> Script + Send + 'static) -> StubRegistry {
    StubRegistry::start(move |request| {
        if request.path().starts_with("/status/") {
            pages()
        } else {
            Script::Respond {
                status: 200,
                body: registry::status_body(registered, None, URL),
            }
        }
    })
}

/// The stub's own `/status/` directory, as a seed would advertise Pages'.
fn status_address(stub: &StubRegistry) -> String {
    stub.url().replace("/registry/v1", "/status/")
}

fn advertise(stub: &StubRegistry, address: &str) {
    let body = json!({"service": "registry", "version": "0.2.0", "commit": null,
                      "contracts": [registry_api::CONTRACT],
                      "services": {"pages": {"status": address}}})
    .to_string();
    stub.script_discovery(move |_| Script::Respond {
        status: 200,
        body: body.clone(),
    });
}

/// A releases document with a served version and a held one, whose files
/// are serving, pending and skipped.
fn releases_document(stale_after: &str) -> Value {
    let file = |name: &str, size: Option<u64>, state: &str, reason: Option<&str>| json!({"name": name, "cid": CID, "size": size, "state": state, "reason": reason});
    let version = |version: &str, files: Vec<Value>| {
        json!({"version": version, "candidate": false, "tag": TAG,
               "refs": [format!("refs/tags/v{version}")], "commit": TIP, "files": files})
    };
    json!({"schema_version": 1, "rid": RID, "run": RUN, "stale_after": stale_after,
    "declared": true, "names": [], "notes": [UNTAKEN],
    "releases": {
        "latest": "0.1.0",
        "held": [{"version": "0.2.0", "reason": "linux-arm64 is pending"}],
        "bytes": 12_582_912, "quota_bytes": 1_073_741_824,
        "file_quota_bytes": 268_435_456,
        "versions": [
            version("0.1.0", vec![file("version", Some(412), "serving", None)]),
            version("0.2.0", vec![
                file("linux-arm64", None, "pending", Some(FETCHING)),
                file("setup.exe", Some(300_000_000), "skipped", Some(TOO_LARGE)),
            ]),
        ]}})
}

/// A seed whose registry answers `registered`, whose Pages answers each
/// status document with `pages` and whose releases service answers each
/// with `releases`, and which advertises both.
fn seed_with_releases(
    pages: impl Fn() -> Script + Send + 'static,
    releases: impl Fn() -> Script + Send + 'static,
) -> StubRegistry {
    let stub = StubRegistry::start(move |request| {
        if request.path().starts_with("/status/") {
            pages()
        } else if request.path().starts_with("/releases/") {
            releases()
        } else {
            Script::Respond {
                status: 200,
                body: registry::status_body(true, None, URL),
            }
        }
    });
    let body = json!({"service": "registry", "version": "0.2.0", "commit": null,
                      "contracts": [registry_api::CONTRACT],
                      "services": {"pages": {"status": status_address(&stub)},
                                   "releases": {"status": stub.url().replace("/registry/v1", "/releases/")}}})
    .to_string();
    stub.script_discovery(move |_| Script::Respond {
        status: 200,
        body: body.clone(),
    });
    stub
}

fn respond(body: String) -> impl Fn() -> Script + Send + 'static {
    move || Script::Respond {
        status: 200,
        body: body.clone(),
    }
}

fn run(
    f: &Fixture,
    stub: &StubRegistry,
    request: &StatusRequest,
) -> Result<Report, weforge::report::Error> {
    let mut env = f.env();
    env.registry = Some(stub.config());
    status::run(request, &mut env)
}

fn value(report: &Report) -> Value {
    serde_json::to_value(report).unwrap()
}

fn status_requests(stub: &StubRegistry) -> Vec<String> {
    stub.requests()
        .into_iter()
        .filter(|request| request.path().starts_with("/status/"))
        .map(|request| request.path().to_owned())
        .collect()
}

#[test]
fn a_held_label_is_reported_serving() {
    let f = Fixture::new();
    let names = [
        serving(DERIVED, "derived"),
        serving("docs.weforge.page", "label"),
        serving("pentaxis93.dev", "domain"),
    ];
    let stub = seed(true, respond(document(&names, FRESH)));
    advertise(&stub, &status_address(&stub));

    let report = run(&f, &stub, &request(None)).unwrap();
    let json = value(&report);

    assert_eq!(json["status"], "ready");
    assert_eq!(json["registered"], true);
    assert_eq!(json["rid"], RID);
    assert_eq!(json["path"], Value::Null);
    assert_eq!(
        json["services"],
        json!({"pages": {"run": RUN, "stale_after": FRESH, "declared": true,
                         "names": names, "notes": []}})
    );
    assert_eq!(json["warnings"], json!([]));
    assert_eq!(json["next_steps"], json!([]));
    assert_eq!(status_requests(&stub), [format!("/status/{RID}.json")]);
    let text = serde_json::to_string(&report).unwrap();
    assert!(
        text.starts_with(&format!(
            "{{\"schema_version\":1,\"status\":\"ready\",\"path\":null,\"rid\":\"{RID}\",\
             \"registered\":true,\"services\":{{\"pages\":{{\"run\":\"{RUN}\",\
             \"stale_after\":\"{FRESH}\",\"declared\":true,\"names\":[{{\"name\":\"{DERIVED}\""
        )),
        "{text}"
    );
    assert!(
        text.ends_with("\"warnings\":[],\"error\":null,\"resume\":null,\"next_steps\":[]}"),
        "{text}"
    );
}

#[test]
fn a_refused_label_gives_its_reason_and_the_next_step() {
    let f = Fixture::new();
    let reason = format!("the label docs is held by {HOLDER}");
    let names = [
        serving(DERIVED, "derived"),
        name("docs.weforge.page", "label", "skipped", None, Some(&reason)),
    ];
    let stub = seed(true, respond(document(&names, FRESH)));
    advertise(&stub, &status_address(&stub));

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(json["status"], "ready");
    assert_eq!(
        json["services"]["pages"]["names"][1]["reason"],
        reason.as_str()
    );
    assert_eq!(
        json["next_steps"],
        json!([format!(
            "docs.weforge.page is not served: {reason}. Choose another label in .weforge/pages.toml."
        )])
    );
}

#[test]
fn every_state_and_note_gives_its_step() {
    let f = Fixture::new();
    let body = json!({"schema_version": 1, "rid": RID, "run": RUN, "stale_after": FRESH,
                      "declared": false,
                      "names": [
                          name(DERIVED, "derived", "pending", None, None),
                          name("a.example", "domain", "skipped", None,
                               Some("no _git-pages-repository record")),
                          name("b.example", "domain", "kept", Some(TIP),
                               Some("no canonical pages branch; its sites are kept")),
                          name("c.example", "domain", "failed", None, Some("HTTP 500")),
                      ],
                      "notes": ["pages.toml is not valid TOML; the site is off"]})
    .to_string();
    let stub = seed(true, respond(body));
    advertise(&stub, &status_address(&stub));

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(
        json["next_steps"],
        json!([
            format!(
                "{RID} does not turn WeForge Pages on; commit .weforge/pages.toml with enabled = true beside .weforge/config.toml on the default branch to publish its site."
            ),
            format!(
                "{DERIVED} is being updated; run weforge status again after WeForge Pages' next poll."
            ),
            format!(
                "a.example is not served: no _git-pages-repository record. Check its entry in .weforge/pages.toml and its _git-pages-repository TXT record, which names {RID}."
            ),
            "b.example is kept as it was: no canonical pages branch; its sites are kept.",
            "c.example failed: HTTP 500. WeForge Pages tries again on its next poll.",
            "WeForge Pages: pages.toml is not valid TOML; the site is off.",
        ])
    );
}

#[test]
fn an_unregistered_repository_reports_not_registered() {
    let f = Fixture::new();
    let stub = seed(false, || Script::Respond {
        status: 404,
        body: String::new(),
    });
    advertise(&stub, &status_address(&stub));

    let report = run(&f, &stub, &request(None)).unwrap();
    let json = value(&report);

    assert_eq!(json["status"], "not_registered");
    assert_eq!(json["registered"], false);
    assert_eq!(json["services"], json!({"pages": null}));
    assert!(
        json["next_steps"][0]
            .as_str()
            .unwrap()
            .contains("weforge init"),
        "{json}"
    );
}

#[test]
fn a_registration_in_progress_says_to_wait() {
    let f = Fixture::new();
    let stub = StubRegistry::start(|_| Script::Respond {
        status: 200,
        body: registry::status_body(false, Some(true), URL),
    });

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(json["status"], "not_registered");
    assert_eq!(
        json["next_steps"][0],
        format!(
            "The WeForge seed is verifying the registration of {RID}; run weforge status again in a minute."
        )
    );
}

#[test]
fn a_seed_without_pages_reports_registration_alone() {
    let f = Fixture::new();
    let stub = seed(true, || panic!("no status document is read"));

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(json["status"], "ready");
    assert_eq!(json["services"], json!({}));
    assert_eq!(
        json["warnings"],
        json!([
            "The WeForge seed at 127.0.0.1 advertises no status for WeForge Pages or WeForge releases, so this report gives registration alone."
        ])
    );
    assert!(status_requests(&stub).is_empty());
}

#[test]
fn a_missing_document_gives_both_readings() {
    let f = Fixture::new();
    let stub = seed(true, || Script::Respond {
        status: 404,
        body: String::new(),
    });
    advertise(&stub, &status_address(&stub));

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(json["status"], "ready");
    assert_eq!(json["services"], json!({"pages": null}));
    let step = json["next_steps"][0].as_str().unwrap();
    assert!(
        step.contains("commit .weforge/pages.toml with enabled = true"),
        "{step}"
    );
    assert!(step.contains("allow WeForge Pages one poll"), "{step}");
}

#[test]
fn an_unreachable_pages_ends_at_the_timeout() {
    let f = Fixture::new();
    let stub = seed(true, || panic!("Pages is elsewhere"));
    advertise(&stub, "http://127.0.0.1:9/status/");

    let error = run(&f, &stub, &request(Some("2s"))).unwrap_err();

    assert_eq!(error.code, ErrorCode::ToolFailed);
    assert_eq!(
        error.message,
        format!(
            "WeForge Pages could not report on {RID} before the timeout: it could not be reached."
        )
    );
    assert_eq!(value(&error.report())["rid"], RID);
}

#[test]
fn a_busy_pages_is_retried() {
    let f = Fixture::new();
    let answers = Arc::new(Mutex::new(vec![
        Script::Respond {
            status: 502,
            body: String::new(),
        },
        Script::Close,
    ]));
    let body = document(&[serving(DERIVED, "derived")], FRESH);
    let stub = seed(true, move || {
        answers
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Script::Respond {
                status: 200,
                body: body.clone(),
            })
    });
    advertise(&stub, &status_address(&stub));

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(json["services"]["pages"]["names"][0]["state"], "serving");
    assert_eq!(status_requests(&stub).len(), 3);
}

#[test]
fn a_stale_document_warns() {
    let f = Fixture::new();
    let stub = seed(
        true,
        respond(document(
            &[serving(DERIVED, "derived")],
            "2026-10-30T18:30:11Z",
        )),
    );
    advertise(&stub, &status_address(&stub));

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(json["status"], "ready");
    assert_eq!(
        json["warnings"],
        json!([format!(
            "WeForge Pages has not polled since {RUN}; what it reports may be out of date."
        )])
    );
}

#[test]
fn an_answer_outside_the_contract_is_public_unavailable() {
    let other = document(&[], FRESH).replace(RID, HOLDER);
    let newer = document(&[], FRESH).replace("\"schema_version\":1", "\"schema_version\":2");
    for (status, body, detail) in [
        (
            200,
            "not a document".to_owned(),
            "it is not a service status document",
        ),
        (200, other, "it reports on rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"),
        (
            200,
            newer,
            "its schema_version is 2, and this weforge reads 1",
        ),
        (500, String::new(), "it answered HTTP 500"),
    ] {
        let f = Fixture::new();
        let stub = seed(true, move || Script::Respond {
            status,
            body: body.clone(),
        });
        let address = status_address(&stub);
        advertise(&stub, &address);

        let error = run(&f, &stub, &request(None)).unwrap_err();

        assert_eq!(error.code, ErrorCode::PublicUnavailable, "{detail}");
        assert_eq!(
            error.message,
            format!(
                "WeForge Pages' answer at {address}{RID}.json does not follow the service status contract: {detail}."
            )
        );
        if detail.contains("schema_version") {
            assert!(
                error.recovery.contains("Upgrade weforge"),
                "{}",
                error.recovery
            );
        }
    }
}

#[test]
fn an_unusable_advertised_address_is_never_read() {
    for suffix in ["status/?page=1", "status", "status/#top"] {
        let f = Fixture::new();
        let stub = seed(true, || panic!("the address is not read"));
        let address = stub.url().replace("registry/v1", suffix);
        advertise(&stub, &address);

        let error = run(&f, &stub, &request(None)).unwrap_err();

        assert_eq!(error.code, ErrorCode::PublicUnavailable, "{address}");
        assert!(
            error
                .message
                .contains("not an https:// address ending in /"),
            "{}",
            error.message
        );
        assert!(status_requests(&stub).is_empty());
    }
    let f = Fixture::new();
    let stub = seed(true, || panic!("plain HTTP is not read"));
    advertise(&stub, "http://pages.example/status/");
    assert_eq!(
        run(&f, &stub, &request(None)).unwrap_err().code,
        ErrorCode::PublicUnavailable
    );
}

#[test]
fn the_text_form_has_one_line_per_name() {
    let f = Fixture::new();
    let reason = format!("the label docs is held by {HOLDER}");
    let stub = seed(
        true,
        respond(document(
            &[
                serving(DERIVED, "derived"),
                name("docs.weforge.page", "label", "skipped", None, Some(&reason)),
            ],
            FRESH,
        )),
    );
    advertise(&stub, &status_address(&stub));

    let text = render(&run(&f, &stub, &request(None)).unwrap(), false);

    assert_eq!(
        text,
        format!(
            "Status: ready\nRID: {RID}\nRegistered: yes\n\
             WeForge Pages: declared, as of {RUN}\n\
             \x20 {DERIVED} (derived): serving at 8fa0b0e\n\
             \x20 docs.weforge.page (label): skipped: {reason}\n\
             Next: docs.weforge.page is not served: {reason}. Choose another label in .weforge/pages.toml.\n"
        )
    );
}

#[test]
fn the_command_writes_the_json_report_and_exits_zero() {
    let f = Fixture::new();
    let stub = seed(
        true,
        respond(document(&[serving(DERIVED, "derived")], FRESH)),
    );
    advertise(&stub, &status_address(&stub));
    f.use_registry(&stub.config());

    let out = f.cli(&["status", RID, "--timeout", "30s"]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["status"], "ready");
    assert_eq!(report["services"]["pages"]["names"][0]["name"], DERIVED);
}

#[test]
fn a_checkout_gives_the_repository() {
    let f = Fixture::new();
    let stub = seed(true, || panic!("Pages is not advertised"));
    let root = f.parent.join("project");
    std::fs::create_dir(&root).unwrap();
    assert!(f.git(&root, &["init", "-q"]).status.success());
    let remote = format!(
        "rad://{}/{}",
        RID.trim_start_matches("rad:"),
        registry::RECEIVER_NID
    );
    assert!(
        f.git(&root, &["config", "remote.rad.url", &remote])
            .status
            .success()
    );
    std::fs::create_dir(root.join("sub")).unwrap();
    let mut env = f.env();
    env.registry = Some(stub.config());
    env.cwd = root.join("sub");
    let request = StatusRequest {
        rid: None,
        json: true,
        timeout: None,
    };

    let report = status::run(&request, &mut env).unwrap();

    assert_eq!(report.rid.as_deref(), Some(RID));
    assert_eq!(
        report
            .path
            .as_deref()
            .map(|path| path.canonicalize().unwrap()),
        Some(root.canonicalize().unwrap())
    );
    assert!(
        !f.home.join(".radicle").exists(),
        "status reads no Radicle profile"
    );

    assert!(
        f.git(&root, &["config", "--unset", "remote.rad.url"])
            .status
            .success()
    );
    let error = status::run(&request, &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(
        error.message.contains("weforge status rad:…"),
        "{}",
        error.message
    );
}

#[test]
fn without_a_checkout_or_rid_it_is_not_git() {
    let f = Fixture::new();
    let stub = seed(true, || panic!("nothing is read"));
    let request = StatusRequest {
        rid: None,
        json: true,
        timeout: None,
    };

    let error = run(&f, &stub, &request).unwrap_err();

    assert_eq!(error.code, ErrorCode::NotGit);
    assert_eq!(
        error.message,
        "weforge status needs a repository ID or a checkout of a Radicle repository."
    );
    assert!(stub.all_requests().is_empty());
}

#[test]
fn releases_are_reported_when_advertised() {
    let f = Fixture::new();
    let stub = seed_with_releases(
        respond(document(&[serving(DERIVED, "derived")], FRESH)),
        respond(releases_document(FRESH).to_string()),
    );

    let report = run(&f, &stub, &request(None)).unwrap();
    let json = value(&report);

    assert_eq!(json["status"], "ready");
    assert_eq!(json["warnings"], json!([]));
    assert_eq!(
        json["next_steps"],
        json!([
            format!(
                "linux-arm64 of 0.2.0 is not fetched yet: {FETCHING}. WeForge releases tries it again, waiting longer after each failed attempt; run weforge status again later."
            ),
            format!("setup.exe of 0.2.0 is not served: {TOO_LARGE}."),
            format!("WeForge releases: {UNTAKEN}."),
        ])
    );
    assert_eq!(
        status_requests(&stub),
        [format!("/status/{RID}.json")],
        "Pages is read under its own address"
    );
    assert!(
        stub.requests()
            .iter()
            .any(|request| request.path() == format!("/releases/{RID}.json")),
        "the releases document is read under its own address"
    );
    assert_eq!(
        render(&report, false),
        format!(
            "Status: ready\nRID: {RID}\nRegistered: yes\n\
             WeForge Pages: declared, as of {RUN}\n\
             \x20 {DERIVED} (derived): serving at 8fa0b0e\n\
             WeForge releases: declared, as of {RUN}\n\
             \x20 latest: 0.1.0\n\
             \x20 held 0.2.0: linux-arm64 is pending\n\
             \x20 0.1.0 version serving\n\
             \x20 0.2.0 linux-arm64 pending: {FETCHING}\n\
             \x20 0.2.0 setup.exe skipped: {TOO_LARGE}\n\
             \x20 12582912 of 1073741824 bytes used\n\
             \x20 note: {UNTAKEN}\n\
             Next: linux-arm64 of 0.2.0 is not fetched yet: {FETCHING}. WeForge releases tries it again, waiting longer after each failed attempt; run weforge status again later.\n\
             Next: setup.exe of 0.2.0 is not served: {TOO_LARGE}.\n\
             Next: WeForge releases: {UNTAKEN}.\n"
        )
    );
}

#[test]
fn a_seed_without_the_releases_service_reports_none_of_it() {
    let f = Fixture::new();
    let stub = seed(
        true,
        respond(document(&[serving(DERIVED, "derived")], FRESH)),
    );
    advertise(&stub, &status_address(&stub));

    let report = run(&f, &stub, &request(None)).unwrap();
    let json = value(&report);

    assert_eq!(
        json["services"],
        json!({"pages": {"run": RUN, "stale_after": FRESH, "declared": true,
                         "names": [serving(DERIVED, "derived")], "notes": []}})
    );
    assert_eq!(json["warnings"], json!([]));
    assert_eq!(json["next_steps"], json!([]));
    assert!(!render(&report, false).contains("releases"));
}

#[test]
fn a_stale_releases_document_warns() {
    let f = Fixture::new();
    let stub = seed_with_releases(
        respond(document(&[serving(DERIVED, "derived")], FRESH)),
        respond(releases_document("2026-10-30T18:30:11Z").to_string()),
    );

    let json = value(&run(&f, &stub, &request(None)).unwrap());

    assert_eq!(
        json["warnings"],
        json!([format!(
            "WeForge releases has not polled since {RUN}; what it reports may be out of date."
        )])
    );
}

#[test]
fn json_carries_the_releases_members() {
    let f = Fixture::new();
    let document = releases_document(FRESH);
    let stub = seed_with_releases(
        || Script::Respond {
            status: 404,
            body: String::new(),
        },
        respond(document.to_string()),
    );

    let report = run(&f, &stub, &request(None)).unwrap();
    let json = value(&report);

    let mut expected = document;
    let members = expected.as_object_mut().unwrap();
    members.remove("schema_version");
    members.remove("rid");
    assert_eq!(json["services"]["releases"], expected);
    assert_eq!(json["services"]["pages"], Value::Null);
    let text = render(&report, true);
    assert!(
        text.contains("\"services\":{\"pages\":null,\"releases\":{"),
        "pages comes first: {text}"
    );
}
