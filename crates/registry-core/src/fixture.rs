//! Crafted Radicle-shaped profiles for offline tests.
//!
//! A [`Graph`] is one profile whose storage holds a repository with the refs
//! status reads: a creator namespace with a branch and the canonical
//! `refs/rad/id`. The RID is the Git blob ID of the root identity document,
//! as Radicle derives it.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};

use seed_radicle::{Oid, Profile, Rid};

pub(crate) const CREATOR: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
pub(crate) const OTHER: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A fresh directory below the system temporary directory.
pub(crate) fn temp_dir(name: &str) -> PathBuf {
    let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("registry-{name}-{}-{serial}", std::process::id()));
    fs::create_dir(&path).expect("create test directory");
    path
}

/// A [`temp_dir`] that is removed on drop, even when the test panics.
pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        Self(temp_dir(name))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run Git without user or system configuration or automatic maintenance,
/// and return trimmed stdout.
///
/// A commit or push otherwise starts `git maintenance run --auto` in the
/// background. It estimates the loose objects from `objects/17/` alone, so
/// two fixture objects whose IDs happen to start with `17` make it repack
/// and prune the loose objects while a later step copies them with a local
/// clone or a test deletes one.
pub(crate) fn git(directory: &Path, arguments: &[&str]) -> String {
    git_input(directory, arguments, &[])
}

/// Push `refspec` from `work` into the repository at `destination`.
///
/// A local push clears `-c` settings for the receiving side, whose
/// receive-pack would start the same background maintenance, so it is
/// given its own.
pub(crate) fn push(work: &Path, destination: &Path, refspec: &str) {
    git(
        work,
        &[
            "push",
            "-q",
            "--receive-pack=git -c maintenance.auto=false receive-pack",
            destination.to_str().expect("UTF-8 destination"),
            refspec,
        ],
    );
}

/// Run Git with `input` on stdin; see [`git`].
pub(crate) fn git_input(directory: &Path, arguments: &[&str], input: &[u8]) -> String {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "maintenance.auto=false"])
        .args(arguments)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run git");
    child
        .stdin
        .take()
        .expect("git stdin")
        .write_all(input)
        .expect("write git input");
    let output = child.wait_with_output().expect("wait for git");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 git output")
        .trim()
        .to_owned()
}

pub(crate) type RepositoryRows = Vec<(String, String)>;
pub(crate) type PendingRows = Vec<(String, Option<String>, String)>;

/// Version 1 exactly as `Ledger::open` created it before version 2.
pub(crate) const VERSION1_SQL: &str = "CREATE TABLE repositories (rid TEXT PRIMARY KEY, added_at TEXT NOT NULL); \
     CREATE TABLE pending (rid TEXT PRIMARY KEY, requested_by TEXT, requested_at TEXT NOT NULL); \
     PRAGMA user_version = 1";

pub(crate) fn version1_ledger(ledger: &Path) {
    ledger_sql(ledger, VERSION1_SQL);
}

pub(crate) fn user_version(ledger: &Path) -> i64 {
    let connection = sqlite::open(ledger).expect("open ledger");
    let mut statement = connection.prepare("PRAGMA user_version").expect("version");
    assert_eq!(statement.next().expect("read version"), sqlite::State::Row);
    statement.read(0).expect("version")
}

pub(crate) fn table_names(ledger: &Path) -> Vec<String> {
    let connection = sqlite::open(ledger).expect("open ledger");
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_master \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("select tables");
    let mut names = Vec::new();
    while statement.next().expect("read table") == sqlite::State::Row {
        names.push(statement.read(0).expect("table name"));
    }
    names
}

/// Entitlements ordered by repository and service.
pub(crate) fn entitlement_rows(ledger: &Path) -> Vec<(String, String, String)> {
    let connection = sqlite::open(ledger).expect("open ledger");
    let mut statement = connection
        .prepare("SELECT rid, service, granted_at FROM entitlements ORDER BY rid, service")
        .expect("select entitlements");
    let mut rows = Vec::new();
    while statement.next().expect("read entitlement") == sqlite::State::Row {
        rows.push((
            statement.read(0).expect("entitlement RID"),
            statement.read(1).expect("entitlement service"),
            statement.read(2).expect("entitlement time"),
        ));
    }
    rows
}

/// Service nodes ordered by service.
pub(crate) fn service_rows(ledger: &Path) -> Vec<(String, String)> {
    let connection = sqlite::open(ledger).expect("open ledger");
    let mut statement = connection
        .prepare("SELECT service, node FROM services ORDER BY service")
        .expect("select services");
    let mut rows = Vec::new();
    while statement.next().expect("read service") == sqlite::State::Row {
        rows.push((
            statement.read(0).expect("service name"),
            statement.read(1).expect("service node"),
        ));
    }
    rows
}

/// Every ledger row, read directly from SQLite in RID order.
pub(crate) fn ledger_rows(ledger: &Path) -> (RepositoryRows, PendingRows) {
    let connection = sqlite::open(ledger).expect("open ledger");
    let mut repositories = Vec::new();
    let mut statement = connection
        .prepare("SELECT rid, added_at FROM repositories ORDER BY rid")
        .expect("select repositories");
    while statement.next().expect("read repository") == sqlite::State::Row {
        repositories.push((
            statement.read(0).expect("rid"),
            statement.read(1).expect("added_at"),
        ));
    }
    let mut pending = Vec::new();
    let mut statement = connection
        .prepare("SELECT rid, requested_by, requested_at FROM pending ORDER BY rid")
        .expect("select pending");
    while statement.next().expect("read pending") == sqlite::State::Row {
        pending.push((
            statement.read(0).expect("rid"),
            statement.read(1).expect("requested_by"),
            statement.read(2).expect("requested_at"),
        ));
    }
    (repositories, pending)
}

/// Run one SQL statement against the ledger outside the seed registry.
pub(crate) fn ledger_sql(ledger: &Path, sql: &str) {
    sqlite::open(ledger)
        .expect("open ledger")
        .execute(sql)
        .expect("execute ledger SQL");
}

/// `reference` inside the creator's namespace.
pub(crate) fn creator_ref(reference: &str) -> String {
    format!("refs/namespaces/{CREATOR}/{reference}")
}

/// A canonical-shaped identity document naming `CREATOR` as sole delegate.
pub(crate) fn document(visibility: &str) -> String {
    format!(
        "{{\"delegates\":[\"did:key:{CREATOR}\"],\"payload\":{{\"xyz.radicle.project\":{{\"defaultBranch\":\"main\",\"description\":\"\",\"name\":\"fixture\"}}}},\"threshold\":1,\"visibility\":{visibility}}}"
    )
}

pub(crate) struct Graph {
    pub(crate) root: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) storage: PathBuf,
    pub(crate) rid: Rid,
    pub(crate) identity: String,
    pub(crate) branch_tip: String,
}

impl Graph {
    /// A public repository whose creator branch is one commit past its identity.
    pub(crate) fn new(name: &str) -> Self {
        Self::with_document(name, &document("{\"type\":\"public\"}"))
    }

    pub(crate) fn with_document(name: &str, identity_document: &str) -> Self {
        let root = temp_dir(name);
        let home = root.join("profile");
        fs::create_dir_all(home.join("storage")).expect("create storage");
        fs::create_dir_all(home.join("node")).expect("create node directory");
        let work = root.join("work");
        git(&root, &["init", "-q", "-b", "main", "work"]);
        fs::create_dir(work.join("embeds")).expect("create embeds");
        fs::write(work.join("embeds/radicle.json"), identity_document).expect("write identity");
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "identity"]);
        let identity = git(&work, &["rev-parse", "HEAD"]);
        let root_blob = git(&work, &["rev-parse", "HEAD:embeds/radicle.json"]);
        let rid = Rid::from(Oid::from_str(&root_blob).expect("root blob OID"));
        let branch_tip = Self::commit_file(&work, "descendant");
        let storage = home.join("storage").join(rid.canonical());
        git(
            &root,
            &[
                "clone",
                "-q",
                "--bare",
                "work",
                storage.to_str().expect("UTF-8 storage"),
            ],
        );
        let graph = Self {
            root,
            home,
            storage,
            rid,
            identity,
            branch_tip,
        };
        graph.update_ref(&creator_ref("refs/heads/main"), &graph.branch_tip);
        graph.update_ref("refs/rad/id", &graph.identity);
        graph
    }

    fn commit_file(work: &Path, name: &str) -> String {
        fs::write(work.join(name), format!("{name}\n")).expect("write file");
        git(work, &["add", name]);
        git(work, &["commit", "-qm", name]);
        git(work, &["rev-parse", "HEAD"])
    }

    pub(crate) fn storage_git(&self, arguments: &[&str]) -> String {
        git(&self.storage, arguments)
    }

    pub(crate) fn update_ref(&self, reference: &str, oid: &str) {
        self.storage_git(&["update-ref", reference, oid]);
    }

    pub(crate) fn profile(&self) -> Profile {
        Profile::open(&self.home, "rad").expect("open crafted profile")
    }

    /// Create the node's policy database with one allow/all row for this RID.
    pub(crate) fn seed_policy(&self) {
        let mut policies =
            radicle::node::policy::store::Store::open(self.home.join("node/policies.db"))
                .expect("open policy database");
        policies
            .seed(&self.rid, radicle::node::policy::Scope::All)
            .expect("write seed policy");
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use super::{TempDir, git, push};

    /// Two loose objects under `objects/17/` are enough for automatic
    /// maintenance to repack after a commit or a received push; the
    /// fixture's Git must leave them loose on both sides.
    #[test]
    fn fixture_commits_and_pushes_start_no_background_repack() {
        let root = TempDir::new("no-maintenance");
        git(&root.0, &["init", "-q", "-b", "main", "work"]);
        git(&root.0, &["init", "-q", "--bare", "storage"]);
        let (work, storage) = (root.0.join("work"), root.0.join("storage"));
        let mut blobs = Vec::new();
        for (name, contents) in [("a", "seventeen 226\n"), ("b", "seventeen 264\n")] {
            fs::write(work.join(name), contents).expect("write file");
            let blob = git(&work, &["hash-object", name]);
            assert!(blob.starts_with("17"), "{blob}");
            blobs.push(blob);
        }
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "two objects under 17/"]);
        push(&work, &storage, "main:refs/heads/main");

        let objects = [work.join(".git/objects"), storage.join("objects")];
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            for objects in &objects {
                let packs = fs::read_dir(objects.join("pack"))
                    .expect("read pack directory")
                    .count();
                assert_eq!(packs, 0, "background repack in {}", objects.display());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        for objects in &objects {
            for blob in &blobs {
                assert!(objects.join(&blob[..2]).join(&blob[2..]).is_file());
            }
        }
    }
}
