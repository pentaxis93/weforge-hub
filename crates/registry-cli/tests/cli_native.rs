use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use weforge_test_fixture::{
    Node, TempDir, auth, command, connect, named_repository, nid, rad, repository, run,
    write_executable,
};

const RID_ALL: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const RID_FOLLOWED: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
const RID_BLOCKED: &str = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";

fn registry<I, S>(arguments: I, home: &Path) -> (Output, Value)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = run(
        &PathBuf::from(env!("CARGO_BIN_EXE_registry")),
        arguments,
        home,
        None,
        None,
        false,
    );
    let value = serde_json::from_slice(&output.stdout).expect("parse registry envelope");
    (output, value)
}

/// Run `registry` against `ledger` and the `seed` profile with `rad`.
fn registry_at(rad: &Path, ledger: &Path, seed: &Path, arguments: &[&str]) -> (Output, Value) {
    let mut all = vec![
        "--ledger",
        ledger.to_str().expect("UTF-8 ledger"),
        "--rad-home",
        seed.to_str().expect("UTF-8 seed"),
        "--rad",
        rad.to_str().expect("UTF-8 Radicle binary"),
    ];
    all.extend_from_slice(arguments);
    registry(all, seed)
}

/// RIDs with a ledger row and pending `(rid, requested_by)` rows.
type LedgerRows = (Vec<String>, Vec<(String, Option<String>)>);

fn ledger_rows(ledger: &Path) -> LedgerRows {
    let connection = sqlite::open(ledger).expect("open registry ledger");
    let mut recorded = Vec::new();
    let mut statement = connection
        .prepare("SELECT rid FROM repositories ORDER BY rid")
        .expect("select repositories");
    while statement.next().expect("read repository") == sqlite::State::Row {
        recorded.push(statement.read(0).expect("rid"));
    }
    let mut pending = Vec::new();
    let mut statement = connection
        .prepare("SELECT rid, requested_by FROM pending ORDER BY rid")
        .expect("select pending");
    while statement.next().expect("read pending") == sqlite::State::Row {
        pending.push((
            statement.read(0).expect("rid"),
            statement.read(1).expect("requested_by"),
        ));
    }
    (recorded, pending)
}

/// Every native seeding row as `(id, scope, policy)`, ordered by RID.
fn policies(home: &Path) -> Vec<(String, String, String)> {
    let database = home.join("node/policies.db");
    if !database.exists() {
        return Vec::new();
    }
    let connection = sqlite::open(database).expect("open policy database");
    let mut statement = connection
        .prepare("SELECT id, scope, policy FROM seeding ORDER BY id")
        .expect("select policies");
    let mut rows = Vec::new();
    while statement.next().expect("read policy") == sqlite::State::Row {
        rows.push((
            statement.read(0).expect("id"),
            statement.read(1).expect("scope"),
            statement.read(2).expect("policy"),
        ));
    }
    rows
}

fn allowed(rid: &str) -> Vec<(String, String, String)> {
    vec![(rid.to_owned(), "all".to_owned(), "allow".to_owned())]
}

/// Commit a new file in `work` and return the commit ID.
fn commit(home: &Path, work: &Path, name: &str) -> String {
    fs::write(work.join(name), format!("{name}\n")).expect("write commit content");
    run(
        Path::new("git"),
        ["add", name],
        home,
        Some(work),
        None,
        true,
    );
    run(
        Path::new("git"),
        ["commit", "-qm", name],
        home,
        Some(work),
        None,
        true,
    );
    git_output(home, work, &["rev-parse", "HEAD"])
}

fn git_output(home: &Path, work: &Path, arguments: &[&str]) -> String {
    String::from_utf8(run(Path::new("git"), arguments, home, Some(work), None, true).stdout)
        .expect("UTF-8 Git output")
        .trim()
        .to_owned()
}

/// Publish `refspec` through the pinned `git-remote-rad` beside `rad`.
fn push(rad: &Path, home: &Path, work: &Path, refspec: &str) {
    let path = format!(
        "{}:{}",
        rad.parent().expect("Radicle binary parent").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = command(Path::new("git"), home)
        .current_dir(work)
        .env("PATH", path)
        .args(["push", "rad", refspec])
        .output()
        .expect("run git push");
    assert!(
        output.status.success(),
        "git push {refspec} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A `rad` wrapper that logs each argument list, one call per line.
fn recording_rad(root: &Path, rad: &Path) -> (PathBuf, PathBuf) {
    let log = root.join("rad-calls.log");
    let wrapper = root.join("recording-rad");
    // Not `fs::write`: an in-process write races other tests' forks into
    // ETXTBSY when the wrapper runs; see `write_executable`.
    write_executable(
        &wrapper,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            rad.display()
        ),
    );
    (wrapper, log)
}

fn syncs(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("sync "))
        .map(str::to_owned)
        .collect()
}

#[path = "cli_native/identity.rs"]
mod identity;

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn import_marks_a_followed_allow_policy_for_restore() {
    let rad = rad();
    let root = TempDir::new();
    let home = root.0.join("seed");
    auth(&rad, &home, "seed");
    for (scope, rid) in [("all", RID_ALL), ("followed", RID_FOLLOWED)] {
        run(
            &rad,
            ["seed", "--scope", scope, "--no-fetch", rid],
            &home,
            None,
            None,
            true,
        );
    }
    run(&rad, ["block", RID_BLOCKED], &home, None, None, true);
    let ledger = root.0.join("ledger.sqlite3");

    let (output, value) = registry_at(&rad, &ledger, &home, &["import"]);

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(value["imported"], json!([RID_FOLLOWED, RID_ALL]));
    assert_eq!(value["skipped"], json!([]));
    assert_eq!(value["pending"], json!([RID_FOLLOWED]));
    let (_, blocked) = registry_at(&rad, &ledger, &home, &["status", RID_BLOCKED]);
    assert_eq!(
        blocked["status"]["seeding"],
        json!({"policy": "block", "scope": "all"}),
        "{blocked}"
    );
    assert_eq!(
        ledger_rows(&ledger),
        (
            vec![RID_FOLLOWED.to_owned(), RID_ALL.to_owned()],
            vec![(RID_FOLLOWED.to_owned(), None)]
        )
    );

    let (reconcile_output, reconciled) =
        registry_at(&rad, &ledger, &home, &["reconcile", "--timeout", "30"]);

    assert!(
        reconcile_output.status.success(),
        "{}",
        String::from_utf8_lossy(&reconcile_output.stderr)
    );
    assert_eq!(reconciled["outcomes"][0]["rid"], RID_FOLLOWED);
    assert_eq!(reconciled["outcomes"][0]["action"], "restore");
    assert_eq!(reconciled["outcomes"][0]["result"], "policy-set");
    assert!(ledger_rows(&ledger).1.is_empty());
    let owned =
        |id: &str, scope: &str, policy: &str| (id.to_owned(), scope.to_owned(), policy.to_owned());
    assert_eq!(
        policies(&home),
        [
            owned(RID_FOLLOWED, "all", "allow"),
            owned(RID_BLOCKED, "followed", "block"),
            owned(RID_ALL, "all", "allow"),
        ]
    );
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
#[allow(clippy::too_many_lines)]
fn delegate_lifecycle_verifies_status_restores_and_removes() {
    let rad = rad();
    let root = TempDir::new();
    let seed = root.0.join("seed");
    let creator = root.0.join("creator");
    let outsider = root.0.join("outsider");
    auth(&rad, &seed, "seed");
    auth(&rad, &creator, "creator");
    auth(&rad, &outsider, "outsider");
    let (rid, root_commit) = repository(&rad, &root.0, &creator, "public");
    let work = root.0.join("public-repository");
    let selected = commit(&creator, &work, "selected");
    let descendant = commit(&creator, &work, "descendant");
    push(&rad, &creator, &work, "master");
    run(
        Path::new("git"),
        ["tag", "-a", "initial-tag", "-m", "immutable tag", &selected],
        &creator,
        Some(&work),
        None,
        true,
    );
    let tag = git_output(&creator, &work, &["rev-parse", "initial-tag"]);
    push(&rad, &creator, &work, "refs/tags/initial-tag");
    assert!(selected != root_commit && selected != descendant && tag != selected);
    let creator_nid = nid(&rad, &creator);
    let outsider_nid = nid(&rad, &outsider);
    run(
        &rad,
        ["seed", "--scope", "all", "--no-fetch", &rid],
        &creator,
        None,
        None,
        true,
    );
    let ledger = root.0.join("ledger.sqlite3");
    let nodes = connect(&rad, &creator, &creator_nid, &seed);

    let (added_output, added) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["add", &rid, "--signer", &creator_nid],
    );

    assert!(added_output.status.success(), "{added}");
    assert_eq!(added["added"], true);
    assert_eq!(added["registered"], true, "{added}");
    assert_eq!(
        added["reconcile"]["outcomes"],
        json!([{"rid": rid, "action": "add", "result": "verified", "error": null}])
    );
    assert_eq!(
        String::from_utf8(added_output.stderr).expect("UTF-8 journal"),
        format!(
            "{{\"event\":\"registry-request\",\"via\":\"cli\",\"action\":\"add\",\"rid\":\"{rid}\",\"signer_nid\":\"{creator_nid}\",\"ok\":true,\"error_code\":null,\"client\":null}}\n"
        )
    );
    assert_eq!(ledger_rows(&ledger), (vec![rid.clone()], Vec::new()));
    assert_eq!(policies(&seed), allowed(&rid));

    let storage = seed.join("storage").join(rid.trim_start_matches("rad:"));
    assert_eq!(
        git_output(&seed, &storage, &["cat-file", "-t", &tag]),
        "tag"
    );
    let target = |name: &str, initial: &str| {
        let path = root.0.join(format!("{name}.json"));
        fs::write(
            &path,
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "rid": rid,
                "creator_nid": creator_nid,
                "branch": "refs/heads/master",
                "initial_commit": initial,
            }))
            .expect("serialize target"),
        )
        .expect("write target");
        path.to_str().expect("UTF-8 target").to_owned()
    };
    let (_, status) = registry_at(
        &rad,
        &ledger,
        &seed,
        &[
            "status",
            &rid,
            "--target",
            &target("selected", &selected),
            "--public-host",
            "seed.example.com",
        ],
    );
    let value = &status["status"];
    assert_eq!(value["registered"], true, "{status}");
    assert_eq!(value["pending"], Value::Null);
    assert_eq!(value["seeding"], json!({"policy": "allow", "scope": "all"}));
    assert_eq!(
        value["delegates"],
        json!([{"nid": creator_nid, "branches": {"refs/heads/master": descendant}}])
    );
    assert_eq!(
        value["target"],
        json!({"verification": "verified", "error_code": null})
    );
    assert_eq!(
        value["url"],
        format!("https://seed.example.com/nodes/seed.example.com/{rid}")
    );
    let (_, tagged) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["status", &rid, "--target", &target("tag", &tag)],
    );
    assert_eq!(
        tagged["status"]["target"],
        json!({"verification": "failed", "error_code": "content-unavailable"})
    );

    let (refused_output, refused) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["remove", &rid, "--signer", &outsider_nid, "--no-reconcile"],
    );
    assert_eq!(refused_output.status.code(), Some(1));
    assert_eq!(refused["error"]["code"], "not-delegate");
    assert_eq!(refused["error"]["retryable"], false);
    assert_eq!(ledger_rows(&ledger), (vec![rid.clone()], Vec::new()));
    assert_eq!(policies(&seed), allowed(&rid));
    drop(nodes);

    run(&rad, ["unseed", &rid], &seed, None, None, true);
    fs::remove_dir_all(&storage).expect("remove seeded repository storage");
    assert!(policies(&seed).is_empty());
    let nodes = connect(&rad, &creator, &creator_nid, &seed);
    let (_, restored) = registry_at(&rad, &ledger, &seed, &["restore", "--timeout", "60"]);
    assert_eq!(
        restored["outcomes"],
        json!([{"rid": rid, "action": "restore", "result": "policy-set", "error": null}]),
        "{restored}"
    );
    assert!(ledger_rows(&ledger).1.is_empty());
    assert_eq!(policies(&seed), allowed(&rid));
    assert!(storage.is_dir());

    let (removed_output, removed) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["remove", &rid, "--signer", &creator_nid],
    );
    assert!(removed_output.status.success(), "{removed}");
    assert_eq!(removed["removed"], true);
    assert_eq!(removed["reconcile"]["outcomes"][0]["result"], "removed");
    assert_eq!(ledger_rows(&ledger), (Vec::new(), Vec::new()));
    assert!(policies(&seed).is_empty());
    assert!(!storage.exists());
    drop(nodes);
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
#[allow(clippy::too_many_lines)]
fn non_delegate_add_is_fetched_once_and_expiry_skips_fetch() {
    let rad = rad();
    let root = TempDir::new();
    let seed = root.0.join("seed");
    let creator = root.0.join("creator");
    let outsider = root.0.join("outsider");
    auth(&rad, &seed, "seed");
    auth(&rad, &creator, "creator");
    auth(&rad, &outsider, "outsider");
    let (rid, _) = repository(&rad, &root.0, &creator, "public");
    let creator_nid = nid(&rad, &creator);
    let outsider_nid = nid(&rad, &outsider);
    run(
        &rad,
        ["seed", "--scope", "all", "--no-fetch", &rid],
        &creator,
        None,
        None,
        true,
    );
    let ledger = root.0.join("ledger.sqlite3");
    let (_, added) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["add", &rid, "--signer", &outsider_nid, "--no-reconcile"],
    );
    assert_eq!(added["ok"], true);
    let unverified_rows = (
        vec![rid.clone()],
        vec![(rid.clone(), Some(outsider_nid.clone()))],
    );
    assert_eq!(ledger_rows(&ledger), unverified_rows);

    let (premature_output, premature) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["remove", &rid, "--signer", &creator_nid, "--no-reconcile"],
    );
    assert_eq!(premature_output.status.code(), Some(1));
    assert_eq!(premature["error"]["code"], "unverified-add");
    assert_eq!(premature["error"]["retryable"], true);
    assert_eq!(ledger_rows(&ledger), unverified_rows);

    let nodes = connect(&rad, &creator, &creator_nid, &seed);
    let (recording, log) = recording_rad(&root.0, &rad);
    let (_, rejected) = registry_at(
        &recording,
        &ledger,
        &seed,
        &["reconcile", "--timeout", "60"],
    );
    assert_eq!(rejected["outcomes"][0]["result"], "rejected", "{rejected}");
    let fetched = syncs(&log);
    assert_eq!(fetched.len(), 1, "{fetched:?}");
    assert!(fetched[0].ends_with(&format!(" {rid}")), "{fetched:?}");
    assert_eq!(ledger_rows(&ledger), (Vec::new(), Vec::new()));
    assert!(policies(&seed).is_empty());
    let storage = seed.join("storage").join(rid.trim_start_matches("rad:"));
    assert!(!storage.exists());

    let (_, added_again) = registry_at(
        &rad,
        &ledger,
        &seed,
        &["add", &rid, "--signer", &creator_nid, "--no-reconcile"],
    );
    assert_eq!(added_again["ok"], true);
    let connection = sqlite::open(&ledger).expect("open registry ledger");
    let mut expired = connection
        .prepare("UPDATE pending SET requested_at = ? WHERE rid = ?")
        .expect("prepare expiry update");
    expired
        .bind((1, "2000-01-01T00:00:00Z"))
        .expect("bind expiry");
    expired.bind((2, rid.as_str())).expect("bind RID");
    expired.next().expect("expire pending row");
    drop(expired);
    drop(connection);
    fs::remove_file(&log).expect("reset call log");
    let (_, expiry) = registry_at(
        &recording,
        &ledger,
        &seed,
        &["reconcile", "--timeout", "60"],
    );
    assert_eq!(expiry["outcomes"][0]["result"], "rejected", "{expiry}");
    assert!(syncs(&log).is_empty(), "expired add was fetched again");
    assert_eq!(ledger_rows(&ledger), (Vec::new(), Vec::new()));
    assert!(policies(&seed).is_empty());
    drop(nodes);
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
#[allow(clippy::too_many_lines)]
fn authorized_private_repository_is_rejected_by_visibility_gate() {
    let rad = rad();
    let root = TempDir::new();
    let seed = root.0.join("seed");
    let creator = root.0.join("creator");
    auth(&rad, &seed, "seed");
    auth(&rad, &creator, "creator");
    let (rid, _) = repository(&rad, &root.0, &creator, "private");
    let creator_nid = nid(&rad, &creator);
    let seed_did = String::from_utf8(run(&rad, ["self", "--did"], &seed, None, None, true).stdout)
        .expect("UTF-8 seed DID")
        .trim()
        .to_owned();
    run(
        &rad,
        [
            "id",
            "update",
            "--allow",
            &seed_did,
            "--title",
            "Authorize seed",
            "--description",
            "Visibility gate test",
            "--repo",
            &rid,
            "--no-confirm",
        ],
        &creator,
        None,
        None,
        true,
    );
    run(
        &rad,
        ["seed", "--scope", "all", "--no-fetch", &rid],
        &creator,
        None,
        None,
        true,
    );
    let (creator_node, port) = Node::start(&rad, &creator, &[]);
    let address = format!("{creator_nid}@127.0.0.1:{port}");
    let (seed_node, _) = Node::start(&rad, &seed, std::slice::from_ref(&address));
    run(
        &rad,
        ["node", "connect", "--timeout", "10s", &address],
        &seed,
        None,
        None,
        true,
    );
    run(
        &rad,
        ["seed", "--scope", "all", "--no-fetch", &rid],
        &seed,
        None,
        None,
        true,
    );
    run(
        &rad,
        [
            "sync",
            "--fetch",
            "--timeout",
            "60s",
            "--seed",
            &creator_nid,
            &rid,
        ],
        &seed,
        None,
        None,
        true,
    );
    let ledger = root.0.join("ledger.sqlite3");
    let (_, added) = registry(
        [
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            seed.to_str().expect("UTF-8 seed"),
            "--rad",
            rad.to_str().expect("UTF-8 Radicle binary"),
            "add",
            &rid,
            "--signer",
            &creator_nid,
            "--no-reconcile",
        ],
        &seed,
    );
    assert_eq!(added["ok"], true);
    let (_, rejected) = registry(
        [
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            seed.to_str().expect("UTF-8 seed"),
            "--rad",
            rad.to_str().expect("UTF-8 Radicle binary"),
            "reconcile",
            "--timeout",
            "60",
        ],
        &seed,
    );
    assert_eq!(rejected["outcomes"][0]["result"], "rejected", "{rejected}");
    assert!(
        !seed
            .join("storage")
            .join(rid.trim_start_matches("rad:"))
            .exists()
    );
    assert_eq!(ledger_rows(&ledger), (Vec::new(), Vec::new()));
    assert!(policies(&seed).is_empty());
    drop(seed_node);
    drop(creator_node);
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn work_verifies_adds_in_arrival_order() {
    let rad = rad();
    let root = TempDir::new();
    let seed = root.0.join("seed");
    let creator = root.0.join("creator");
    auth(&rad, &seed, "seed");
    auth(&rad, &creator, "creator");
    let mut rids = Vec::new();
    for name in ["work-first", "work-second"] {
        let parent = root.0.join(name);
        fs::create_dir(&parent).expect("create repository parent");
        let (rid, _) = named_repository(&rad, &parent, &creator, "public", name);
        run(
            &rad,
            ["seed", "--scope", "all", "--no-fetch", &rid],
            &creator,
            None,
            None,
            true,
        );
        rids.push(rid);
    }
    rids.sort();
    // Arrival order is the reverse of RID order, so only arrival order passes.
    let (arrives_first, arrives_second) = (rids[1].clone(), rids[0].clone());
    let creator_nid = nid(&rad, &creator);
    let ledger = root.0.join("ledger.sqlite3");
    let nodes = connect(&rad, &creator, &creator_nid, &seed);
    for rid in [&arrives_first, &arrives_second] {
        let (output, value) = registry_at(
            &rad,
            &ledger,
            &seed,
            &["add", rid, "--signer", &creator_nid, "--no-reconcile"],
        );
        assert!(output.status.success(), "{value}");
    }

    let mut worker = command(&PathBuf::from(env!("CARGO_BIN_EXE_registry")), &seed)
        .args([
            "--ledger",
            ledger.to_str().expect("UTF-8 ledger"),
            "--rad-home",
            seed.to_str().expect("UTF-8 seed"),
            "--rad",
            rad.to_str().expect("UTF-8 rad"),
            "work",
            "--timeout",
            "60",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start registry work");
    let stdout = worker.stdout.take().expect("piped stdout");
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut verified = Vec::new();
    for _ in 0..2 {
        let line = lines
            .recv_timeout(Duration::from_secs(180))
            .expect("worker outcome");
        let value: Value = serde_json::from_str(&line).expect("outcome JSON");
        assert_eq!(value["result"], "verified", "{value}");
        verified.push(value["rid"].as_str().expect("rid").to_owned());
    }
    let killed = Command::new("kill")
        .args(["-TERM", &worker.id().to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    let status = worker.wait().expect("wait for worker");

    assert_eq!(verified, [arrives_first, arrives_second]);
    assert!(status.success(), "{status}");
    assert_eq!(ledger_rows(&ledger), (rids, Vec::new()));
    drop(nodes);
}
