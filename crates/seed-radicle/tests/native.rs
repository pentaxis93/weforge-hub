use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use seed_radicle::{CancellationToken, Nid, Profile, Rid, Scope, SeedingPolicy, Visibility};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!("/tmp/wfr-native-{}-{serial}", std::process::id()));
        fs::create_dir(&path).expect("create short native-test directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run<I, S>(
    program: &Path,
    arguments: I,
    home: &Path,
    cwd: Option<&Path>,
    input: Option<&[u8]>,
) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env("RAD_HOME", home)
        .env("RAD_PASSPHRASE", "")
        .env_remove("RAD_SOCKET")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().expect("spawn native test command");
    if let Some(input) = input {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(input)
            .expect("write command input");
    }
    let output = child
        .wait_with_output()
        .expect("wait for native test command");
    assert!(
        output.status.success(),
        "{} failed: {}",
        program.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    rid: Rid,
    nid: Nid,
    expected_tip: String,
}

fn create_fixture(rad: &Path) -> Fixture {
    let root = TempDir::new();
    let home = root.0.join("profile");
    run(
        rad,
        ["auth", "--alias", "native-reader", "--stdin"],
        &home,
        None,
        Some(b"\n"),
    );
    let work = root.0.join("work");
    fs::create_dir(&work).expect("create work repository");
    run(
        Path::new("git"),
        ["init", "-q", "-b", "master"],
        &home,
        Some(&work),
        None,
    );
    for arguments in [
        ["config", "user.name", "Native Test"],
        ["config", "user.email", "native@example.com"],
    ] {
        run(Path::new("git"), arguments, &home, Some(&work), None);
    }
    fs::write(work.join("README"), b"native\n").expect("write repository content");
    run(
        Path::new("git"),
        ["add", "README"],
        &home,
        Some(&work),
        None,
    );
    run(
        Path::new("git"),
        ["commit", "-qm", "Initial"],
        &home,
        Some(&work),
        None,
    );
    let expected_tip = run(
        Path::new("git"),
        ["rev-parse", "HEAD"],
        &home,
        Some(&work),
        None,
    );
    let expected_tip = String::from_utf8(expected_tip.stdout)
        .expect("ASCII object ID")
        .trim()
        .to_owned();
    run(
        rad,
        [
            "init",
            "--private",
            "--name",
            "native-reader",
            "--no-confirm",
            "--no-seed",
        ],
        &home,
        Some(&work),
        None,
    );
    let rid = run(rad, ["inspect", "--rid"], &home, Some(&work), None);
    let rid = Rid::from_str(String::from_utf8(rid.stdout).expect("UTF-8 RID").trim())
        .expect("canonical RID");
    let nid = run(rad, ["self", "--nid"], &home, None, None);
    let nid = Nid::from_str(String::from_utf8(nid.stdout).expect("UTF-8 NID").trim())
        .expect("canonical NID");

    Fixture {
        _root: root,
        home,
        rid,
        nid,
        expected_tip,
    }
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn reads_real_radicle_1_10_3_profile_through_public_api() {
    let rad = std::env::var_os("WEFORGE_RAD_BIN")
        .map(PathBuf::from)
        .expect("WEFORGE_RAD_BIN must select the pinned Radicle 1.10.3 binary");
    assert!(
        rad.is_file(),
        "Radicle binary does not exist: {}",
        rad.display()
    );
    let node = rad.with_file_name("radicle-node");
    assert!(
        node.is_file(),
        "pinned sibling is missing: {}",
        node.display()
    );
    let version = run(&rad, ["--version"], Path::new("/tmp"), None, None);
    assert!(
        String::from_utf8_lossy(&version.stdout).starts_with("rad 1.10.3 "),
        "unexpected Radicle version: {}",
        String::from_utf8_lossy(&version.stdout).trim()
    );

    let fixture = create_fixture(&rad);
    let Fixture {
        home,
        rid,
        nid,
        expected_tip,
        ..
    } = &fixture;

    let profile = Profile::open(home, &rad).expect("open Radicle profile");
    let identity = profile.identity(rid).expect("read canonical identity");
    assert_eq!(identity.delegates, vec![*nid]);
    assert!(matches!(identity.visibility, Visibility::Private { .. }));
    assert!(profile.policy(rid).expect("read absent policy").is_none());

    let branches = profile
        .delegate_branches(rid, nid)
        .expect("read delegate branches");
    assert_eq!(
        branches
            .iter()
            .find(|(name, _)| name.as_str() == "refs/heads/master")
            .map(|(_, oid)| oid.to_string()),
        Some(expected_tip.clone())
    );

    let repository = profile.repository(rid).expect("open checked repository");
    let recorded = repository
        .commit("refs/rad/id")
        .expect("canonical identity commit");
    let root = repository
        .commit(&format!("refs/namespaces/{nid}/refs/rad/root"))
        .expect("identity root commit");
    assert_eq!(
        repository
            .identity_blob(root)
            .expect("root identity document"),
        **rid
    );
    assert!(
        repository
            .contains(recorded, root)
            .expect("identity ancestry")
    );
    assert_eq!(
        repository
            .identity(recorded)
            .expect("identity at its commit"),
        identity
    );
    let tip = repository
        .commit(&format!("refs/namespaces/{nid}/refs/heads/master"))
        .expect("delegate branch tip");
    assert_eq!(tip.to_string(), *expected_tip);
    assert!(repository.has_commit(tip));
    assert!(!repository.contains(root, tip).expect("unrelated history"));

    profile
        .seed(
            rid,
            Instant::now() + Duration::from_secs(10),
            &CancellationToken::new(),
        )
        .expect("seed repository");
    assert!(matches!(
        profile
            .policy(rid)
            .expect("read policy")
            .expect("explicit policy")
            .policy,
        SeedingPolicy::Allow { scope: Scope::All }
    ));
    let allowed = profile.allowed_policies().expect("read allowed policies");
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0].rid, *rid);
}
