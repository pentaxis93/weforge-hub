//! The `observatory` binary's exit status, diagnostics and output file.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use weforge_registry::Registry;
use weforge_test_fixture::TempDir;

fn stats(ledger: &Path, rad_home: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_observatory"))
        .arg("stats")
        .arg("--ledger")
        .arg(ledger)
        .arg("--rad-home")
        .arg(rad_home)
        .arg("--output")
        .arg(output)
        .env_remove("RAD_HOME")
        .output()
        .expect("run observatory")
}

#[test]
fn an_empty_registry_publishes_zero_counts_silently() {
    let root = TempDir::new();
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");
    let home = root.0.join("home");
    fs::create_dir(&home).expect("create profile");
    let output = root.0.join("stats.json");

    let result = stats(&ledger, &home, &output);

    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(
        result.stdout.is_empty() && result.stderr.is_empty(),
        "{result:?}"
    );
    let file: Value =
        serde_json::from_slice(&fs::read(&output).expect("read output")).expect("output JSON");
    assert_eq!(file["version"], 1);
    assert_eq!(
        file["stats"],
        serde_json::json!({
            "identities": 0, "repositories": 0, "issues": 0,
            "commits": 0, "patches": 0, "releases": 0
        })
    );
    let generated_at = file["generatedAt"].as_str().expect("generatedAt");
    assert_eq!(generated_at.len(), 20, "{generated_at}");
    assert!(generated_at.ends_with('Z'), "{generated_at}");
}

#[test]
fn a_failed_run_exits_one_and_keeps_the_previous_file() {
    let root = TempDir::new();
    let home = root.0.join("home");
    fs::create_dir(&home).expect("create profile");
    let output = root.0.join("stats.json");
    fs::write(&output, "previous\n").expect("write previous file");

    let result = stats(&root.0.join("missing.sqlite3"), &home, &output);

    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.starts_with("observatory: "), "{stderr}");
    assert!(stderr.contains("ledger"), "{stderr}");
    assert_eq!(fs::read_to_string(&output).expect("read"), "previous\n");
    assert!(!root.0.join("missing.sqlite3").exists());
}

#[test]
fn a_rad_home_that_is_not_a_directory_is_refused() {
    let root = TempDir::new();
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");
    let output = root.0.join("stats.json");

    let result = stats(&ledger, &root.0.join("missing-home"), &output);

    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Radicle home"),
        "{result:?}"
    );
    assert!(!output.exists());
}

#[test]
fn an_unknown_command_is_a_usage_error() {
    let result = Command::new(env!("CARGO_BIN_EXE_observatory"))
        .arg("almanac")
        .output()
        .expect("run observatory");

    assert_eq!(result.status.code(), Some(2), "{result:?}");
}

#[test]
fn a_registered_repository_with_missing_storage_keeps_the_previous_file() {
    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

    let root = TempDir::new();
    let ledger = root.0.join("ledger.sqlite3");
    Registry::open(&ledger).expect("create ledger");
    sqlite::open(&ledger)
        .expect("open ledger")
        .execute(format!(
            "INSERT INTO repositories VALUES ('{RID}', '2026-09-27T08:00:00Z')"
        ))
        .expect("register repository");
    let home = root.0.join("home");
    fs::create_dir(&home).expect("create profile without repository storage");
    let output_dir = root.0.join("published");
    fs::create_dir(&output_dir).expect("create output directory");
    let output = output_dir.join("stats.json");
    let previous = b"previous stats\n";
    fs::write(&output, previous).expect("write previous file");

    let result = stats(&ledger, &home, &output);

    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.starts_with("observatory: "), "{stderr}");
    assert!(stderr.contains(RID), "{stderr}");
    assert_eq!(fs::read(&output).expect("read previous file"), previous);
    let beside_output = fs::read_dir(&output_dir)
        .expect("read output directory")
        .map(|entry| entry.expect("read directory entry").file_name())
        .collect::<Vec<_>>();
    assert_eq!(beside_output, ["stats.json"]);
}
