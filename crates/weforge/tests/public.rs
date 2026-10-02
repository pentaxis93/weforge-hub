#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use support::{
    Fixture, adoption_request, fixture_registry, independent,
    registry::{self, RECEIVER_NID, Recorded, Script, StubRegistry},
    request,
};
use weforge::{
    cli::SetupRequest,
    registry::config::RegistryConfig,
    report::Error,
    scaffold,
    setup::{Boundary, Environment, run},
    state::{self, Choices, SeedConfirmation, SeedTarget, Setup},
};

type Mutation = (&'static str, fn(&mut serde_json::Value));
type Handler = Box<dyn FnMut(&Recorded) -> Script + Send>;
type CommandLog = Arc<(Mutex<Vec<serde_json::Value>>, Condvar)>;

const URL: &str = "https://seed.example/nodes/seed.example/repository";
const FINAL_PREDICATE_CODES: [&str; 6] = [
    "target-not-in-branch",
    "not-public",
    "identity-mismatch",
    "content-invalid",
    "unsupported-external-objects",
    "unsafe-storage",
];

fn public_request() -> SetupRequest {
    SetupRequest {
        private: Some(false),
        // These local-readiness fixtures reach no registry. Keep their
        // confirmation observation short; the confirmation-loop coverage below
        // scripts a loopback registry instead.
        timeout: Some("1ms".into()),
        ..request()
    }
}

fn public_adoption_request(no_update_existing: bool, no_commit: bool) -> SetupRequest {
    let mut request = adoption_request();
    request.private = Some(false);
    request.no_update_existing = Some(no_update_existing);
    request.no_commit = Some(no_commit);
    request
}

fn resume_request(timeout: &str) -> SetupRequest {
    SetupRequest {
        json: true,
        timeout: Some(timeout.into()),
        ..Default::default()
    }
}

fn fixture_binding() -> serde_json::Value {
    serde_json::to_value(fixture_registry().binding()).unwrap()
}

fn recorded_confirmation() -> SeedConfirmation {
    SeedConfirmation {
        confirmed_at: "2026-09-26T12:00:00Z".into(),
        url: URL.into(),
    }
}

fn saved_public_adoption(
    f: &Fixture,
    no_update_existing: bool,
    no_commit: bool,
) -> (PathBuf, Setup) {
    let root = independent(f, true);
    let branch = String::from_utf8(f.git(&root, &["branch", "--show-current"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let head = String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let mut request = adoption_request();
    request.private = Some(false);
    request.no_update_existing = Some(no_update_existing);
    request.no_commit = Some(no_commit);
    let mut setup = Setup::adopt(
        &root,
        f.home.clone(),
        Choices::from_request(&request),
        branch,
        Some(head),
    )
    .unwrap();
    setup.set_public_seed(state::PublicSeedState {
        registry: fixture_registry().binding().clone(),
        target: None,
        confirmation: None,
    });
    state::private_dir(setup.journal().parent().unwrap()).unwrap();
    setup.save().unwrap();
    (root, setup)
}

/// A created public operation at local readiness whose journal also records a
/// confirmation, as a completed confirmation would leave it before `ready`.
fn confirmed_created(f: &Fixture) -> serde_json::Value {
    let mut env = f.env();
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let mut setup = state::load(&f.journal()).unwrap();
    setup.public_seed.as_mut().unwrap().confirmation = Some(recorded_confirmation());
    setup
        .transition("seed_verified", state::Transition::Complete)
        .unwrap();
    state::load(&f.journal()).unwrap();
    serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap()
}

fn assert_load_rejects_without_rewrite(path: &std::path::Path, value: &serde_json::Value) {
    let bytes = serde_json::to_vec_pretty(value).unwrap();
    fs::write(path, &bytes).unwrap();
    assert_eq!(state::load(path).unwrap_err().code, "state_conflict");
    assert_eq!(fs::read(path).unwrap(), bytes);
}

fn adopted_env(f: &Fixture, root: &Path, config: &RegistryConfig) -> Environment {
    let mut env = f.env();
    root.clone_into(&mut env.cwd);
    env.registry = Some(config.clone());
    env
}

fn assert_adopted_failure_guidance(error: &Error, root: &Path) {
    let report = error.report();
    assert_eq!(report.resume.as_ref().unwrap().cwd, root);
    assert_eq!(report.resume.as_ref().unwrap().argv, ["weforge", "init"]);
    assert!(!report.warnings.is_empty());

    let json: serde_json::Value =
        serde_json::from_str(&weforge::report::render(&report, true)).unwrap();
    assert_eq!(json["resume"]["cwd"], root.to_string_lossy().as_ref());
    assert_eq!(
        json["resume"]["argv"],
        serde_json::json!(["weforge", "init"])
    );
    assert_eq!(
        json["warnings"],
        serde_json::to_value(&report.warnings).unwrap()
    );
    assert!(
        !json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("weforge new")
    );

    let human = weforge::report::render(&report, false);
    assert!(human.contains("'weforge' 'init'"));
    assert!(
        report
            .warnings
            .iter()
            .all(|warning| human.contains(warning))
    );
    assert!(!human.contains("weforge new"));
}

fn assert_not_ready(f: &Fixture, context: &str) {
    let state = f.state();
    assert!(state["public_seed"]["confirmation"].is_null(), "{context}");
    assert!(
        state["transitions"].get("seed_verified").is_none(),
        "{context}"
    );
    assert!(state["transitions"].get("ready").is_none(), "{context}");
}

/// A loopback registry whose script a test sets once local readiness has fixed
/// the target. Until then every request is closed without an answer.
struct Seed {
    stub: StubRegistry,
    handler: Arc<Mutex<Handler>>,
}

impl Seed {
    fn start() -> Self {
        let handler: Arc<Mutex<Handler>> = Arc::new(Mutex::new(Box::new(|_| Script::Close)));
        let shared = handler.clone();
        let stub = StubRegistry::start(move |request| {
            let mut handler = shared.lock().unwrap();
            (*handler)(request)
        });
        Self { stub, handler }
    }

    fn config(&self) -> RegistryConfig {
        self.stub.config()
    }

    fn script(&self, handler: impl FnMut(&Recorded) -> Script + Send + 'static) {
        *self.handler.lock().unwrap() = Box::new(handler);
    }

    fn methods(&self) -> Vec<String> {
        self.stub
            .requests()
            .iter()
            .map(|request| request.method.clone())
            .collect()
    }
}

fn respond(status: u16, body: String) -> Script {
    Script::Respond { status, body }
}

fn plain(registered: bool, pending: Option<bool>) -> Script {
    respond(200, registry::status_body(registered, pending, None, URL))
}

fn target_result(verification: &str, code: Option<&str>, url: &str) -> Script {
    respond(
        200,
        registry::status_body(true, None, Some((verification, code)), url),
    )
}

/// Already registered: plain status says so and target status answers
/// `result`.
fn registered(
    verification: &'static str,
    code: Option<&'static str>,
    url: &str,
) -> impl FnMut(&Recorded) -> Script + Send + 'static {
    let url = url.to_owned();
    move |request| match (request.method.as_str(), request.query().is_some()) {
        ("GET", true) => target_result(verification, code, &url),
        ("GET", false) => plain(true, None),
        other => panic!("unexpected registry request {other:?}"),
    }
}

/// Unregistered until one add, then pending, then registered and verified.
/// `put` answers the add.
fn registering(
    mut put: impl FnMut() -> Script + Send + 'static,
) -> impl FnMut(&Recorded) -> Script + Send + 'static {
    let mut added = false;
    let mut polls = 0;
    move |request| match (request.method.as_str(), request.query().is_some()) {
        ("GET", true) => target_result("verified", None, URL),
        ("GET", false) if !added => plain(false, None),
        ("GET", false) => {
            polls += 1;
            if polls == 1 {
                plain(false, Some(false))
            } else {
                plain(true, None)
            }
        }
        ("POST", _) => respond(201, registry::challenge_body(1)),
        ("PUT", _) => {
            added = true;
            put()
        }
        other => panic!("unexpected registry request {other:?}"),
    }
}

fn accepted(target: &SeedTarget) -> impl FnMut() -> Script + Send + 'static {
    let body = registry::added_body(&target.rid, &target.creator_nid, true);
    move || respond(200, body.clone())
}

fn target(f: &Fixture) -> SeedTarget {
    state::load(&f.journal())
        .unwrap()
        .public_seed
        .unwrap()
        .target
        .unwrap()
}

/// Run public creation to local readiness against `seed`.
fn prepare(f: &Fixture, seed: &Seed) -> SeedTarget {
    let mut env = f.env();
    env.registry = Some(seed.config());
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    // Let a request abandoned at the 1 ms deadline land before counting.
    thread::sleep(Duration::from_millis(200));
    target(f)
}

fn resume_env(f: &Fixture, seed: &Seed) -> Environment {
    let mut env = f.env();
    env.cwd = f.parent.join("my-project");
    env.registry = Some(seed.config());
    env
}

fn command_names(log: &CommandLog) -> Vec<String> {
    log.0
        .lock()
        .unwrap()
        .iter()
        .map(|command| command["command"].as_str().unwrap().to_owned())
        .collect()
}

const ANNOUNCE: [&str; 6] = [
    "session",
    "connect",
    "session",
    "addInventory",
    "announceInventory",
    "announceRefsFor",
];

#[test]
fn public_created_operation_records_local_readiness_but_not_remote_readiness() {
    let f = Fixture::new();
    let mut env = f.env();

    let error = run(public_request(), &mut env).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    let first = f.state();
    assert_eq!(first["schema_version"], 5);
    assert_eq!(first["policy"]["private"], false);
    assert_eq!(first["public_seed"]["registry"], fixture_binding());
    assert_eq!(first["public_seed"]["target"]["branch"], "refs/heads/main");
    assert!(first["public_seed"]["target"].get("initial_tree").is_none());
    assert_eq!(first["transitions"]["local_ready"], "complete");
    assert_eq!(first["transitions"]["seed_config"], "complete");
    let node_config = fs::read_to_string(f.home.join(".radicle/config.json")).unwrap();
    assert!(node_config.contains(RECEIVER_NID));
    assert!(first["public_seed"]["confirmation"].is_null());
    assert!(first["transitions"].get("seed_verified").is_none());
    assert!(first["transitions"].get("ready").is_none());
    assert_eq!(env.seed_timeout, Duration::from_millis(1));

    let target = first["public_seed"]["target"].clone();
    let mut resume_env = f.env();
    resume_env.cwd = f.parent.join("my-project");
    let resumed = run(resume_request("300ms"), &mut resume_env).unwrap_err();
    assert_eq!(resumed.code, "tool_failed");
    assert!(resumed.message.contains("the seed could not be reached"));
    assert!(resumed.message.contains("weforge new"));
    assert!(resumed.message.contains("weforge init"));
    assert_eq!(resume_env.seed_timeout, Duration::from_millis(300));
    assert_eq!(f.state()["public_seed"]["target"], target);
}

#[test]
fn public_setup_waits_three_minutes_by_default() {
    let f = Fixture::new();
    assert_eq!(f.env().seed_timeout, Duration::from_secs(180));
}

#[test]
fn public_confirmation_looks_up_before_one_add_and_records_the_confirmation() {
    let f = Fixture::new();
    let seed = Seed::start();
    let target = prepare(&f, &seed);
    let native = NativeControl::start(&f, &target);
    let log = native.log();
    let at_put = Arc::new(Mutex::new(None));
    let observed_commands = at_put.clone();
    let before = seed.stub.requests().len();
    let mut add_then_registered = registering(accepted(&target));
    seed.script(move |request| {
        if request.method == "PUT" {
            *observed_commands.lock().unwrap() = Some(command_names(&log));
        }
        add_then_registered(request)
    });

    let ready = run(resume_request("10s"), &mut resume_env(&f, &seed)).unwrap();

    assert_eq!(ready.status, "ready");
    assert_eq!(ready.visibility.as_deref(), Some("public"));
    let state = f.state();
    assert_eq!(state["transitions"]["seed_verified"], "complete");
    assert_eq!(state["transitions"]["ready"], "complete");
    let confirmation = &state["public_seed"]["confirmation"];
    assert_eq!(confirmation["url"], URL);
    let confirmed_at = confirmation["confirmed_at"].as_str().unwrap();
    assert!(
        time::OffsetDateTime::parse(confirmed_at, &time::format_description::well_known::Rfc3339)
            .is_ok(),
        "{confirmed_at}"
    );
    assert!(confirmed_at.ends_with('Z') && confirmed_at.len() == 20);
    assert_eq!(seed.stub.count("PUT"), 1);
    let requests = seed.stub.requests();
    let first = &requests[before];
    assert_eq!((first.method.as_str(), first.query()), ("GET", None));
    assert_eq!(
        *at_put.lock().unwrap(),
        Some(ANNOUNCE.map(String::from).to_vec())
    );
    assert!(ready.next_steps[0].starts_with("cd "));
    assert_eq!(
        ready.next_steps[1..],
        [
            "rad .".to_owned(),
            "The WeForge seed verified the initial commit and registered this repository.".into(),
            format!("View it at {URL}."),
        ]
    );
}

#[test]
fn public_confirmation_reports_the_status_url_verbatim() {
    let f = Fixture::new();
    let seed = Seed::start();
    prepare(&f, &seed);
    let url = "https://seed.example/nodes/seed.example/rad:z…\u{1b}[2J";
    seed.script(registered("verified", None, url));

    let ready = run(resume_request("10s"), &mut resume_env(&f, &seed)).unwrap();

    assert!(ready.next_steps.contains(&format!("View it at {url}.")));
    let human = weforge::report::render(&ready, false);
    assert!(
        human.contains("Next: View it at https://seed.example/nodes/seed.example/rad:z…[2J.\n"),
        "{human}"
    );
    assert!(!human.contains('\u{1b}'));
    assert_eq!(f.state()["public_seed"]["confirmation"]["url"], url);
    assert_eq!(seed.stub.count("PUT"), 0);
}

#[test]
fn a_lost_add_response_resumes_by_reading_status() {
    let f = Fixture::new();
    let seed = Seed::start();
    let target = prepare(&f, &seed);
    let _native = NativeControl::start(&f, &target);
    seed.script(registering(|| Script::Close));

    let ready = run(resume_request("10s"), &mut resume_env(&f, &seed)).unwrap();

    assert_eq!(ready.status, "ready");
    assert_eq!(seed.stub.count("PUT"), 1);
    assert_eq!(f.state()["public_seed"]["confirmation"]["url"], URL);
}

#[test]
fn an_uncertain_add_is_bounded_and_never_replayed() {
    let f = Fixture::new();
    let seed = Seed::start();
    let target = prepare(&f, &seed);
    let _native = NativeControl::start(&f, &target);
    let before = seed.stub.requests().len();
    let mut put = false;
    seed.script(move |request| match request.method.as_str() {
        "GET" if put => Script::Hang(Duration::from_secs(10)),
        "GET" => plain(false, None),
        "POST" => respond(201, registry::challenge_body(1)),
        "PUT" => {
            put = true;
            Script::Close
        }
        other => panic!("unexpected registry request {other}"),
    });

    let started = Instant::now();
    let error = run(resume_request("2s"), &mut resume_env(&f, &seed)).unwrap_err();
    let elapsed = started.elapsed();

    assert_eq!(error.code, "tool_failed");
    assert!(
        elapsed >= Duration::from_millis(1700),
        "recovery returned before its 2s deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "uncertain recovery exceeded its short deadline: {elapsed:?}"
    );
    thread::sleep(Duration::from_millis(200));
    assert_eq!(seed.methods()[before..], ["GET", "POST", "PUT", "GET"]);
    assert_eq!(seed.stub.count("PUT"), 1);
    assert_not_ready(&f, "uncertain add");
}

#[test]
fn public_confirmation_retries_native_connection_and_preserves_later_work() {
    let f = Fixture::new();
    let seed = Seed::start();
    let target = prepare(&f, &seed);
    let native = NativeControl::start_with_first_connection_failure(&f, &target);
    let before = seed.stub.requests().len();
    seed.script(registering(accepted(&target)));

    let later_work = f.parent.join("my-project/later.txt");
    fs::write(&later_work, "later user work\n").unwrap();
    assert!(
        f.git(&f.parent.join("my-project"), &["add", "later.txt"])
            .status
            .success()
    );

    let started = Instant::now();
    let ready = run(resume_request("8s"), &mut resume_env(&f, &seed)).unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed >= Duration::from_millis(700),
        "native retry did not back off within the bounded retry path: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "native retry exceeded the single confirmation deadline: {elapsed:?}"
    );
    assert_eq!(ready.status, "ready");
    assert_eq!(f.state()["public_seed"]["confirmation"]["url"], URL);
    assert_eq!(f.state()["transitions"]["ready"], "complete");
    assert_eq!(fs::read_to_string(later_work).unwrap(), "later user work\n");
    assert!(
        String::from_utf8(
            f.git(&f.parent.join("my-project"), &["status", "--short"])
                .stdout
        )
        .unwrap()
        .contains("A  later.txt")
    );
    // The failed announcement restarts from plain status; the add follows the
    // second, successful announcement.
    let methods = seed.methods();
    assert_eq!(methods[before..before + 4], ["GET", "GET", "POST", "PUT"]);
    assert_eq!(seed.stub.count("PUT"), 1);
    assert_eq!(
        native.wait_for_commands(7),
        [
            "session",
            "session",
            "connect",
            "session",
            "addInventory",
            "announceInventory",
            "announceRefsFor"
        ]
    );
}

#[test]
fn a_rejected_add_is_public_unavailable_with_resume_guidance() {
    let f = Fixture::new();
    let seed = Seed::start();
    let target = prepare(&f, &seed);
    let _native = NativeControl::start(&f, &target);
    let body = registry::added_body(&target.rid, &target.creator_nid, true);
    seed.script(move |request| match request.method.as_str() {
        "GET" => plain(false, None),
        "POST" => respond(201, registry::challenge_body(1)),
        "PUT" => respond(200, body.clone()),
        other => panic!("unexpected registry request {other}"),
    });

    let error = run(resume_request("10s"), &mut resume_env(&f, &seed)).unwrap_err();

    assert_eq!(error.code, "public_unavailable");
    assert!(error.message.contains("did not keep it"), "{error}");
    assert!(error.message.contains("weforge new"), "{error}");
    assert!(error.message.contains("weforge init"), "{error}");
    assert_eq!(error.report().status, "incomplete");
    assert_eq!(seed.stub.count("PUT"), 1);
    assert_not_ready(&f, "rejected add");
}

#[test]
fn each_final_predicate_code_is_public_unavailable() {
    for code in FINAL_PREDICATE_CODES {
        let f = Fixture::new();
        let seed = Seed::start();
        prepare(&f, &seed);
        seed.script(registered("failed", Some(code), URL));

        let error = run(resume_request("10s"), &mut resume_env(&f, &seed)).unwrap_err();

        assert_eq!(error.code, "public_unavailable", "{code}: {error}");
        assert!(error.message.contains("weforge new"), "{code}: {error}");
        assert_eq!(seed.stub.count("PUT"), 0, "{code}");
        assert_not_ready(&f, code);
    }
}

#[test]
fn timeout_keeps_local_work_usable_and_names_the_last_state() {
    let f = Fixture::new();
    let seed = Seed::start();
    prepare(&f, &seed);
    seed.script(|_| plain(false, Some(true)));

    let started = Instant::now();
    let error = run(resume_request("1500ms"), &mut resume_env(&f, &seed)).unwrap_err();
    let elapsed = started.elapsed();

    assert_eq!(error.code, "tool_failed");
    assert!(
        error
            .message
            .contains("the seed has not fetched the repository yet"),
        "{error}"
    );
    assert!(error.message.contains("local public setup remains usable"));
    assert!(error.message.contains("weforge new"));
    assert!(elapsed >= Duration::from_millis(1200), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert_eq!(f.state()["transitions"]["local_ready"], "complete");
    assert!(f.parent.join("my-project/.git").is_dir());
    assert_not_ready(&f, "timeout");
}

#[test]
fn sigint_during_confirmation_is_interrupted() {
    let f = Fixture::new();
    let seed = Seed::start();
    prepare(&f, &seed);
    seed.script(|_| Script::Hang(Duration::from_secs(30)));
    let mut env = resume_env(&f, &seed);
    let cancelled = env.processes.cancelled.clone();
    let signal = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        cancelled.store(
            usize::try_from(signal_hook::consts::SIGINT).unwrap(),
            Ordering::SeqCst,
        );
    });

    let started = Instant::now();
    let error = run(resume_request("30s"), &mut env).unwrap_err();
    let elapsed = started.elapsed();
    signal.join().unwrap();

    assert_eq!(error.code, "interrupted");
    assert_eq!(error.exit_code(), 130);
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert_eq!(f.state()["transitions"]["local_ready"], "complete");
    assert_not_ready(&f, "sigint");
}

#[test]
fn completed_public_operation_reruns_offline() {
    let f = Fixture::new();
    let seed = Seed::start();
    prepare(&f, &seed);
    seed.script(registered("verified", None, URL));
    run(resume_request("10s"), &mut resume_env(&f, &seed)).unwrap();
    let confirmed_at = f.state()["public_seed"]["confirmation"]["confirmed_at"]
        .as_str()
        .unwrap()
        .to_owned();
    let requests = seed.stub.requests().len();
    let journal = fs::read(f.journal()).unwrap();

    // With no configuration the effective endpoint would be production: a
    // completed operation resolves none and contacts no registry.
    let mut offline = f.env();
    offline.cwd = f.parent.join("my-project");
    offline.registry = None;
    offline.registry_config_path = None;
    let ready = run(resume_request("10s"), &mut offline).unwrap();
    assert_eq!(ready.status, "ready");
    assert!(ready.next_steps.contains(&format!(
        "The WeForge seed confirmed the initial state on {confirmed_at}."
    )));
    assert!(ready.next_steps.contains(&format!("View it at {URL}.")));
    assert_eq!(seed.stub.requests().len(), requests);
    assert_eq!(fs::read(f.journal()).unwrap(), journal);

    drop(seed);
    let mut rerun = f.env();
    rerun.cwd = f.parent.join("my-project");
    let ready = run(resume_request("10s"), &mut rerun).unwrap();
    assert!(
        ready
            .next_steps
            .iter()
            .any(|step| step.contains("confirmed the initial state on"))
    );
}

#[test]
fn a_recorded_confirmation_completes_ready_offline() {
    let f = Fixture::new();
    confirmed_created(&f);
    let mut resume = f.env();
    resume.cwd = f.parent.join("my-project");
    resume.registry = None;
    let ready = run(
        SetupRequest {
            json: true,
            ..Default::default()
        },
        &mut resume,
    )
    .unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(ready.visibility.as_deref(), Some("public"));
    assert!(ready.next_steps.contains(
        &"The WeForge seed confirmed the initial state on 2026-09-26T12:00:00Z.".to_owned()
    ));
    assert_eq!(f.state()["transitions"]["ready"], "complete");
}

#[test]
fn interruption_after_the_confirmation_resumes_offline() {
    let f = Fixture::new();
    let seed = Seed::start();
    prepare(&f, &seed);
    seed.script(registered("verified", None, URL));
    let mut env = resume_env(&f, &seed);
    env.fault_hook = Some(Box::new(|boundary, setup| {
        if boundary == Boundary::SeedConfirmed {
            assert!(setup.complete("seed_verified"));
            assert!(!setup.complete("ready"));
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(resume_request("10s"), &mut env).unwrap_err().code,
        "interrupted"
    );
    assert_eq!(f.state()["public_seed"]["confirmation"]["url"], URL);
    assert!(f.state()["transitions"].get("ready").is_none());
    let requests = seed.stub.requests().len();

    let mut resume = f.env();
    resume.cwd = f.parent.join("my-project");
    resume.registry = None;
    let ready = run(resume_request("10s"), &mut resume).unwrap();
    assert_eq!(ready.status, "ready");
    assert!(
        ready
            .next_steps
            .iter()
            .any(|step| step.contains("confirmed the initial state on"))
    );
    assert_eq!(seed.stub.requests().len(), requests);
}

#[test]
fn public_resume_rejects_a_changed_registry_without_contacting_it() {
    let f = Fixture::new();
    let recorded = Seed::start();
    prepare(&f, &recorded);
    let journal = fs::read(f.journal()).unwrap();
    let requests = recorded.stub.requests().len();

    let other = Seed::start();
    let mut changed = resume_env(&f, &other);
    let error = run(resume_request("10s"), &mut changed).unwrap_err();
    assert_eq!(error.code, "choice_conflict");
    assert!(error.message.contains(&recorded.stub.url()), "{error}");
    assert!(error.message.contains("WEFORGE_REGISTRY_CONFIG"));
    assert_eq!(error.report().status, "incomplete");
    assert_eq!(fs::read(f.journal()).unwrap(), journal);

    // Without the override the effective endpoint is production. The conflict
    // is found before any request, so production is never contacted.
    let mut production = f.env();
    production.cwd = f.parent.join("my-project");
    production.registry = None;
    production.registry_config_path = None;
    let error = run(resume_request("10s"), &mut production).unwrap_err();
    assert_eq!(error.code, "choice_conflict");
    assert_eq!(fs::read(f.journal()).unwrap(), journal);

    thread::sleep(Duration::from_millis(200));
    assert!(other.stub.requests().is_empty());
    assert_eq!(recorded.stub.requests().len(), requests);
}

#[test]
fn retired_seed_protocol_journals_are_refused_without_rewrite() {
    let retired_binding = serde_json::json!({
        "service_host": "127.0.0.1",
        "service_port": 8443,
        "server_name": "localhost",
        "ca_file": "/tmp/fixture-ca.pem",
        "ca_hashes": ["00".repeat(32)],
        "receiver_nid": RECEIVER_NID,
        "receiver_address": "127.0.0.1:8776"
    });
    let created = Fixture::new();
    assert_eq!(
        run(public_request(), &mut created.env()).unwrap_err().code,
        "tool_failed"
    );
    let adopted = Fixture::new();
    let (root, _op) = saved_public_adoption(&adopted, true, false);
    for (f, schema, cwd) in [
        (&created, 3, created.parent.join("my-project")),
        (&adopted, 4, root),
    ] {
        let journal = f.journal();
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        value["schema_version"] = schema.into();
        value["public_seed"] =
            serde_json::json!({"binding": retired_binding, "target": null, "receipt": null});
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        fs::write(&journal, &bytes).unwrap();

        let error = state::load(&journal).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{schema}");
        assert!(
            error.message.contains("retired development seed protocol"),
            "{error}"
        );
        assert!(error.message.contains(&journal.display().to_string()));
        assert!(error.message.contains("intact"));
        assert!(error.message.contains("cannot resume or re-publish"));
        assert!(!error.message.contains("move the journal aside"));
        assert_eq!(fs::read(&journal).unwrap(), bytes);

        let mut env = f.env();
        env.cwd = cwd;
        let error = run(
            SetupRequest {
                json: true,
                ..Default::default()
            },
            &mut env,
        )
        .unwrap_err();
        assert_eq!(error.code, "state_conflict", "{schema}");
        assert_eq!(fs::read(&journal).unwrap(), bytes);
    }
}

#[test]
fn private_creation_ignores_registry_configuration() {
    let f = Fixture::new();
    let mut env = f.env();
    env.registry = None;
    env.registry_config_path = Some(f.home.join("missing-registry.json"));
    env.retired_seed_config = true;
    let ready = run(request(), &mut env).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(f.state()["schema_version"], 1);
    assert!(f.state().get("public_seed").is_none());
}

#[test]
fn public_journal_dispatch_fails_closed_for_old_and_inconsistent_shapes() {
    let f = Fixture::new();
    let mut env = f.env();
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap();

    let mutations: [Mutation; 6] = [
        ("schema-one-public", |value: &mut serde_json::Value| {
            value["schema_version"] = 1.into();
            value["policy"]["private"] = false.into();
            value.as_object_mut().unwrap().remove("public_seed");
        }),
        (
            "schema-two-public-field",
            |value: &mut serde_json::Value| {
                value["schema_version"] = 2.into();
            },
        ),
        ("unknown-schema", |value: &mut serde_json::Value| {
            value["schema_version"] = 99.into();
        }),
        ("adopted-schema", |value: &mut serde_json::Value| {
            value["schema_version"] = 6.into();
        }),
        ("missing-target", |value: &mut serde_json::Value| {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("local_ready");
        }),
        ("forged-binding", |value: &mut serde_json::Value| {
            value["public_seed"]["registry"]["seed_address"] = "127.0.0.1:0".into();
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        fs::write(f.journal(), &bytes).unwrap();
        let error = state::load(&f.journal()).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{name}: {error}");
        assert_eq!(fs::read(f.journal()).unwrap(), bytes);
    }
    fs::write(f.journal(), serde_json::to_vec_pretty(&original).unwrap()).unwrap();
    state::load(&f.journal()).unwrap();
}

#[test]
fn public_incomplete_seed_transitions_require_an_immutable_target() {
    let f = Fixture::new();
    let mut env = f.env();
    assert_eq!(
        run(public_request(), &mut env).unwrap_err().code,
        "tool_failed"
    );
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap();

    for transition in ["local_ready", "seed_verified", "ready"] {
        let mut value = original.clone();
        value["transitions"][transition] = "intent".into();
        if transition != "local_ready" {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("local_ready");
        }
        value["public_seed"]["target"] = serde_json::Value::Null;
        let bytes = serde_json::to_vec(&value).unwrap();
        fs::write(f.journal(), &bytes).unwrap();
        let error = state::load(&f.journal()).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{transition}: {error}");
        assert_eq!(fs::read(f.journal()).unwrap(), bytes);
    }
}

#[test]
fn public_journal_rejects_nested_duplicate_unknown_and_missing_members() {
    let f = Fixture::new();
    let value = confirmed_created(&f);
    let compact = String::from_utf8(serde_json::to_vec(&value).unwrap()).unwrap();
    let target = &value["public_seed"]["target"];
    let creator = target["creator_nid"].as_str().unwrap();
    let initial_commit = target["initial_commit"].as_str().unwrap();
    let confirmation = recorded_confirmation();
    let cases = [
        (
            "duplicate registry member".to_owned(),
            r#""host":"127.0.0.1""#.to_owned(),
            r#""host":"127.0.0.1","host":"127.0.0.1""#.to_owned(),
        ),
        (
            "unknown registry member".into(),
            r#""seed_address":"127.0.0.1:8776"}"#.into(),
            r#""seed_address":"127.0.0.1:8776","ca_file":"/tmp/ca.pem"}"#.into(),
        ),
        (
            "duplicate target member".into(),
            format!(r#""creator_nid":"{creator}""#),
            format!(r#""creator_nid":"{creator}","creator_nid":"{creator}""#),
        ),
        (
            "unknown target member".into(),
            format!(r#""initial_commit":"{initial_commit}"}}"#),
            format!(
                r#""initial_commit":"{initial_commit}","initial_tree":"{}"}}"#,
                "a".repeat(40)
            ),
        ),
        (
            "duplicate confirmation member".into(),
            format!(r#""confirmed_at":"{}""#, confirmation.confirmed_at),
            format!(
                r#""confirmed_at":"{0}","confirmed_at":"{0}""#,
                confirmation.confirmed_at
            ),
        ),
        (
            "unknown confirmation member".into(),
            format!(r#""url":"{}"}}"#, confirmation.url),
            format!(r#""url":"{}","receipt":null}}"#, confirmation.url),
        ),
        (
            "duplicate confirmation".into(),
            r#""confirmation":{"#.into(),
            r#""confirmation":null,"confirmation":{"#.into(),
        ),
        (
            "unknown public seed member".into(),
            r#""confirmation":{"#.into(),
            r#""receipt":null,"confirmation":{"#.into(),
        ),
    ];
    for (name, from, to) in cases {
        let tampered = compact.replacen(&from, &to, 1);
        assert_ne!(tampered, compact, "{name}");
        fs::write(f.journal(), &tampered).unwrap();
        assert_eq!(
            state::load(&f.journal()).unwrap_err().code,
            "state_conflict",
            "{name}"
        );
        assert_eq!(fs::read_to_string(f.journal()).unwrap(), tampered);
    }
    for member in ["registry", "target", "confirmation"] {
        let mut missing = value.clone();
        missing["public_seed"]
            .as_object_mut()
            .unwrap()
            .remove(member);
        assert_load_rejects_without_rewrite(&f.journal(), &missing);
    }
}

#[test]
fn public_confirmation_and_binding_tampering_is_rejected_without_rewrite() {
    let f = Fixture::new();
    let original = confirmed_created(&f);
    let mutations: [Mutation; 10] = [
        ("confirmation-without-seed-verified", |value| {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("seed_verified");
        }),
        ("seed-verified-without-confirmation", |value| {
            value["public_seed"]["confirmation"] = serde_json::Value::Null;
        }),
        ("ready-without-seed-verified", |value| {
            value["public_seed"]["confirmation"] = serde_json::Value::Null;
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("seed_verified");
            value["transitions"]["ready"] = "complete".into();
        }),
        ("unparsable-confirmed-at", |value| {
            value["public_seed"]["confirmation"]["confirmed_at"] = "yesterday".into();
        }),
        ("empty-url", |value| {
            value["public_seed"]["confirmation"]["url"] = "".into();
        }),
        ("oversized-url", |value| {
            value["public_seed"]["confirmation"]["url"] =
                format!("https://seed.example/{}", "a".repeat(4096)).into();
        }),
        ("binding-host-differs-from-url", |value| {
            value["public_seed"]["registry"]["host"] = "seed.example".into();
        }),
        ("http-binding-to-non-loopback-host", |value| {
            value["public_seed"]["registry"]["url"] = "http://seed.example/registry/v1".into();
            value["public_seed"]["registry"]["host"] = "seed.example".into();
        }),
        ("mismatched-target", |value| {
            value["public_seed"]["target"]["branch"] = "refs/heads/other".into();
        }),
        ("target-without-local-ready", |value| {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("local_ready");
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        fs::write(f.journal(), &bytes).unwrap();
        assert_eq!(
            state::load(&f.journal()).unwrap_err().code,
            "state_conflict",
            "{name}"
        );
        assert_eq!(fs::read(f.journal()).unwrap(), bytes, "{name}");
    }
}

#[test]
fn public_adoption_schema_six_selects_the_existing_scaffold_representation() {
    for (no_update_existing, no_commit) in [(false, false), (false, true), (true, false)] {
        let f = Fixture::new();
        let (root, mut setup) = saved_public_adoption(&f, no_update_existing, no_commit);
        assert_eq!(setup.schema_version, 6);
        assert_eq!(state::load(&setup.journal()).unwrap().schema_version, 6);

        let mut env = f.env();
        env.cwd = root;
        scaffold::ensure(&mut setup, &mut env).unwrap();
        let saved = state::load(&setup.journal()).unwrap();
        assert_eq!(saved.schema_version, 6);
        if no_update_existing {
            assert!(
                saved
                    .scaffold
                    .values()
                    .all(|record| record.action.is_none() && record.append.is_none())
            );
        } else {
            assert!(
                saved
                    .scaffold
                    .values()
                    .all(|record| record.action.is_some())
            );
        }
    }
}

/// Reshape a created public journal at local readiness into an adopted one.
fn adopted_from_created(f: &Fixture) -> Setup {
    assert_eq!(
        run(public_request(), &mut f.env()).unwrap_err().code,
        "tool_failed"
    );
    let project = f.parent.join("my-project");
    let mut adopted = state::load(&f.journal()).unwrap();
    let seed = adopted.public_seed.clone().unwrap();
    adopted.origin = state::Origin::Adopted;
    adopted.starting_head = adopted.initial_commit.clone();
    adopted.choices.no_update_existing = true;
    adopted.directory = Some(state::FileIdentity::read(&project).unwrap());
    adopted.git_directory = Some(state::FileIdentity::read(&project.join(".git")).unwrap());
    adopted.prepared_directory = None;
    adopted.transitions.remove("publication");
    adopted
        .transitions
        .insert("adoption".into(), state::Transition::Intent);
    adopted.set_public_seed(seed);
    adopted.save().unwrap();
    adopted
}

#[test]
fn public_adoption_schema_six_allows_only_early_and_valid_public_states() {
    let f = Fixture::new();
    let (root, mut setup) = saved_public_adoption(&f, true, false);
    setup.initial_commit = None;
    setup.rid = None;
    setup
        .transitions
        .insert("pointer".into(), state::Transition::Complete);
    setup.save().unwrap();
    assert_eq!(state::load(&setup.journal()).unwrap().schema_version, 6);

    let mut env = f.env();
    env.cwd = root;
    scaffold::ensure(&mut setup, &mut env).unwrap();
    assert_eq!(state::load(&setup.journal()).unwrap().schema_version, 6);

    let created = Fixture::new();
    let mut adopted = adopted_from_created(&created);
    assert_eq!(state::load(&adopted.journal()).unwrap().schema_version, 6);

    adopted.public_seed.as_mut().unwrap().confirmation = Some(recorded_confirmation());
    adopted
        .transitions
        .insert("seed_verified".into(), state::Transition::Complete);
    adopted.save().unwrap();
    assert_eq!(state::load(&adopted.journal()).unwrap().schema_version, 6);
}

#[test]
fn public_adoption_schema_six_tampering_is_rejected_without_rewriting_the_journal() {
    let f = Fixture::new();
    let (_root, setup) = saved_public_adoption(&f, true, false);
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(setup.journal()).unwrap()).unwrap();
    let mutations: [fn(&mut serde_json::Value); 7] = [
        |value| value["origin"] = "created".into(),
        |value| value["policy"]["private"] = true.into(),
        |value| value["directory"] = serde_json::Value::Null,
        |value| {
            value["transitions"]
                .as_object_mut()
                .unwrap()
                .remove("adoption");
        },
        |value| value["transitions"]["publication"] = "intent".into(),
        |value| value["public_seed"] = serde_json::Value::Null,
        |value| value["schema_version"] = 2.into(),
    ];
    for mutate in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        assert_load_rejects_without_rewrite(&setup.journal(), &value);
    }
    fs::write(
        setup.journal(),
        serde_json::to_vec_pretty(&original).unwrap(),
    )
    .unwrap();

    let f = Fixture::new();
    let (root, mut default_op) = saved_public_adoption(&f, false, false);
    let mut env = f.env();
    env.cwd = root;
    scaffold::ensure(&mut default_op, &mut env).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(default_op.journal()).unwrap()).unwrap();
    value["scaffold"]["CONTRIBUTING.md"]["append"]["suffix_digest"] = "wrong".into();
    assert_load_rejects_without_rewrite(&default_op.journal(), &value);
}

#[test]
fn public_adoption_schema_six_rejects_cross_schema_and_public_state_tampering() {
    // An override journal must never be reinterpreted as the action-record
    // representation used by default adoption.
    let f = Fixture::new();
    let (_root, override_op) = saved_public_adoption(&f, true, false);
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(override_op.journal()).unwrap()).unwrap();
    let mut override_with_action = original.clone();
    override_with_action["scaffold"]["CONTRIBUTING.md"]["action"] = "append".into();
    override_with_action["scaffold"]["CONTRIBUTING.md"]["append"] = serde_json::json!({});

    let mut mutations: Vec<(&str, serde_json::Value)> = vec![
        ("override-action-and-append", override_with_action),
        ("missing-public-seed", {
            let mut value = original.clone();
            value.as_object_mut().unwrap().remove("public_seed");
            value
        }),
        ("schema-one-downgrade", {
            let mut value = original.clone();
            value["schema_version"] = 1.into();
            value
        }),
        ("schema-five-downgrade", {
            let mut value = original.clone();
            value["schema_version"] = 5.into();
            value
        }),
        ("local-ready-without-target", {
            let mut value = original.clone();
            value["transitions"]["local_ready"] = "complete".into();
            value
        }),
    ];
    for (name, value) in mutations.drain(..) {
        assert_load_rejects_without_rewrite(&override_op.journal(), &value);
        assert_eq!(
            state::load(&override_op.journal()).unwrap_err().code,
            "state_conflict",
            "{name}"
        );
    }

    // Start from a saved schema-6 journal with a complete target and
    // confirmation, then make each record inconsistent without invoking setup.
    let f = Fixture::new();
    let mut ready = adopted_from_created(&f);
    ready.public_seed.as_mut().unwrap().confirmation = Some(recorded_confirmation());
    ready
        .transitions
        .insert("seed_verified".into(), state::Transition::Complete);
    ready.save().unwrap();
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(ready.journal()).unwrap()).unwrap();

    let mutations: [Mutation; 2] = [
        ("mismatched-target", |value: &mut serde_json::Value| {
            value["public_seed"]["target"]["branch"] = "refs/heads/other".into();
        }),
        (
            "confirmation-without-seed-verified",
            |value: &mut serde_json::Value| {
                value["transitions"]
                    .as_object_mut()
                    .unwrap()
                    .remove("seed_verified");
            },
        ),
    ];
    for (name, mutate) in mutations {
        let mut value = original.clone();
        mutate(&mut value);
        assert_load_rejects_without_rewrite(&ready.journal(), &value);
        assert_eq!(
            state::load(&ready.journal()).unwrap_err().code,
            "state_conflict",
            "{name}"
        );
    }
}

#[test]
fn public_adoption_saves_its_binding_before_any_pointer_or_native_effect() {
    let f = Fixture::new();
    let root = support::independent(&f, true);
    let git_config = fs::read(root.join(".git/config")).unwrap();
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::AdoptionIntentSaved {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    let error = run(public_adoption_request(true, false), &mut env).unwrap_err();
    assert_eq!(error.code, "interrupted");
    assert_eq!(fs::read(root.join(".git/config")).unwrap(), git_config);
    let operation = f.state();
    assert_eq!(operation["schema_version"], 6);
    assert_eq!(operation["origin"], "adopted");
    assert_eq!(operation["policy"]["private"], false);
    assert_eq!(operation["public_seed"]["registry"], fixture_binding());
    assert!(operation["public_seed"]["target"].is_null());
    assert!(operation["public_seed"]["confirmation"].is_null());
    assert!(!root.join(".weforge-owner").exists());
    assert!(!f.home.join(".radicle").exists());
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn public_init_adopts_existing_work_and_confirms_through_lookup_first() {
    let f = Fixture::new();
    let root = support::independent(&f, true);
    fs::write(root.join("README.md"), "owner readme\n").unwrap();
    fs::write(root.join("CONTRIBUTING.md"), "contributing head\n").unwrap();
    fs::write(root.join("deleted.txt"), "delete me\n").unwrap();
    assert!(
        f.git(
            &root,
            &["add", "README.md", "CONTRIBUTING.md", "deleted.txt"],
        )
        .status
        .success()
    );
    assert!(
        f.git(&root, &["commit", "-m", "Owner readme"])
            .status
            .success()
    );
    let readme = fs::read(root.join("README.md")).unwrap();
    fs::write(root.join("CONTRIBUTING.md"), "contributing staged\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    fs::write(root.join("CONTRIBUTING.md"), "contributing working\n").unwrap();
    fs::write(root.join("user.txt"), "user staged\n").unwrap();
    assert!(f.git(&root, &["add", "user.txt"]).status.success());
    fs::write(root.join("user.txt"), "user working\n").unwrap();
    assert!(f.git(&root, &["rm", "deleted.txt"]).status.success());
    fs::write(root.join("untracked.txt"), "untracked\n").unwrap();
    let seed = Seed::start();
    let mut initial_request = public_adoption_request(false, false);
    initial_request.timeout = Some("1ms".into());
    assert_eq!(
        run(initial_request, &mut adopted_env(&f, &root, &seed.config()))
            .unwrap_err()
            .code,
        "tool_failed"
    );
    assert!(f.state()["public_seed"]["confirmation"].is_null());
    assert!(f.state()["transitions"].get("ready").is_none());

    let setup = state::load(&f.journal()).unwrap();
    assert_eq!(setup.schema_version, 6);
    assert_eq!(setup.origin, state::Origin::Adopted);
    assert!(!setup.choices.private);
    let target = setup.public_seed.as_ref().unwrap().target.clone().unwrap();
    assert_eq!(
        target.initial_commit,
        String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
    );
    let suffix = format!(
        "\n\n{}",
        include_str!("../assets/scaffold/append/CONTRIBUTING.md")
    );
    assert_eq!(
        f.git(&root, &["show", "HEAD:CONTRIBUTING.md"]).stdout,
        [b"contributing head\n".as_slice(), suffix.as_bytes()].concat()
    );
    assert_eq!(
        f.git(&root, &["show", ":CONTRIBUTING.md"]).stdout,
        [b"contributing staged\n".as_slice(), suffix.as_bytes()].concat()
    );
    assert_eq!(
        fs::read(root.join("CONTRIBUTING.md")).unwrap(),
        [b"contributing working\n".as_slice(), suffix.as_bytes()].concat()
    );
    assert_eq!(
        f.git(&root, &["show", "HEAD:user.txt"]).stdout,
        b"original\n"
    );
    assert_eq!(
        f.git(&root, &["show", ":user.txt"]).stdout,
        b"user staged\n"
    );
    assert_eq!(fs::read(root.join("user.txt")).unwrap(), b"user working\n");
    assert!(!root.join("deleted.txt").exists());
    assert!(
        String::from_utf8(f.git(&root, &["diff", "--cached", "--name-only"]).stdout)
            .unwrap()
            .contains("deleted.txt")
    );
    assert_eq!(
        fs::read(root.join("untracked.txt")).unwrap(),
        b"untracked\n"
    );
    thread::sleep(Duration::from_millis(200));
    let native = NativeControl::start(&f, &target);
    let before = seed.stub.requests().len();
    seed.script(registering(accepted(&target)));

    let mut resume = adopted_env(&f, &root.join("sub"), &seed.config());
    let ready = run(resume_request("10s"), &mut resume).unwrap();

    assert_eq!(ready.status, "ready");
    assert_eq!(ready.visibility.as_deref(), Some("public"));
    assert_eq!(fs::read(root.join("README.md")).unwrap(), readme);
    assert_eq!(f.state()["schema_version"], 6);
    assert_eq!(f.state()["public_seed"]["confirmation"]["url"], URL);
    assert_eq!(f.state()["transitions"]["ready"], "complete");
    let requests = seed.stub.requests();
    assert_eq!(
        (requests[before].method.as_str(), requests[before].query()),
        ("GET", None)
    );
    assert_eq!(seed.stub.count("PUT"), 1);
    assert_eq!(native.wait_for_commands(6), ANNOUNCE);
}

#[test]
fn public_adoption_timeout_and_refusal_guidance_only_resume_with_init() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Owner guidance"])
            .status
            .success()
    );
    let seed = Seed::start();
    let mut request = public_adoption_request(true, false);
    request.timeout = Some("1ms".into());
    let timeout = run(request, &mut adopted_env(&f, &root, &seed.config())).unwrap_err();
    assert_eq!(timeout.code, "tool_failed");
    assert!(timeout.message.contains("timed out"));
    assert_adopted_failure_guidance(&timeout, &root);

    seed.script(registered("failed", Some("not-public"), URL));
    let mut request = resume_request("2s");
    request.no_update_existing = None;
    let refused = run(request, &mut adopted_env(&f, &root, &seed.config())).unwrap_err();
    assert_eq!(refused.code, "public_unavailable");
    assert!(refused.message.contains("not-public"), "{refused}");
    assert_adopted_failure_guidance(&refused, &root);
    assert!(seed.methods().iter().any(|method| method == "GET"));
    assert!(f.state()["public_seed"]["confirmation"].is_null());
    assert!(f.state()["transitions"].get("ready").is_none());
}

#[test]
fn public_adoption_override_preserves_occupied_guidance_and_binding_choices() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Owner guidance"])
            .status
            .success()
    );
    let original = fs::read(root.join("CONTRIBUTING.md")).unwrap();
    let mut request = public_adoption_request(true, false);
    request.timeout = Some("1ms".into());
    let error = run(request, &mut adopted_env(&f, &root, &fixture_registry())).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), original);
    assert!(
        root.join(".agents/skills/weforge-radicle/SKILL.md")
            .is_file()
    );
    assert_eq!(f.state()["schema_version"], 6);
    assert_eq!(f.state()["scaffold"]["CONTRIBUTING.md"]["skipped"], true);
    assert!(
        error
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains("CONTRIBUTING.md") && warning.contains("Skipped") })
    );
    assert!(f.state()["public_seed"]["target"].is_object());

    let before = fs::read(f.journal()).unwrap();
    let conflict = run(
        public_adoption_request(false, false),
        &mut adopted_env(&f, &root, &fixture_registry()),
    )
    .unwrap_err();
    assert_eq!(conflict.code, "choice_conflict");
    assert_eq!(fs::read(f.journal()).unwrap(), before);
    assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), original);
}

#[test]
fn public_manual_adoption_uses_existing_or_user_created_head_without_staging_guidance() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "committed guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing guidance"])
            .status
            .success()
    );
    fs::write(root.join("CONTRIBUTING.md"), "staged guidance\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    fs::write(root.join("CONTRIBUTING.md"), "working guidance\n").unwrap();
    let head = String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut request = public_adoption_request(false, true);
    request.timeout = Some("1ms".into());
    let error = run(request, &mut adopted_env(&f, &root, &fixture_registry())).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    let setup = state::load(&f.journal()).unwrap();
    assert_eq!(setup.schema_version, 6);
    assert_eq!(setup.initial_commit.as_deref(), Some(head.as_str()));
    assert_eq!(
        setup
            .public_seed
            .as_ref()
            .unwrap()
            .target
            .as_ref()
            .unwrap()
            .initial_commit,
        head
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert!(
        error
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains("uncommitted") && warning.contains("push") })
    );

    let f = Fixture::new();
    let root = independent(&f, false);
    fs::write(root.join("CONTRIBUTING.md"), "unborn guidance\n").unwrap();
    let mut request = public_adoption_request(false, true);
    request.timeout = Some("1ms".into());
    let prerequisite = run(
        request.clone(),
        &mut adopted_env(&f, &root, &fixture_registry()),
    )
    .unwrap_err();
    assert_eq!(prerequisite.code, "initial_commit_required");
    assert_eq!(f.state()["schema_version"], 6);
    assert!(f.state()["rid"].is_null());
    assert!(f.state()["public_seed"]["target"].is_null());
    assert!(
        f.git(&root, &["commit", "-m", "Owner initial commit"])
            .status
            .success()
    );
    let chosen = String::from_utf8(f.git(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let index = fs::read(root.join(".git/index")).unwrap();
    let resumed = run(request, &mut adopted_env(&f, &root, &fixture_registry())).unwrap_err();
    assert_eq!(resumed.code, "tool_failed");
    let setup = state::load(&f.journal()).unwrap();
    assert_eq!(setup.initial_commit.as_deref(), Some(chosen.as_str()));
    assert_eq!(
        setup
            .public_seed
            .as_ref()
            .unwrap()
            .target
            .as_ref()
            .unwrap()
            .initial_commit,
        chosen
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert!(
        resumed
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains("uncommitted") && warning.contains("push") })
    );
}

#[test]
fn public_adoption_unsafe_and_changed_guidance_fail_closed() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let external = f.temp.path().join("external");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("precious"), "external\n").unwrap();
    std::os::unix::fs::symlink(&external, root.join(".agents")).unwrap();
    let external_before = support::snapshot(&external);
    let mut request = public_adoption_request(true, false);
    request.timeout = Some("1ms".into());
    let error = run(request, &mut adopted_env(&f, &root, &fixture_registry())).unwrap_err();
    assert_eq!(error.code, "tool_failed");
    assert_eq!(support::snapshot(&external), external_before);
    assert_eq!(
        f.state()["scaffold"][".agents/skills/weforge-radicle/SKILL.md"]["skipped"],
        true
    );
    assert!(
        error
            .report()
            .warnings
            .iter()
            .any(|warning| { warning.contains(".agents/skills/weforge-radicle/SKILL.md") })
    );

    let f = Fixture::new();
    let root = independent(&f, true);
    let mut env = adopted_env(&f, &root, &fixture_registry());
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::ScaffoldIntent {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(public_adoption_request(false, false), &mut env)
            .unwrap_err()
            .code,
        "interrupted"
    );
    fs::write(root.join("README.md"), "intervening staged guidance\n").unwrap();
    assert!(f.git(&root, &["add", "README.md"]).status.success());
    fs::remove_file(root.join("README.md")).unwrap();
    let before = support::snapshot(f.temp.path());
    let conflict = run(
        public_adoption_request(false, false),
        &mut adopted_env(&f, &root, &fixture_registry()),
    )
    .unwrap_err();
    assert_eq!(conflict.code, "state_conflict");
    assert_eq!(support::snapshot(f.temp.path()), before);
    assert!(f.state()["public_seed"]["target"].is_null());
    assert!(f.state()["transitions"].get("ready").is_none());
}

#[test]
fn hostile_registry_results_never_create_false_readiness() {
    for behavior in ["extra member", "wrong signer", "bad-signature", "empty url"] {
        let f = Fixture::new();
        let root = independent(&f, true);
        let seed = Seed::start();
        let mut request = public_adoption_request(true, false);
        request.timeout = Some("1ms".into());
        assert_eq!(
            run(request, &mut adopted_env(&f, &root, &seed.config()))
                .unwrap_err()
                .code,
            "tool_failed"
        );
        let target = target(&f);
        let _native = NativeControl::start(&f, &target);
        let rid = target.rid.clone();
        match behavior {
            "extra member" => seed.script(|_| {
                let mut body: serde_json::Value =
                    serde_json::from_str(&registry::status_body(true, None, None, URL)).unwrap();
                body["receipt"] = serde_json::json!({"verified": true});
                respond(200, body.to_string())
            }),
            "wrong signer" => seed.script(registering(move || {
                respond(200, registry::added_body(&rid, RECEIVER_NID, true))
            })),
            "bad-signature" => seed.script(registering(|| {
                respond(401, registry::error_body("bad-signature", false))
            })),
            _ => seed.script(registered("verified", None, "")),
        }

        let error = run(
            resume_request("10s"),
            &mut adopted_env(&f, &root, &seed.config()),
        )
        .unwrap_err();

        // The extra member is ignored; the target status that lacks a target
        // result is what breaks. A signature the seed refuses is the seed's
        // refusal, which only its operator can resolve.
        let expected = if behavior == "bad-signature" {
            "public_unavailable"
        } else {
            "tool_verification_failed"
        };
        assert_eq!(error.code, expected, "{behavior}: {error}");
        assert!(seed.methods().iter().any(|method| method == "GET"));
        assert!(seed.stub.count("PUT") <= 1, "{behavior}");
        assert_not_ready(&f, behavior);
    }
}

#[test]
fn public_adoption_interruption_resume_preserves_target_and_three_git_views() {
    for boundary in [
        Boundary::ScaffoldWritten,
        Boundary::RefPublished,
        Boundary::SeedConfigIntent,
        Boundary::SeedConfigComplete,
        Boundary::ReadySaved,
    ] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "head guidance\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guidance"])
                .status
                .success()
        );
        fs::write(root.join("CONTRIBUTING.md"), "index guidance\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        fs::write(root.join("CONTRIBUTING.md"), "worktree guidance\n").unwrap();
        let mut env = adopted_env(&f, &root, &fixture_registry());
        env.fault_hook = Some(Box::new(move |seen, _| {
            if seen == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        let interrupted = run(public_adoption_request(false, false), &mut env).unwrap_err();
        assert_eq!(interrupted.code, "interrupted", "{boundary:?}");
        let operation_id = f.state()["id"].clone();

        let mut resume = public_adoption_request(false, false);
        resume.timeout = Some("1ms".into());
        let incomplete = run(
            resume.clone(),
            &mut adopted_env(&f, &root, &fixture_registry()),
        )
        .unwrap_err();
        assert_eq!(incomplete.code, "tool_failed", "{boundary:?}");
        let first = state::load(&f.journal()).unwrap();
        let target = first.public_seed.as_ref().unwrap().target.clone().unwrap();
        let suffix = format!(
            "\n\n{}",
            include_str!("../assets/scaffold/append/CONTRIBUTING.md")
        );
        assert_eq!(
            f.git(&root, &["show", "HEAD:CONTRIBUTING.md"]).stdout,
            [b"head guidance\n".as_slice(), suffix.as_bytes()].concat(),
            "{boundary:?} HEAD"
        );
        assert_eq!(
            f.git(&root, &["show", ":CONTRIBUTING.md"]).stdout,
            [b"index guidance\n".as_slice(), suffix.as_bytes()].concat(),
            "{boundary:?} index"
        );
        assert_eq!(
            fs::read(root.join("CONTRIBUTING.md")).unwrap(),
            [b"worktree guidance\n".as_slice(), suffix.as_bytes()].concat(),
            "{boundary:?} worktree"
        );

        let head = f.git(&root, &["rev-parse", "HEAD"]).stdout;
        let index = fs::read(root.join(".git/index")).unwrap();
        let worktree = fs::read(root.join("CONTRIBUTING.md")).unwrap();
        let rerun = run(resume, &mut adopted_env(&f, &root, &fixture_registry())).unwrap_err();
        assert_eq!(rerun.code, "tool_failed", "{boundary:?}");
        let final_op = state::load(&f.journal()).unwrap();
        assert_eq!(final_op.id, operation_id.as_str().unwrap());
        assert_eq!(final_op.public_seed.as_ref().unwrap().target, Some(target));
        assert_eq!(f.git(&root, &["rev-parse", "HEAD"]).stdout, head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), worktree);
    }
}

/// A fake native control socket answering the announcement commands.
struct NativeControl {
    path: PathBuf,
    commands: CommandLog,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl NativeControl {
    fn start(f: &Fixture, target: &SeedTarget) -> Self {
        Self::start_with_options(f, target, false)
    }

    fn start_with_first_connection_failure(f: &Fixture, target: &SeedTarget) -> Self {
        Self::start_with_options(f, target, true)
    }

    #[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
    fn start_with_options(f: &Fixture, target: &SeedTarget, fail_first_session: bool) -> Self {
        let profile = ::radicle::profile::Home::load(f.home.join(".radicle")).unwrap();
        let path = profile.socket_default();
        let _ = fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let commands: CommandLog = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let command_log = Arc::clone(&commands);
        let stop_flag = Arc::clone(&stop);
        let expected_rid = target.rid.clone();
        let creator = target.creator_nid.clone();
        let fail_first_session_flag = fail_first_session;
        let worker = thread::spawn(move || {
            let mut sessions = 0;
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_millis(100)))
                            .unwrap();
                        let mut line = String::new();
                        let read = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                        if let Err(error) = read {
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                            ) {
                                continue;
                            }
                            break;
                        }
                        if line.is_empty() {
                            continue;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                        let command: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let name = command["command"].as_str().unwrap().to_owned();
                        if name == "session" {
                            assert_eq!(command["nid"], RECEIVER_NID);
                        }
                        let (log, wake) = &*command_log;
                        log.lock().unwrap().push(command.clone());
                        wake.notify_all();
                        if fail_first_session_flag && name == "session" && sessions == 0 {
                            sessions += 1;
                            continue;
                        }
                        let response = match name.as_str() {
                            "session" if sessions == 0 => {
                                sessions += 1;
                                "null".to_owned()
                            }
                            "session" if fail_first_session_flag && sessions == 1 => {
                                sessions += 1;
                                "null".to_owned()
                            }
                            "session" => format!(
                                r#"{{"nid":"{RECEIVER_NID}","link":"outbound","addr":"127.0.0.1:8776","state":{{"connected":{{"since":1699983994234}}}}}}"#
                            ),
                            "connect" => {
                                assert_eq!(
                                    command["addr"],
                                    format!("{RECEIVER_NID}@127.0.0.1:8776")
                                );
                                assert_eq!(command["opts"]["persistent"], true);
                                assert!(command["opts"].get("timeout").is_some());
                                r#"{"status":"connected"}"#.to_owned()
                            }
                            "addInventory" => {
                                assert_eq!(command["rid"], expected_rid);
                                "{}".to_owned()
                            }
                            "announceInventory" => {
                                assert_eq!(
                                    command,
                                    serde_json::json!({"command":"announceInventory"})
                                );
                                "{}".to_owned()
                            }
                            "announceRefsFor" => {
                                assert_eq!(command["rid"], expected_rid);
                                assert_eq!(command["namespaces"], serde_json::json!([creator]));
                                format!(r#"{{"remote":"{creator}","at":"{}"}}"#, "a".repeat(40))
                            }
                            other => panic!("unexpected native control command: {other}"),
                        };
                        stream.write_all(response.as_bytes()).unwrap();
                        stream.write_all(b"\n").unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            path,
            commands,
            stop,
            worker: Some(worker),
        }
    }

    fn log(&self) -> CommandLog {
        Arc::clone(&self.commands)
    }

    fn wait_for_commands(&self, expected: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let (log, wake) = &*self.commands;
        let mut commands = log.lock().unwrap();
        while commands.len() < expected {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out observing native commands");
            let (next, timeout) = wake.wait_timeout(commands, remaining).unwrap();
            commands = next;
            assert!(!timeout.timed_out() || commands.len() >= expected);
        }
        let names = commands
            .iter()
            .map(|command| command["command"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(names.len(), expected);
        names
    }
}

impl Drop for NativeControl {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut wake) = std::os::unix::net::UnixStream::connect(&self.path) {
            let _ = wake.write_all(b"\n");
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}
