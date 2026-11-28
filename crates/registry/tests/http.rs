//! `registry serve` startup, serving and shutdown.

use std::io::{BufRead as _, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use registry_core::Registry;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use test_fixture::{TempDir, http};

const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_registry")
}

fn arguments<'a>(ledger: &'a Path, home: &'a Path, host: &'a str) -> Vec<&'a str> {
    vec![
        "--ledger",
        ledger.to_str().expect("UTF-8 ledger"),
        "--rad-home",
        home.to_str().expect("UTF-8 profile"),
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--public-host",
        host,
    ]
}

fn failed(output: &Output) -> Value {
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let line: Value = serde_json::from_str(&stderr).expect("failure JSON");
    assert_eq!(line["event"], "registry-failed");
    assert!(line["error"].is_string());
    line
}

#[test]
fn a_command_line_error_is_a_plain_message_and_exits_two() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");
    let valid = arguments(&ledger, &home, "seed.example.com");
    let unknown = [valid.clone(), vec!["--unknown"]].concat();
    let missing = valid[..valid.len() - 2].to_vec();
    let mut unparsable = valid.clone();
    unparsable[6] = "not-an-address";
    let global = valid[4..].to_vec();

    for arguments in [unknown, missing, unparsable, global] {
        let output = Command::new(binary())
            .args(&arguments)
            .output()
            .expect("run registry serve");

        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert!(output.stdout.is_empty(), "{arguments:?}");
        let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(!stderr.contains("registry-failed"), "{stderr}");
    }
}

#[test]
fn refuses_to_start_without_an_existing_ledger() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("missing.sqlite3");

    let output = Command::new(binary())
        .args(arguments(&ledger, &home, "seed.example.com"))
        .output()
        .expect("run registry serve");

    failed(&output);
    assert!(!ledger.exists());
}

#[test]
fn refuses_a_public_host_that_is_not_lowercase() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");

    let output = Command::new(binary())
        .args(arguments(&ledger, &home, "Seed.Example.com"))
        .output()
        .expect("run registry serve");

    assert_eq!(
        failed(&output)["error"],
        "public host must be a lowercase hostname without scheme, port, or path"
    );
}

#[test]
fn refuses_an_explorer_url_that_is_not_an_https_origin() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");

    for explorer in [
        "http://explorer.example.com",
        "https://explorer.example.com/",
        "https://Explorer.example.com",
    ] {
        let output = Command::new(binary())
            .args(arguments(&ledger, &home, "seed.example.com"))
            .args(["--explorer-url", explorer])
            .output()
            .expect("run registry serve");

        failed(&output);
    }
}

/// Status addresses `serve` refuses for every service's flag.
const REFUSED_STATUS_URLS: [&str; 5] = [
    "http://status.example.com/status/",
    "https://status.example.com/status",
    "https://status.example.com:8443/status/",
    "https://status.example.com/status/?page=1",
    "https://Status.example.com/status/",
];

/// Assert that `serve` refuses each of [`REFUSED_STATUS_URLS`] given to
/// `--<service>-status-url`, naming the service.
fn refuses_status_urls(service: &str) {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");

    for url in REFUSED_STATUS_URLS {
        let output = Command::new(binary())
            .args(arguments(&ledger, &home, "seed.example.com"))
            .args([&format!("--{service}-status-url"), url])
            .output()
            .expect("run registry serve");

        assert_eq!(
            failed(&output)["error"],
            format!(
                "{service} status URL must be https://, a lowercase hostname and a path of \
                 letters, digits, -, ., _ and ~ segments ending in /, without port, userinfo, \
                 query or fragment"
            ),
            "{url}"
        );
    }
}

#[test]
fn refuses_a_pages_status_url_that_is_not_an_https_directory() {
    refuses_status_urls("pages");
}

#[test]
fn a_releases_status_url_is_validated_as_pages_is() {
    refuses_status_urls("releases");
}

#[test]
fn serves_on_the_reported_address_until_sigterm() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");
    let mut child = Command::new(binary())
        .args(arguments(&ledger, &home, "seed.example.com"))
        .args(["--explorer-url", "https://explorer.example.com"])
        .args(["--pages-status-url", "https://pages.example.com/status/"])
        .args([
            "--releases-status-url",
            "https://releases.example.com/status/",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start registry serve");
    let mut first = String::new();
    BufReader::new(child.stderr.take().expect("stderr"))
        .read_line(&mut first)
        .expect("read startup line");
    let line: Value = serde_json::from_str(&first).expect("startup JSON");
    assert_eq!(line["event"], "registry-listening");
    let version = line["version"].as_str().expect("version");
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let commit = line["commit"]
        .as_str()
        .expect("a build from this checkout names its commit");
    let listening = line["address"].as_str().expect("address");
    assert_eq!(
        first,
        format!(
            "{{\"event\":\"registry-listening\",\"address\":\"{listening}\",\
             \"version\":\"{version}\",\"commit\":\"{commit}\"}}\n"
        )
    );
    let address: SocketAddr = line["address"]
        .as_str()
        .expect("address")
        .parse()
        .expect("socket address");

    let response = http(address, "POST", "/registry/v1/challenges", &[]);
    assert_eq!(response.status, 201, "{}", response.body);
    assert_eq!(response.json()["expires_in"], 60);
    let status = http(
        address,
        "GET",
        &format!("/registry/v1/repositories/{RID}"),
        &[],
    );
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(
        status.json()["url"],
        format!("https://explorer.example.com/nodes/seed.example.com/{RID}")
    );
    let service = http(address, "GET", "/registry/v1/services/ci", &[]);
    assert_eq!(service.status, 200, "{}", service.body);
    assert_eq!(service.header("cache-control"), Some("no-store"));
    assert_eq!(
        service.json(),
        serde_json::json!({"service": "ci", "node": null, "repositories": []})
    );
    assert_eq!(
        http(address, "GET", "/registry/v1/services/pages", &[]).status,
        404
    );
    let discovery = http(address, "GET", "/registry", &[]);
    assert_eq!(discovery.status, 200, "{}", discovery.body);
    assert_eq!(discovery.header("cache-control"), Some("no-store"));
    assert_eq!(
        discovery.json(),
        serde_json::json!({"service": "registry", "version": version, "commit": commit,
                           "contracts": ["weforge-registry-v1"],
                           "services": {"pages": {"status": "https://pages.example.com/status/"},
                                        "releases": {"status": "https://releases.example.com/status/"}}})
    );
    assert_eq!(http(address, "GET", "/registry/v1", &[]).status, 404);

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    assert!(child.wait().expect("wait for registry serve").success());
}

/// Wait up to ten seconds for `child` to exit; a child still running then is
/// killed and reported as `None`, so a lost signal fails rather than hangs.
fn wait_bounded(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("poll registry serve") {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[test]
fn serve_starts_without_rad_and_stops_on_a_signal_as_soon_as_it_listens() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");
    let valid = arguments(&ledger, &home, "seed.example.com");
    let arguments = [&valid[..4], &["--rad", "/nonexistent/rad"], &valid[4..]].concat();
    for signal in [Signal::INT, Signal::TERM] {
        let mut child = Command::new(binary())
            .args(&arguments)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start registry serve");
        let mut first = String::new();
        BufReader::new(child.stderr.take().expect("stderr"))
            .read_line(&mut first)
            .expect("read startup line");
        let line: Value = serde_json::from_str(&first).expect("startup JSON");
        assert_eq!(line["event"], "registry-listening", "{first}");

        kill_process(Pid::from_child(&child), signal).expect("signal registry serve");
        let status = wait_bounded(&mut child);
        assert!(
            status.is_some_and(|status| status.success()),
            "{signal:?}: {status:?}"
        );
    }
}

#[test]
fn serve_starts_on_a_version_1_ledger_and_answers_migration_pending() {
    let root = TempDir::new();
    let home = root.0.join("profile");
    std::fs::create_dir(&home).expect("create profile");
    let ledger = root.0.join("ledger.sqlite3");
    registry_testing::version1_ledger(&ledger);
    let mut child = Command::new(binary())
        .args(arguments(&ledger, &home, "seed.example.com"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start registry serve");
    let mut first = String::new();
    BufReader::new(child.stderr.take().expect("stderr"))
        .read_line(&mut first)
        .expect("read startup line");
    let line: Value = serde_json::from_str(&first).expect("startup JSON");
    assert_eq!(line["event"], "registry-listening", "{first}");
    let address: SocketAddr = line["address"]
        .as_str()
        .expect("address")
        .parse()
        .expect("socket address");
    for path in [
        "/registry/v1/services/ci".to_owned(),
        format!("/registry/v1/repositories/{RID}"),
    ] {
        let response = http(address, "GET", &path, &[]);
        assert_eq!(response.status, 503, "{}", response.body);
        assert_eq!(response.json()["error"]["code"], "migration-pending");
        assert_eq!(response.json()["error"]["retryable"], true);
    }
    assert_eq!(http(address, "GET", "/registry", &[]).status, 200);
    assert_eq!(
        http(address, "POST", "/registry/v1/challenges", &[]).status,
        201
    );
    kill_process(Pid::from_child(&child), Signal::TERM).expect("signal registry serve");
    let status = wait_bounded(&mut child);
    assert!(status.is_some_and(|status| status.success()), "{status:?}");
}

#[test]
fn serve_stops_before_listening_on_every_other_ledger_error() {
    for version in [3, 2] {
        let root = TempDir::new();
        let home = root.0.join("profile");
        std::fs::create_dir(&home).expect("create profile");
        let ledger = root.0.join("ledger.sqlite3");
        if version == 3 {
            Registry::open(&ledger).expect("create ledger");
        } else {
            registry_testing::version1_ledger(&ledger);
        }
        sqlite::open(&ledger)
            .expect("ledger")
            .execute(format!("PRAGMA user_version = {version}"))
            .expect("set version");
        let output = Command::new(binary())
            .args(arguments(&ledger, &home, "seed.example.com"))
            .output()
            .expect("run registry serve");
        failed(&output);
        assert!(ledger.exists());
        let connection = sqlite::open(&ledger).expect("ledger");
        let mut statement = connection
            .prepare("PRAGMA user_version")
            .expect("version query");
        assert_eq!(statement.next().expect("read version"), sqlite::State::Row);
        assert_eq!(statement.read::<i64, _>(0).expect("version"), version);
    }
}
