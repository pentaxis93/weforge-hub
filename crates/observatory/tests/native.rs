//! `observatory stats` against real Radicle 1.10.3 nodes, with the seed profile and the
//! ledger directory mounted read-only as in the deployed sandbox.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::{Value, json};
use weforge_registry::{Registry, ResultKind, parse_nid, parse_rid};
use weforge_seed_radicle::{CancellationToken, Profile};
use weforge_test_fixture::{
    Node, TempDir, auth, command, connect, named_repository, nid, rad, run,
};

/// Bind-mount the seed profile (`$1`) and the ledger directory (`$2`)
/// read-only in a private mount namespace, then run `observatory stats`.
const READ_ONLY: &str = "mount --bind \"$1\" \"$1\" && mount -o remount,bind,ro \"$1\" && \
mount --bind \"$2\" \"$2\" && mount -o remount,bind,ro \"$2\" && \
exec \"$3\" stats --ledger \"$2/ledger.sqlite3\" --rad-home \"$1\" --output \"$4\"";

fn stats_read_only(seed: &Path, ledger_directory: &Path, output: &Path) -> Output {
    Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--",
            "sh",
            "-c",
            READ_ONLY,
            "sh",
        ])
        .arg(seed)
        .arg(ledger_directory)
        .arg(env!("CARGO_BIN_EXE_observatory"))
        .arg(output)
        .output()
        .expect("util-linux unshare with user namespaces is required")
}

/// Run Git in `work` as the profile at `home`, with the pinned
/// `git-remote-rad` first on `PATH`.
fn rad_git(rad: &Path, home: &Path, work: &Path, arguments: &[&str]) {
    let bin = rad.parent().expect("Radicle bin directory");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = command(Path::new("git"), home)
        .current_dir(work)
        .env("PATH", path)
        .args(arguments)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A public repository by `home` in `root/<name>`, with `issues` issues and,
/// when `patch` is set, a second commit on `master` and one patch. Returns
/// its RID and work directory.
fn repository(
    rad: &Path,
    root: &Path,
    home: &Path,
    name: &str,
    issues: usize,
    patch: bool,
) -> (String, PathBuf) {
    let parent = root.join(name);
    fs::create_dir(&parent).expect("create repository parent");
    let (rid, _) = named_repository(rad, &parent, home, "public", name);
    let work = parent.join("public-repository");
    if patch {
        rad_git(
            rad,
            home,
            &work,
            &["commit", "-q", "--allow-empty", "-m", "second"],
        );
        rad_git(rad, home, &work, &["push", "-q", "rad", "master"]);
        rad_git(rad, home, &work, &["checkout", "-q", "-b", "feature"]);
        rad_git(
            rad,
            home,
            &work,
            &["commit", "-q", "--allow-empty", "-m", "feature"],
        );
        rad_git(
            rad,
            home,
            &work,
            &["push", "-q", "rad", "HEAD:refs/patches"],
        );
    }
    for number in 0..issues {
        run(
            rad,
            [
                "issue",
                "open",
                "--title",
                &format!("Issue {number}"),
                "--description",
                "Counted.",
                "--no-announce",
                "--quiet",
            ],
            home,
            Some(&work),
            None,
            true,
        );
    }
    run(
        rad,
        ["seed", "--scope", "all", "--no-fetch", &rid],
        home,
        None,
        None,
        true,
    );
    (rid, work)
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn stats_counts_what_a_read_only_seed_holds() {
    let rad = rad();
    let root = TempDir::new();
    let seed = root.0.join("seed");
    let alice = root.0.join("alice");
    let bob = root.0.join("bob");
    for (home, alias) in [(&seed, "seed"), (&alice, "alice"), (&bob, "bob")] {
        auth(&rad, home, alias);
    }
    let alice_nid = nid(&rad, &alice);
    let bob_nid = nid(&rad, &bob);

    // Pushes and issues happen before any repository is seeded, so
    // `git-remote-rad` skips syncing and no node is needed yet.
    let (alpha, _) = repository(&rad, &root.0, &alice, "stats-alpha", 2, true);
    let (beta, _) = repository(&rad, &root.0, &bob, "stats-beta", 1, false);
    let (pending, _) = repository(&rad, &root.0, &alice, "stats-pending", 1, false);

    let nodes = connect(&rad, &alice, &alice_nid, &seed);
    let (bob_node, bob_port) = Node::start(&rad, &bob, &[]);
    run(
        &rad,
        [
            "node",
            "connect",
            "--timeout",
            "10s",
            &format!("{bob_nid}@127.0.0.1:{bob_port}"),
        ],
        &seed,
        None,
        None,
        true,
    );

    let ledger_directory = root.0.join("ledger");
    fs::create_dir(&ledger_directory).expect("create ledger directory");
    let ledger = ledger_directory.join("ledger.sqlite3");
    let cancel = CancellationToken::new();
    let registry = Registry::open(&ledger).expect("create ledger");
    for (rid, signer) in [(&alpha, &alice_nid), (&beta, &bob_nid)] {
        registry
            .add(
                &parse_rid(rid).expect("rid"),
                &parse_nid(signer).expect("nid"),
                &cancel,
            )
            .expect("add");
    }
    let report = Registry::open_for_reconcile(&ledger)
        .expect("open ledger")
        .expect("no other reconciler holds the lock")
        .reconcile(
            &Profile::open(&seed, &rad).expect("seed profile"),
            Duration::from_secs(120),
            &cancel,
        )
        .expect("reconcile");
    assert!(
        report
            .outcomes
            .iter()
            .all(|outcome| outcome.result == ResultKind::Verified),
        "{report:?}"
    );
    // Added after reconciliation, so its add stays unverified and the seed
    // never fetches it: reading it would fail the run.
    registry
        .add(
            &parse_rid(&pending).expect("rid"),
            &parse_nid(&alice_nid).expect("nid"),
            &cancel,
        )
        .expect("add pending");

    let published = root.0.join("published");
    fs::create_dir(&published).expect("create output directory");
    let output = published.join("stats.json");
    let result = stats_read_only(&seed, &ledger_directory, &output);
    drop(bob_node);
    drop(nodes);

    assert!(result.status.success(), "{result:?}");
    let file: Value =
        serde_json::from_slice(&fs::read(&output).expect("read output")).expect("output JSON");
    assert_eq!(
        file["stats"],
        json!({
            "identities": 2,
            "repositories": 2,
            "issues": 3,
            "commits": 3,
            "patches": 1,
            "releases": 0
        })
    );
    assert_eq!(fs::read_dir(&published).expect("list output").count(), 1);
}
