#![allow(clippy::unwrap_used)]

mod support;
use std::{fs, os::unix::fs::PermissionsExt};
use tempfile::TempDir;
use weforge::radicle::{self, ProfileState, SignerState};

const ARTIFACT_SOURCE: &str = "/tmp/weforge-radicle-artifact-0.20.0-verify";

/// The verified 0.20.0 Linux `x86_64` pair as `rad-artifact` and
/// `rad-artifact-node`, checked against the manifest's pins.
fn artifact_bin() -> TempDir {
    let manifest = weforge::tools::manifest().unwrap();
    let target = manifest
        .artifact_tools
        .targets
        .iter()
        .find(|target| target.target == "x86_64-unknown-linux-musl")
        .unwrap();
    let bin = TempDir::new().unwrap();
    for binary in &target.binaries {
        let file = std::path::Path::new(ARTIFACT_SOURCE)
            .join(format!("{}_0.20.0_x86_64-unknown-linux-musl", binary.name));
        assert!(
            file.is_file(),
            "provision the verified artifact tools first"
        );
        weforge::tools::verify_sha256(&file, &binary.sha256).unwrap();
        let destination = bin.path().join(&binary.name);
        fs::copy(&file, &destination).unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// Stops a profile's artifact daemon when a native case ends.
struct ArtifactDaemon {
    rad_artifact: std::path::PathBuf,
    home: std::path::PathBuf,
    profile: std::path::PathBuf,
}
impl Drop for ArtifactDaemon {
    fn drop(&mut self) {
        let _ = std::process::Command::new(&self.rad_artifact)
            .args(["node", "stop"])
            .env_clear()
            .env("HOME", &self.home)
            .env("RAD_HOME", &self.profile)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Keeps native artifact daemons off the public relays.
fn offline_iroh(env: &mut weforge::setup::Environment) {
    env.processes
        .variables
        .insert("IROH_RELAYS".into(), "127.0.0.1:9".into());
    env.processes
        .variables
        .insert("IROH_PKARR_URLS".into(), "https://127.0.0.1:9/pkarr".into());
}

fn authenticate(
    bundle: &TempDir,
    profile: &std::path::Path,
    alias: &str,
    passphrase: Option<&str>,
) -> radicle::ProfileInfo {
    fs::create_dir_all(profile.parent().unwrap()).unwrap();
    let rad = find(bundle, "rad");
    let processes = weforge::process::Processes::new(profile.parent().unwrap());
    let info = radicle::authenticate_new(&processes, &rad, profile, alias, passphrase).unwrap();
    // All native nodes in this suite are local-only, without seeds or discovery.
    let config_path = profile.join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["preferredSeeds"] = serde_json::json!([]);
    config["node"]["peers"] = serde_json::json!({"type": "static"});
    config["node"]["connect"] = serde_json::json!([]);
    config["node"]["listen"] = serde_json::json!([]);
    fs::write(config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    info
}

fn verified_bundle() -> TempDir {
    let archive = std::path::Path::new(
        "/tmp/weforge-radicle-1.10.3-verify/radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz",
    );
    assert!(
        archive.is_file(),
        "run the isolated bundle verification first"
    );
    tempdir_from_archive(archive)
}

#[test]
#[ignore = "uses a disposable native Radicle profile"]
fn fresh_unprotected_identity_is_reusable_and_can_sign() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home/.radicle");
    let bundle = verified_bundle();
    assert_eq!(
        radicle::inspect_profile(&home, None).unwrap(),
        ProfileState::Absent
    );
    let created = authenticate(&bundle, &home, "alice", None);
    assert_eq!(created.alias, "alice");
    assert!(created.did.starts_with("did:key:z6Mk"));
    assert!(!created.encrypted);
    assert_eq!(created.signer, SignerState::Active);
    let secret = fs::read(home.join("keys/radicle")).unwrap();
    let reused = radicle::inspect_profile(&home, None).unwrap();
    assert_eq!(reused, ProfileState::Ready(created));
    assert_eq!(fs::read(home.join("keys/radicle")).unwrap(), secret);
}

#[test]
#[ignore = "uses a disposable native Radicle profile"]
fn protected_identity_reports_locked_wrong_and_active_credentials() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home/.radicle");
    let bundle = verified_bundle();
    let created = authenticate(&bundle, &home, "alice", Some("swordfish"));
    assert!(created.encrypted);
    assert_eq!(
        radicle::inspect_profile(&home, None)
            .unwrap()
            .ready()
            .unwrap()
            .signer,
        SignerState::Locked
    );
    let error = radicle::inspect_profile(&home, Some("wrong")).unwrap_err();
    assert_eq!(error.code, "credential_required");
    assert_eq!(
        radicle::inspect_profile(&home, Some("swordfish"))
            .unwrap()
            .ready()
            .unwrap()
            .signer,
        SignerState::Active
    );
}

#[test]
#[ignore = "uses a disposable native Radicle profile"]
fn partial_keystore_is_preserved_and_never_treated_as_absent() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home/.radicle");
    let bundle = verified_bundle();
    fs::create_dir_all(home.join("keys")).unwrap();
    fs::write(home.join("keys/radicle"), b"precious partial key").unwrap();
    let error = radicle::inspect_profile(&home, None).unwrap_err();
    assert_eq!(error.code, "profile_partial");
    let rad = find(&bundle, "rad");
    let processes = weforge::process::Processes::new(home.parent().unwrap());
    let create = radicle::authenticate_new(&processes, &rad, &home, "alice", None).unwrap_err();
    assert_eq!(create.code, "profile_partial");
    assert_eq!(
        fs::read(home.join("keys/radicle")).unwrap(),
        b"precious partial key"
    );
}

#[test]
#[ignore = "uses the verified isolated Radicle bundle"]
fn verified_bundle_contains_all_native_commands() {
    let root = std::path::Path::new("/tmp/weforge-radicle-1.10.3-verify");
    let archive = root.join("radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz");
    assert!(
        archive.is_file(),
        "run the isolated bundle verification first"
    );
    let extract = tempdir_from_archive(&archive);
    for binary in ["rad", "radicle-node", "git-remote-rad"] {
        let path = find(&extract, binary);
        let output = std::process::Command::new(path)
            .arg("--version")
            .env_clear()
            .env("HOME", extract.path().join("home"))
            .env("RAD_HOME", extract.path().join("home/.radicle"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{binary}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1.10.3"));
    }
}

#[test]
#[ignore = "uses the verified isolated Radicle bundle"]
fn verified_bundle_installs_with_release_prefix_and_reuses() {
    let archive = std::path::Path::new(
        "/tmp/weforge-radicle-1.10.3-verify/radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz",
    );
    let temp = TempDir::new().unwrap();
    let target = temp.path().join("managed");
    assert_eq!(
        weforge::tools::install_archive(archive, &target).unwrap(),
        weforge::tools::InstallOutcome::Installed
    );
    assert!(target.join("bin/radicle-node").is_file());
    assert_eq!(
        weforge::tools::install_archive(archive, &target).unwrap(),
        weforge::tools::InstallOutcome::Reused
    );
}

#[test]
#[ignore = "uses the verified isolated Radicle bundle cache"]
fn managed_install_verifies_cached_bundle_and_exposes_commands() {
    let source = std::path::Path::new("/tmp/weforge-radicle-1.10.3-verify");
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let cache = home.join(".cache/weforge/downloads/radicle/1.10.3");
    fs::create_dir_all(&cache).unwrap();
    let name = "radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz";
    fs::copy(source.join(name), cache.join(name)).unwrap();
    fs::copy(
        source.join(format!("{name}.sig")),
        cache.join(format!("{name}.sig")),
    )
    .unwrap();
    let verifier = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join("ssh-keygen"))
        .find(|candidate| candidate.is_file())
        .and_then(|candidate| fs::canonicalize(candidate).ok())
        .unwrap();
    let processes = weforge::process::Processes::new(&home);
    let (tools, _) = weforge::tools::install_managed_with(
        &home,
        "x86_64-unknown-linux-musl",
        &verifier,
        &processes,
    )
    .unwrap();
    assert_eq!(tools.version, "1.10.3");
    assert_eq!(tools.paths.len(), 3);
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        assert_eq!(
            fs::canonicalize(home.join(".local/bin").join(name)).unwrap(),
            tools.paths[name]
        );
    }
}

#[test]
#[ignore = "starts a native node only in a disposable profile"]
fn disposable_native_node_starts_reports_identity_and_stops() {
    use std::time::{Duration, Instant};
    let archive = std::path::Path::new(
        "/tmp/weforge-radicle-1.10.3-verify/radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz",
    );
    let bundle = tempdir_from_archive(archive);
    let bin = find(&bundle, "radicle-node")
        .parent()
        .unwrap()
        .to_path_buf();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let profile = home.join(".radicle");
    let identity = authenticate(&bundle, &profile, "native-node", None);
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut child = std::process::Command::new(bin.join("radicle-node"))
        .env_clear()
        .env("HOME", &home)
        .env("RAD_HOME", &profile)
        .env("PATH", &path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !profile.join("node/control.sock").exists() && Instant::now() < deadline {
        assert!(
            child.try_wait().unwrap().is_none(),
            "native node exited during startup"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(profile.join("node/control.sock").exists());
    let status = std::process::Command::new(bin.join("rad"))
        .args(["node", "status", "--only", "nid"])
        .env_clear()
        .env("HOME", &home)
        .env("RAD_HOME", &profile)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    assert!(
        identity
            .did
            .contains(String::from_utf8_lossy(&status.stdout).trim())
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let stopped = std::process::Command::new(bin.join("rad"))
        .args(["node", "status", "--only", "nid"])
        .env_clear()
        .env("HOME", &home)
        .env("RAD_HOME", &profile)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(!stopped.status.success());
}

fn tempdir_from_archive(archive: &std::path::Path) -> TempDir {
    let temp = TempDir::new().unwrap();
    let manifest = weforge::tools::manifest().unwrap();
    let version2 = archive
        .file_name()
        .unwrap()
        .to_string_lossy()
        .contains("1.10.2");
    let checksum = if version2 {
        "2fc377a1d1864d1c003274a991359e5bf41e9a50f07feee4aeda48d0c763e401"
    } else {
        &manifest
            .artifacts
            .iter()
            .find(|a| a.target == "x86_64-unknown-linux-musl")
            .unwrap()
            .sha256
    };
    weforge::tools::verify_sha256(archive, checksum).unwrap();
    let keys = manifest
        .signers
        .iter()
        .map(|s| s.key.clone())
        .collect::<Vec<_>>();
    let processes = weforge::process::Processes::new(temp.path());
    weforge::tools::verify_signature_with(
        archive,
        &archive.with_extension("xz.sig"),
        &keys,
        std::path::Path::new("/usr/bin/ssh-keygen"),
        &processes,
    )
    .unwrap();
    let file = fs::File::open(archive).unwrap();
    let decoder = xz2::read::XzDecoder::new(file);
    tar::Archive::new(decoder).unpack(temp.path()).unwrap();
    temp
}

fn find(root: &TempDir, binary: &str) -> std::path::PathBuf {
    let matches: Vec<_> = walkdir(root.path())
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == binary))
        .collect();
    assert_eq!(matches.len(), 1, "missing or duplicate {binary}");
    matches[0].clone()
}

fn walkdir(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn private_end_to_end_1_10_3() {
    private_end_to_end("1.10.3");
}

#[test]
#[ignore = "uses verified 1.10.2 bundle and disposable offline native node"]
fn private_end_to_end_1_10_2() {
    private_end_to_end("1.10.2");
}

struct NativeNode(std::process::Child);
impl Drop for NativeNode {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn native_git(env: &weforge::setup::Environment, path: &std::path::Path, args: &[&str]) -> String {
    let output = env.processes.git(path, args).unwrap();
    assert!(output.status.success(), "git {args:?}: {}", output.stdout);
    output.stdout.trim_end().to_owned()
}

fn native_local_config(
    env: &weforge::setup::Environment,
    path: &std::path::Path,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let output = env
        .processes
        .git(path, &["config", "--local", "--null", "--list"])
        .unwrap();
    assert!(output.status.success(), "{}", output.stdout);
    let mut config = std::collections::BTreeMap::<String, Vec<String>>::new();
    for entry in output.stdout.split('\0').filter(|entry| !entry.is_empty()) {
        let (key, value) = entry
            .split_once('\n')
            .expect("config entry has a key and value");
        config
            .entry(key.to_owned())
            .or_default()
            .push(value.to_owned());
    }
    config
}

fn assert_adopted_config_only_adds_owned_remote(
    before: &std::collections::BTreeMap<String, Vec<String>>,
    after: &std::collections::BTreeMap<String, Vec<String>>,
    journal: &std::path::Path,
    rid: &str,
    did: &str,
) {
    let mut after = after.clone();
    let rid = rid.strip_prefix("rad:").unwrap();
    let nid = did.strip_prefix("did:key:").unwrap();
    assert_eq!(
        after.remove("remote.rad.url"),
        Some(vec![format!("rad://{rid}")])
    );
    assert_eq!(
        after.remove("remote.rad.pushurl"),
        Some(vec![format!("rad://{rid}/{nid}")])
    );
    assert_eq!(
        after.remove("remote.rad.fetch"),
        Some(vec![
            "+refs/heads/*:refs/remotes/rad/*".into(),
            "+refs/tags/*:refs/remotes/rad/tags/*".into(),
        ])
    );
    assert_eq!(
        after.remove("weforge.operation"),
        Some(vec![journal.to_string_lossy().into_owned()])
    );
    assert_eq!(&after, before);
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn adopt_existing_private_end_to_end_1_10_3() {
    use std::time::{Duration, Instant};
    use weforge::{
        cli::SetupRequest,
        setup::{Environment, run},
    };

    let bundle = verified_bundle();
    let bin = find(&bundle, "rad").parent().unwrap().to_path_buf();
    let artifacts = artifact_bin();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let profile = home.join(".radicle");
    let creator = authenticate(&bundle, &profile, "native-adoption", None);
    let mut env = Environment::new(work.clone(), home.clone());
    let path = std::env::join_paths(
        [bin.clone(), artifacts.path().to_path_buf()]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    env.processes.variables.insert("PATH".into(), path);
    let version = env
        .processes
        .execute(
            &work,
            bin.join("rad").to_str().unwrap(),
            &["--version"],
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(version.status.success());
    assert!(version.stdout.contains("1.10.3"));

    let child = std::process::Command::new(bin.join("radicle-node"))
        .env_clear()
        .envs(&env.processes.variables)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut node = NativeNode(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while weforge::node::probe(&env.processes, &bin.join("rad"), &profile, &creator.did).unwrap()
        != weforge::node::NodeState::Healthy
    {
        if let Some(status) = node.0.try_wait().unwrap() {
            use std::io::Read;
            let mut diagnostic = String::new();
            node.0
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut diagnostic)
                .unwrap();
            panic!("offline node exited during startup ({status}): {diagnostic}");
        }
        assert!(
            Instant::now() < deadline,
            "offline node did not become healthy"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let project = work.join("my-project");
    fs::create_dir(&project).unwrap();
    native_git(
        &env,
        &project,
        &["init", "--template=", "--initial-branch=topic"],
    );
    for (key, value) in [
        ("user.name", "Project Owner"),
        ("user.email", "owner@example.test"),
        ("maintenance.auto", "false"),
        ("remote.origin.url", "https://example.test/project.git"),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("remote.origin.pushurl", "ssh://example.test/project.git"),
        ("branch.topic.remote", "origin"),
        ("branch.topic.merge", "refs/heads/topic"),
        ("push.default", "current"),
        ("branch.topic.pushRemote", "origin"),
        ("remote.pushDefault", "origin"),
    ] {
        native_git(&env, &project, &["config", key, value]);
    }
    fs::write(project.join("README.md"), "existing readme\n").unwrap();
    fs::write(project.join("AGENTS.md"), "existing instructions\n").unwrap();
    fs::write(project.join("CONTRIBUTING.md"), "existing guide\n").unwrap();
    fs::write(project.join("app.txt"), "base\n").unwrap();
    native_git(&env, &project, &["add", "."]);
    native_git(&env, &project, &["commit", "-m", "Existing history"]);
    let original_head = native_git(&env, &project, &["rev-parse", "HEAD"]);
    fs::write(project.join("README.md"), "unstaged readme\n").unwrap();
    fs::write(project.join("app.txt"), "staged application\n").unwrap();
    native_git(&env, &project, &["add", "app.txt"]);
    fs::write(project.join("app.txt"), "unstaged application\n").unwrap();
    native_git(&env, &project, &["rm", "CONTRIBUTING.md"]);
    fs::write(project.join("untracked.txt"), "untracked\n").unwrap();
    fs::create_dir(project.join("sub")).unwrap();
    let staged = native_git(&env, &project, &["diff", "--cached", "--binary"]);
    let unstaged = native_git(&env, &project, &["diff", "--binary"]);
    let config_before = native_local_config(&env, &project);

    env.cwd = project.clone();
    let request = SetupRequest {
        private: Some(true),
        no_update_existing: Some(true),
        no_install: Some(true),
        external_node: Some(true),
        json: true,
        ..Default::default()
    };
    let ready = run(request.clone(), &mut env).unwrap();
    let setup_commit = native_git(&env, &project, &["rev-parse", "HEAD"]);
    assert_eq!(ready.initial_commit.as_deref(), Some(setup_commit.as_str()));
    assert_eq!(
        native_git(&env, &project, &["rev-parse", "HEAD^"]),
        original_head
    );
    assert_eq!(
        native_git(
            &env,
            &project,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
        ),
        ".agents/skills/weforge-radicle/SKILL.md\n.claude/skills/weforge-radicle\nCLAUDE.md"
    );
    assert_eq!(
        native_git(&env, &project, &["diff", "--cached", "--binary"]),
        staged
    );
    assert_eq!(native_git(&env, &project, &["diff", "--binary"]), unstaged);
    assert_eq!(
        fs::read_to_string(project.join("README.md")).unwrap(),
        "unstaged readme\n"
    );
    assert_eq!(
        fs::read_to_string(project.join("app.txt")).unwrap(),
        "unstaged application\n"
    );
    assert!(!project.join("CONTRIBUTING.md").exists());
    assert_eq!(
        fs::read_to_string(project.join("untracked.txt")).unwrap(),
        "untracked\n"
    );
    let journal = weforge::state::journal_path(&home, &project);
    assert_adopted_config_only_adds_owned_remote(
        &config_before,
        &native_local_config(&env, &project),
        &journal,
        ready.rid.as_deref().unwrap(),
        &creator.did,
    );

    let inspect = env
        .processes
        .execute(
            &project,
            bin.join("rad").to_str().unwrap(),
            &["inspect", "--identity"],
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(inspect.status.success(), "{}", inspect.stdout);
    let document: serde_json::Value = serde_json::from_str(&inspect.stdout).unwrap();
    assert_eq!(document["visibility"]["type"], "private");
    assert_eq!(document["delegates"], serde_json::json!([creator.did]));
    assert_eq!(document["threshold"], 1);
    assert!(document["visibility"]["allow"].is_null());
    let rid = ready.rid.as_deref().unwrap();
    let stored = profile
        .join("storage")
        .join(rid.strip_prefix("rad:").unwrap());
    let native_ref = format!(
        "refs/namespaces/{}/refs/heads/topic",
        creator.did.strip_prefix("did:key:").unwrap()
    );
    assert_eq!(
        native_git(&env, &stored, &["rev-parse", &native_ref]),
        setup_commit
    );

    let completed_config = native_local_config(&env, &project);
    env.cwd = project.join("sub");
    let rerun = run(SetupRequest::default(), &mut env).unwrap();
    assert_eq!(rerun.rid, ready.rid);
    assert_eq!(rerun.initial_commit, ready.initial_commit);
    assert_eq!(
        native_git(&env, &project, &["rev-parse", "HEAD"]),
        setup_commit
    );
    assert_eq!(native_local_config(&env, &project), completed_config);

    let manual = work.join("manual");
    fs::create_dir(&manual).unwrap();
    native_git(
        &env,
        &manual,
        &["init", "--template=", "--initial-branch=topic"],
    );
    for (key, value) in [
        ("user.name", "Project Owner"),
        ("user.email", "owner@example.test"),
        ("maintenance.auto", "false"),
        ("push.default", "nothing"),
        ("remote.pushDefault", "origin"),
    ] {
        native_git(&env, &manual, &["config", key, value]);
    }
    fs::write(manual.join("owned.txt"), "existing\n").unwrap();
    native_git(&env, &manual, &["add", "owned.txt"]);
    native_git(&env, &manual, &["commit", "-m", "Manual history"]);
    let manual_head = native_git(&env, &manual, &["rev-parse", "HEAD"]);
    let manual_index = fs::read(manual.join(".git/index")).unwrap();
    let manual_config_before = native_local_config(&env, &manual);
    env.cwd = manual.clone();
    let manual_ready = run(
        SetupRequest {
            no_commit: Some(true),
            ..request
        },
        &mut env,
    )
    .unwrap();
    assert_eq!(
        manual_ready.initial_commit.as_deref(),
        Some(manual_head.as_str())
    );
    assert_eq!(
        native_git(&env, &manual, &["rev-parse", "HEAD"]),
        manual_head
    );
    assert_eq!(fs::read(manual.join(".git/index")).unwrap(), manual_index);
    let manual_journal = weforge::state::journal_path(&home, &manual);
    assert_adopted_config_only_adds_owned_remote(
        &manual_config_before,
        &native_local_config(&env, &manual),
        &manual_journal,
        manual_ready.rid.as_deref().unwrap(),
        &creator.did,
    );
    let manual_stored = profile.join("storage").join(
        manual_ready
            .rid
            .as_deref()
            .unwrap()
            .strip_prefix("rad:")
            .unwrap(),
    );
    assert_eq!(
        native_git(&env, &manual_stored, &["rev-parse", &native_ref]),
        manual_head
    );

    eprintln!(
        "native adoption evidence: version={} rid={} setup_commit={} manual_rid={} manual_commit={}",
        version.stdout.trim(),
        rid,
        setup_commit,
        manual_ready.rid.as_deref().unwrap(),
        manual_head
    );
    let stop = env
        .processes
        .execute(
            &work,
            bin.join("rad").to_str().unwrap(),
            &["node", "stop"],
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(stop.status.success(), "{}", stop.stdout);
    node.0.wait().unwrap();
    assert_eq!(
        weforge::node::probe(&env.processes, &bin.join("rad"), &profile, &creator.did).unwrap(),
        weforge::node::NodeState::Stopped
    );
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn append_existing_private_end_to_end_1_10_3() {
    use std::time::{Duration, Instant};
    use weforge::{
        cli::SetupRequest,
        setup::{Environment, run},
    };

    let bundle = verified_bundle();
    let bin = find(&bundle, "rad").parent().unwrap().to_path_buf();
    let artifacts = artifact_bin();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let profile = home.join(".radicle");
    let creator = authenticate(&bundle, &profile, "native-append-adoption", None);
    let mut env = Environment::new(work.clone(), home.clone());
    let path = std::env::join_paths(
        [bin.clone(), artifacts.path().to_path_buf()]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    env.processes.variables.insert("PATH".into(), path);
    let version = env
        .processes
        .execute(
            &work,
            bin.join("rad").to_str().unwrap(),
            &["--version"],
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(version.status.success());
    assert!(version.stdout.contains("1.10.3"));

    let child = std::process::Command::new(bin.join("radicle-node"))
        .env_clear()
        .envs(&env.processes.variables)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut node = NativeNode(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while weforge::node::probe(&env.processes, &bin.join("rad"), &profile, &creator.did).unwrap()
        != weforge::node::NodeState::Healthy
    {
        if let Some(status) = node.0.try_wait().unwrap() {
            use std::io::Read;
            let mut diagnostic = String::new();
            node.0
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut diagnostic)
                .unwrap();
            panic!("offline node exited during startup ({status}): {diagnostic}");
        }
        assert!(
            Instant::now() < deadline,
            "offline node did not become healthy"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let project = work.join("my-project-append");
    fs::create_dir(&project).unwrap();
    native_git(
        &env,
        &project,
        &["init", "--template=", "--initial-branch=topic"],
    );
    for (key, value) in [
        ("user.name", "Project Owner"),
        ("user.email", "owner@example.test"),
        ("maintenance.auto", "false"),
        ("remote.origin.url", "https://example.test/project.git"),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("remote.origin.pushurl", "ssh://example.test/project.git"),
        ("branch.topic.remote", "origin"),
        ("branch.topic.merge", "refs/heads/topic"),
        ("push.default", "current"),
        ("branch.topic.pushRemote", "origin"),
        ("remote.pushDefault", "origin"),
    ] {
        native_git(&env, &project, &["config", key, value]);
    }
    let heads = [
        ("CONTRIBUTING.md", "contributing head\r\n"),
        ("AGENTS.md", "agents head\n"),
        ("CLAUDE.md", "claude head without newline"),
    ];
    fs::write(project.join("README.md"), "existing readme\n").unwrap();
    fs::write(project.join("app.txt"), "application head\n").unwrap();
    for (path, content) in heads {
        fs::write(project.join(path), content).unwrap();
    }
    fs::set_permissions(
        project.join("AGENTS.md"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    native_git(&env, &project, &["add", "."]);
    native_git(&env, &project, &["commit", "-m", "Existing history"]);
    let original_head = native_git(&env, &project, &["rev-parse", "HEAD"]);

    let indexes = [
        ("CONTRIBUTING.md", "contributing staged without newline"),
        ("AGENTS.md", "agents staged\r\n"),
        ("CLAUDE.md", "claude staged\n"),
    ];
    let workings = [
        ("CONTRIBUTING.md", "contributing working\r\n"),
        ("AGENTS.md", "agents working without newline"),
        ("CLAUDE.md", "claude working\n"),
    ];
    for (path, content) in indexes {
        fs::write(project.join(path), content).unwrap();
        native_git(&env, &project, &["add", path]);
    }
    for (path, content) in workings {
        fs::write(project.join(path), content).unwrap();
    }
    fs::write(project.join("README.md"), "owner readme edit\n").unwrap();
    fs::write(project.join("app.txt"), "application staged\n").unwrap();
    native_git(&env, &project, &["add", "app.txt"]);
    fs::write(project.join("app.txt"), "application working\n").unwrap();
    let config_before = native_local_config(&env, &project);

    env.cwd = project.clone();
    let request = SetupRequest {
        private: Some(true),
        no_install: Some(true),
        external_node: Some(true),
        json: true,
        ..Default::default()
    };
    let ready = run(request.clone(), &mut env).unwrap();
    let setup_commit = native_git(&env, &project, &["rev-parse", "HEAD"]);
    assert_eq!(ready.initial_commit.as_deref(), Some(setup_commit.as_str()));
    assert_eq!(
        native_git(&env, &project, &["rev-parse", "HEAD^"]),
        original_head
    );
    assert_eq!(
        native_git(
            &env,
            &project,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
        ),
        ".agents/skills/weforge-radicle/SKILL.md\n.claude/skills/weforge-radicle\nAGENTS.md\nCLAUDE.md\nCONTRIBUTING.md"
    );
    for (((path, head), (_, index)), (_, working)) in heads.into_iter().zip(indexes).zip(workings) {
        let asset = match path {
            "CONTRIBUTING.md" => include_str!("../assets/scaffold/append/CONTRIBUTING.md"),
            "AGENTS.md" => include_str!("../assets/scaffold/append/AGENTS.md"),
            "CLAUDE.md" => include_str!("../assets/scaffold/CLAUDE.md"),
            _ => unreachable!(),
        };
        let suffix = format!("\n\n{asset}");
        let committed = env
            .processes
            .git(&project, &["show", &format!("HEAD:{path}")])
            .unwrap();
        assert!(committed.status.success());
        assert_eq!(
            committed.stdout.as_bytes(),
            [head.as_bytes(), suffix.as_bytes()].concat()
        );
        let staged = env
            .processes
            .git(&project, &["show", &format!(":{path}")])
            .unwrap();
        assert!(staged.status.success());
        assert_eq!(
            staged.stdout.as_bytes(),
            [index.as_bytes(), suffix.as_bytes()].concat()
        );
        assert_eq!(
            fs::read(project.join(path)).unwrap(),
            [working.as_bytes(), suffix.as_bytes()].concat()
        );
    }
    assert_eq!(
        fs::read_to_string(project.join("README.md")).unwrap(),
        "owner readme edit\n"
    );
    assert_eq!(
        native_git(&env, &project, &["show", "HEAD:app.txt"]),
        "application head"
    );
    assert_eq!(
        native_git(&env, &project, &["show", ":app.txt"]),
        "application staged"
    );
    assert_eq!(
        fs::read_to_string(project.join("app.txt")).unwrap(),
        "application working\n"
    );
    assert!(
        native_git(&env, &project, &["ls-tree", "HEAD", "AGENTS.md"]).starts_with("100755 blob ")
    );
    let journal = weforge::state::journal_path(&home, &project);
    assert_adopted_config_only_adds_owned_remote(
        &config_before,
        &native_local_config(&env, &project),
        &journal,
        ready.rid.as_deref().unwrap(),
        &creator.did,
    );

    let inspect = env
        .processes
        .execute(
            &project,
            bin.join("rad").to_str().unwrap(),
            &["inspect", "--identity"],
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(inspect.status.success(), "{}", inspect.stdout);
    let document: serde_json::Value = serde_json::from_str(&inspect.stdout).unwrap();
    assert_eq!(document["visibility"]["type"], "private");
    assert_eq!(document["delegates"], serde_json::json!([creator.did]));
    assert_eq!(document["threshold"], 1);
    assert!(document["visibility"]["allow"].is_null());
    let rid = ready.rid.as_deref().unwrap();
    let stored = profile
        .join("storage")
        .join(rid.strip_prefix("rad:").unwrap());
    let native_ref = format!(
        "refs/namespaces/{}/refs/heads/topic",
        creator.did.strip_prefix("did:key:").unwrap()
    );
    assert_eq!(
        native_git(&env, &stored, &["rev-parse", &native_ref]),
        setup_commit
    );

    fs::create_dir(project.join("sub")).unwrap();
    let completed_config = native_local_config(&env, &project);
    let completed_index = fs::read(project.join(".git/index")).unwrap();
    env.cwd = project.join("sub");
    let rerun = run(SetupRequest::default(), &mut env).unwrap();
    assert_eq!(rerun.rid, ready.rid);
    assert_eq!(rerun.initial_commit, ready.initial_commit);
    assert_eq!(
        native_git(&env, &project, &["rev-parse", "HEAD"]),
        setup_commit
    );
    assert_eq!(
        fs::read(project.join(".git/index")).unwrap(),
        completed_index
    );
    assert_eq!(native_local_config(&env, &project), completed_config);

    let manual = work.join("manual-append");
    fs::create_dir(&manual).unwrap();
    native_git(
        &env,
        &manual,
        &["init", "--template=", "--initial-branch=topic"],
    );
    for (key, value) in [
        ("user.name", "Project Owner"),
        ("user.email", "owner@example.test"),
        ("maintenance.auto", "false"),
        ("push.default", "nothing"),
        ("remote.pushDefault", "origin"),
    ] {
        native_git(&env, &manual, &["config", key, value]);
    }
    fs::write(manual.join("CONTRIBUTING.md"), "manual head\n").unwrap();
    native_git(&env, &manual, &["add", "CONTRIBUTING.md"]);
    native_git(&env, &manual, &["commit", "-m", "Manual history"]);
    fs::write(manual.join("CONTRIBUTING.md"), "manual staged\n").unwrap();
    native_git(&env, &manual, &["add", "CONTRIBUTING.md"]);
    fs::write(manual.join("CONTRIBUTING.md"), "manual working\n").unwrap();
    let manual_head = native_git(&env, &manual, &["rev-parse", "HEAD"]);
    let manual_index = fs::read(manual.join(".git/index")).unwrap();
    let manual_config_before = native_local_config(&env, &manual);
    env.cwd = manual.clone();
    let manual_ready = run(
        SetupRequest {
            no_commit: Some(true),
            ..request
        },
        &mut env,
    )
    .unwrap();
    assert_eq!(
        manual_ready.initial_commit.as_deref(),
        Some(manual_head.as_str())
    );
    assert_eq!(
        native_git(&env, &manual, &["rev-parse", "HEAD"]),
        manual_head
    );
    assert_eq!(fs::read(manual.join(".git/index")).unwrap(), manual_index);
    let manual_suffix = format!(
        "\n\n{}",
        include_str!("../assets/scaffold/append/CONTRIBUTING.md")
    );
    assert_eq!(
        fs::read(manual.join("CONTRIBUTING.md")).unwrap(),
        [b"manual working\n".as_slice(), manual_suffix.as_bytes()].concat()
    );
    let manual_journal = weforge::state::journal_path(&home, &manual);
    assert_adopted_config_only_adds_owned_remote(
        &manual_config_before,
        &native_local_config(&env, &manual),
        &manual_journal,
        manual_ready.rid.as_deref().unwrap(),
        &creator.did,
    );
    let manual_stored = profile.join("storage").join(
        manual_ready
            .rid
            .as_deref()
            .unwrap()
            .strip_prefix("rad:")
            .unwrap(),
    );
    assert_eq!(
        native_git(&env, &manual_stored, &["rev-parse", &native_ref]),
        manual_head
    );

    eprintln!(
        "native append-adoption evidence: version={} rid={} setup_commit={} manual_rid={} manual_commit={}",
        version.stdout.trim(),
        rid,
        setup_commit,
        manual_ready.rid.as_deref().unwrap(),
        manual_head
    );
    let stop = env
        .processes
        .execute(
            &work,
            bin.join("rad").to_str().unwrap(),
            &["node", "stop"],
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(stop.status.success(), "{}", stop.stdout);
    node.0.wait().unwrap();
    assert_eq!(
        weforge::node::probe(&env.processes, &bin.join("rad"), &profile, &creator.did).unwrap(),
        weforge::node::NodeState::Stopped
    );
}

#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn private_end_to_end(version: &str) {
    use std::time::{Duration, Instant};
    use weforge::{
        cli::SetupRequest,
        report::Error,
        setup::{Environment, run},
    };
    let archive = std::path::PathBuf::from(format!(
        "/tmp/weforge-radicle-{version}-verify/radicle-{version}-x86_64-unknown-linux-musl.tar.xz"
    ));
    let bundle = tempdir_from_archive(&archive);
    let bin = find(&bundle, "rad").parent().unwrap().to_path_buf();
    let artifacts = artifact_bin();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir(&work).unwrap();
    let profile = home.join(".radicle");
    let creator = authenticate(&bundle, &profile, "native-e2e", None);
    let mut env = Environment::new(work.clone(), home.clone());
    let path = std::env::join_paths(
        [bin.clone(), artifacts.path().to_path_buf()]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    env.processes.variables.insert("PATH".into(), path.clone());
    for binary in ["rad", "radicle-node", "git-remote-rad"] {
        let out = env
            .processes
            .execute(
                &work,
                bin.join(binary).to_str().unwrap(),
                &["--version"],
                Duration::from_secs(10),
            )
            .unwrap();
        assert!(out.status.success());
        assert!(out.stdout.contains(version), "{binary}: {}", out.stdout);
    }
    let child = std::process::Command::new(bin.join("radicle-node"))
        .env_clear()
        .envs(&env.processes.variables)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut child = NativeNode(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while weforge::node::probe(&env.processes, &bin.join("rad"), &profile, &creator.did).unwrap()
        != weforge::node::NodeState::Healthy
    {
        assert!(child.0.try_wait().unwrap().is_none());
        assert!(
            Instant::now() < deadline,
            "offline node did not become healthy"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    for (index, boundary) in [
        "DocumentRecorded",
        "NativeDirectoryPrepared",
        "NativeIdentityInitialized",
        "ScratchInitialized",
        "StorageRenamed",
        "RemoteLinked",
        "PolicySet",
        "ReadySaved",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("native-{index}");
        let request = SetupRequest {
            name: Some(name.clone()),
            private: Some(true),
            no_install: Some(true),
            external_node: Some(true),
            json: true,
            ..Default::default()
        };
        env.cwd.clone_from(&work);
        env.fault_hook = Some(Box::new(move |b, _| {
            if format!("{b:?}") == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(request.clone(), &mut env).unwrap_err().code,
            "interrupted",
            "{version} {boundary}"
        );
        let journal = weforge::state::journal_path(&home, &work.join(&name));
        let before = weforge::state::load(&journal).unwrap();
        env.fault_hook = None;
        let ready = run(request.clone(), &mut env).unwrap();
        assert_eq!(ready.status, "ready");
        assert_eq!(ready.rid, before.rid);
        let p = work.join(&name);
        env.cwd.clone_from(&p);
        assert_eq!(
            run(
                SetupRequest {
                    json: true,
                    ..Default::default()
                },
                &mut env
            )
            .unwrap()
            .rid,
            ready.rid
        );
        let fetch = env.processes.git(&p, &["fetch", "rad"]).unwrap();
        assert!(
            fetch.status.success(),
            "normal Git fetch failed: {}",
            fetch.stdout
        );
        let upstream = env
            .processes
            .git(&p, &["rev-parse", "@{upstream}"])
            .unwrap();
        assert_eq!(
            Some(upstream.stdout.trim()),
            ready.initial_commit.as_deref()
        );
        let inspect = env
            .processes
            .execute(
                &p,
                bin.join("rad").to_str().unwrap(),
                &["inspect", "--identity"],
                Duration::from_secs(10),
            )
            .unwrap();
        assert!(inspect.status.success());
        let doc: serde_json::Value = serde_json::from_str(&inspect.stdout).unwrap();
        assert_eq!(doc["visibility"]["type"], "private");
        assert_eq!(doc["delegates"], serde_json::json!([creator.did]));
        assert_eq!(doc["threshold"], 1);
        assert!(doc["visibility"]["allow"].is_null());
        assert!(
            env.processes
                .git(&p, &["commit", "--allow-empty", "-m", "later user work"])
                .unwrap()
                .status
                .success()
        );
        assert!(
            env.processes
                .git(&p, &["push", "rad"])
                .unwrap()
                .status
                .success()
        );
        assert_eq!(
            run(
                SetupRequest {
                    json: true,
                    ..Default::default()
                },
                &mut env
            )
            .unwrap()
            .initial_commit,
            ready.initial_commit
        );
        if index == 1 || index == 3 {
            let peer = authenticate(&bundle, &home.join(format!("peer-{index}")), "peer", None);
            let change = env
                .processes
                .execute(
                    &p,
                    bin.join("rad").to_str().unwrap(),
                    &[
                        "id",
                        "update",
                        "--title",
                        "Authorize peer",
                        "--description",
                        "Owner choice",
                        if index == 1 { "--allow" } else { "--delegate" },
                        &peer.did,
                    ],
                    Duration::from_secs(10),
                )
                .unwrap();
            assert!(change.status.success(), "owner authorization change failed");
            let before = env
                .processes
                .execute(
                    &p,
                    bin.join("rad").to_str().unwrap(),
                    &["inspect", "--identity"],
                    Duration::from_secs(10),
                )
                .unwrap()
                .stdout;
            assert_eq!(
                run(
                    SetupRequest {
                        json: true,
                        ..Default::default()
                    },
                    &mut env
                )
                .unwrap_err()
                .code,
                "state_conflict"
            );
            let after = env
                .processes
                .execute(
                    &p,
                    bin.join("rad").to_str().unwrap(),
                    &["inspect", "--identity"],
                    Duration::from_secs(10),
                )
                .unwrap()
                .stdout;
            assert_eq!(after, before);
        }
        if index == 2 {
            let second = work.join("other-parent");
            fs::create_dir(&second).unwrap();
            env.cwd = second;
            let collision = run(request.clone(), &mut env).unwrap_err();
            assert_eq!(collision.code, "state_conflict");
            assert!(collision.message.contains("choose another name"));
            env.cwd.clone_from(&p);
        }
        // A later owner's public visibility is preserved, never restored to private.
        if index == 0 {
            let publish = env
                .processes
                .execute(
                    &p,
                    bin.join("rad").to_str().unwrap(),
                    &["publish"],
                    Duration::from_secs(10),
                )
                .unwrap();
            assert!(publish.status.success());
            let error = run(
                SetupRequest {
                    json: true,
                    ..Default::default()
                },
                &mut env,
            )
            .unwrap_err();
            assert_eq!(error.code, "state_conflict");
            let inspect = env
                .processes
                .execute(
                    &p,
                    bin.join("rad").to_str().unwrap(),
                    &["inspect", "--identity"],
                    Duration::from_secs(10),
                )
                .unwrap();
            let doc: serde_json::Value = serde_json::from_str(&inspect.stdout).unwrap();
            // Public is the native document's omitted/default visibility.
            assert!(doc.get("visibility").is_none_or(|v| v["type"] == "public"));
        }
    }
}

#[test]
#[ignore = "uses verified native Radicle policy CLI"]
fn completed_rerun_preserves_followed_scope_and_reports_conflict() {
    let bundle = verified_bundle();
    let f = support::Fixture::new();
    let ready = weforge::setup::run(support::request(), &mut f.env()).unwrap();
    let env = f.env();
    let native = find(&bundle, "rad");
    let output = env
        .processes
        .execute(
            &f.parent,
            native.to_str().unwrap(),
            &[
                "seed",
                ready.rid.as_deref().unwrap(),
                "--scope",
                "followed",
                "--no-fetch",
            ],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert!(output.status.success(), "native scope edit must succeed");
    let before = env
        .processes
        .execute(
            &f.parent,
            native.to_str().unwrap(),
            &["seed"],
            std::time::Duration::from_secs(10),
        )
        .unwrap()
        .stdout;
    assert!(before.contains("followed"));
    let result = weforge::setup::run(support::request(), &mut f.env());
    assert!(
        result.is_err(),
        "narrowed seeding scope must not report ready"
    );
    assert_eq!(result.unwrap_err().code, "state_conflict");
    let after = env
        .processes
        .execute(
            &f.parent,
            native.to_str().unwrap(),
            &["seed"],
            std::time::Duration::from_secs(10),
        )
        .unwrap()
        .stdout;
    assert_eq!(before, after);
}

#[test]
#[ignore = "uses the verified radicle-artifact 0.20.0 binaries"]
fn managed_artifact_tools_resolve_through_rad_plugin_dispatch() {
    use weforge::toolchain::{self, ToolOutcome, Toolchain};
    let bundle = verified_bundle();
    let bin = find(&bundle, "rad").parent().unwrap().to_path_buf();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let cache = home.join(".cache/weforge/downloads/radicle-artifact/0.20.0");
    fs::create_dir_all(&cache).unwrap();
    for name in ["rad-artifact", "rad-artifact-node"] {
        let file = format!("{name}_0.20.0_x86_64-unknown-linux-musl");
        fs::copy(
            std::path::Path::new(ARTIFACT_SOURCE).join(&file),
            cache.join(&file),
        )
        .unwrap();
    }
    let mut env = weforge::setup::Environment::new(temp.path().to_path_buf(), home.clone());
    let path = std::env::join_paths([
        bin.as_path(),
        std::path::Path::new("/usr/bin"),
        std::path::Path::new("/bin"),
    ])
    .unwrap();
    env.processes.variables.insert("PATH".into(), path);
    env.host = Some(weforge::platform::Host {
        platform: weforge::platform::Platform::LinuxApt,
        architecture: weforge::platform::Architecture::X86_64,
        target: "x86_64-unknown-linux-musl".into(),
    });
    let mut report = Toolchain::default();
    toolchain::ensure(&env, &home, true, &mut report).unwrap();
    let outcome = |name: &str| {
        report
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap()
            .outcome
    };
    assert_eq!(outcome("rad"), ToolOutcome::Reused);
    assert_eq!(outcome("rad-artifact"), ToolOutcome::Installed);
    assert_eq!(outcome("rad-artifact-node"), ToolOutcome::Installed);

    let dispatch = std::env::join_paths([
        home.join(".local/bin").as_path(),
        bin.as_path(),
        std::path::Path::new("/usr/bin"),
        std::path::Path::new("/bin"),
    ])
    .unwrap();
    let out = std::process::Command::new(bin.join("rad"))
        .args(["artifact", "--version"])
        .env_clear()
        .env("HOME", &home)
        .env("RAD_HOME", home.join(".radicle"))
        .env("PATH", dispatch)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("radicle-artifact 0.20.0"));
}

#[test]
#[ignore = "starts native Radicle and artifact daemons in a disposable profile"]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn offline_artifact_seed_and_download_round_trip() {
    use std::time::{Duration, Instant};
    use weforge::{
        cli::SetupRequest,
        report::ArtifactDownloads,
        setup::{Environment, run},
    };
    let bundle = verified_bundle();
    let bin = find(&bundle, "rad").parent().unwrap().to_path_buf();
    let artifacts = artifact_bin();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir(&work).unwrap();
    let profile = home.join(".radicle");
    let creator = authenticate(&bundle, &profile, "artifact-e2e", None);
    let mut env = Environment::new(work.clone(), home.clone());
    let path = std::env::join_paths([
        bin.as_path(),
        artifacts.path(),
        std::path::Path::new("/usr/bin"),
        std::path::Path::new("/bin"),
    ])
    .unwrap();
    env.processes.variables.insert("PATH".into(), path);
    offline_iroh(&mut env);
    let child = std::process::Command::new(bin.join("radicle-node"))
        .env_clear()
        .envs(&env.processes.variables)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut node = NativeNode(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while weforge::node::probe(&env.processes, &bin.join("rad"), &profile, &creator.did).unwrap()
        != weforge::node::NodeState::Healthy
    {
        assert!(node.0.try_wait().unwrap().is_none());
        assert!(
            Instant::now() < deadline,
            "offline node did not become healthy"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _daemon = ArtifactDaemon {
        rad_artifact: artifacts.path().join("rad-artifact"),
        home: home.clone(),
        profile: profile.clone(),
    };
    let ready = run(
        SetupRequest {
            name: Some("artifacts".into()),
            private: Some(true),
            no_install: Some(true),
            no_startup: Some(true),
            json: true,
            ..Default::default()
        },
        &mut env,
    )
    .unwrap();
    assert_eq!(
        ready.artifact_downloads,
        Some(ArtifactDownloads::Ready),
        "{:?}",
        ready.warnings
    );
    let rid = ready.rid.clone().unwrap();
    let project = work.join("artifacts");
    fs::write(project.join("hello.txt"), "hello from weforge\n").unwrap();
    let rad = bin.join("rad");
    let rad = rad.to_str().unwrap();
    let register = env
        .processes
        .execute(
            &project,
            rad,
            &[
                "artifact",
                "-r",
                &rid,
                "register",
                "hello.txt",
                "--revision",
                "HEAD",
                "--name",
                "hello.txt",
                "--seed",
                "--no-announce",
                "--no-input",
            ],
            Duration::from_secs(60),
        )
        .unwrap();
    assert!(register.status.success(), "{}", register.stdout);
    let cid = env
        .processes
        .execute(
            &project,
            rad,
            &["artifact", "cid", "hello.txt"],
            Duration::from_secs(30),
        )
        .unwrap();
    assert!(cid.status.success());
    let cid = cid.stdout.trim().to_owned();
    let out = temp.path().join("downloaded.txt");
    let download = env
        .processes
        .execute(
            &work,
            rad,
            &[
                "artifact",
                "-r",
                &rid,
                "download",
                "--cid",
                &cid,
                "--offline",
                "-o",
                out.to_str().unwrap(),
                "--no-input",
            ],
            Duration::from_secs(60),
        )
        .unwrap();
    assert!(download.status.success(), "{}", download.stdout);
    assert_eq!(
        fs::read(&out).unwrap(),
        fs::read(project.join("hello.txt")).unwrap()
    );
    drop(node);
}

#[test]
#[ignore = "uses verified bundle cache to recover an interrupted download"]
fn failed_download_without_publication_recovers_same_operation() {
    use weforge::{
        report::Error,
        setup::{Boundary, run},
    };
    let f = support::Fixture::new();
    let mut env = f.env();
    env.processes
        .variables
        .insert("PATH".into(), "/usr/bin:/bin".into());
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::PublicationSaved {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(support::request(), &mut env).unwrap_err().code,
        "interrupted"
    );
    let setup = weforge::state::load(&f.journal()).unwrap();
    let cache = f.home.join(".cache/weforge/downloads/radicle/1.10.3");
    fs::create_dir_all(&cache).unwrap();
    let name = "radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz";
    let error = weforge::tools::fetch_with_policy(
        "https://127.0.0.1:9/unreachable",
        &cache.join(name),
        1024,
        weforge::tools::DownloadPolicy {
            attempt_timeout: std::time::Duration::from_millis(200),
        },
        &env.processes,
    )
    .unwrap_err();
    assert_eq!(error.code, "tool_failed");
    let source = std::path::Path::new("/tmp/weforge-radicle-1.10.3-verify");
    fs::copy(source.join(name), cache.join(name)).unwrap();
    fs::copy(
        source.join(format!("{name}.sig")),
        cache.join(format!("{name}.sig")),
    )
    .unwrap();
    let artifact_cache = f
        .home
        .join(".cache/weforge/downloads/radicle-artifact/0.20.0");
    fs::create_dir_all(&artifact_cache).unwrap();
    for name in ["rad-artifact", "rad-artifact-node"] {
        let file = format!("{name}_0.20.0_x86_64-unknown-linux-musl");
        fs::copy(
            std::path::Path::new(ARTIFACT_SOURCE).join(&file),
            artifact_cache.join(&file),
        )
        .unwrap();
    }
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::GitCreated {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(support::request(), &mut env).unwrap_err().code,
        "interrupted",
        "recovery must reach Git after installing tools"
    );
    let resumed = weforge::state::load(&f.journal()).unwrap();
    assert_eq!(resumed.id, setup.id);
    assert!(resumed.complete("tools"));
    let toolchains = f.home.join(".local/share/weforge/toolchains");
    for versions in [
        toolchains.join("radicle/1.10.3"),
        toolchains.join("radicle-artifact/0.20.0"),
    ] {
        assert!(
            versions
                .join("x86_64-unknown-linux-musl/.weforge-operation")
                .is_file()
        );
        assert!(
            fs::read_dir(&versions).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with('.')),
            "no staging remains in {}",
            versions.display()
        );
    }
}

#[test]
#[ignore = "starts protected nodes in a disposable profile with the verified bundle"]
fn protected_runner_requires_passphrase_on_each_start_and_preserves_key() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let bundle = verified_bundle();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    let identity = authenticate(
        &bundle,
        &profile,
        "protected-runner",
        Some("native-runner-secret"),
    );
    let key = fs::read(profile.join("keys/radicle")).unwrap();
    let rad = find(&bundle, "rad");
    let path = std::env::join_paths([
        rad.parent().unwrap(),
        std::path::Path::new("/usr/bin"),
        std::path::Path::new("/bin"),
    ])
    .unwrap();
    let mut processes = weforge::process::Processes::new(&home);
    processes.variables.insert("PATH".into(), path.clone());
    for _ in 0..2 {
        let locked = Command::new(env!("CARGO_BIN_EXE_weforge"))
            .env_clear()
            .env("HOME", &home)
            .env("RAD_HOME", &profile)
            .env("PATH", &path)
            .args(["node-runner", "--profile", profile.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(locked.status.success());
        assert!(String::from_utf8_lossy(&locked.stderr).contains("unlock_required"));
        let mut runner = NativeNode(
            Command::new(env!("CARGO_BIN_EXE_weforge"))
                .env_clear()
                .env("HOME", &home)
                .env("RAD_HOME", &profile)
                .env("PATH", &path)
                .env("RAD_PASSPHRASE", "native-runner-secret")
                .args(["node-runner", "--profile", profile.to_str().unwrap()])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        while weforge::node::probe(&processes, &rad, &profile, &identity.did).unwrap()
            != weforge::node::NodeState::Healthy
        {
            if let Some(status) = runner.0.try_wait().unwrap() {
                use std::io::Read;
                let mut diagnostic = String::new();
                runner
                    .0
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut diagnostic)
                    .unwrap();
                runner
                    .0
                    .stdout
                    .take()
                    .unwrap()
                    .read_to_string(&mut diagnostic)
                    .unwrap();
                panic!("runner exited before readiness ({status}): {diagnostic}");
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fs::read(profile.join("keys/radicle")).unwrap(), key);
        let stop = processes
            .execute(
                &home,
                rad.to_str().unwrap(),
                &["node", "stop"],
                Duration::from_secs(10),
            )
            .unwrap();
        assert!(stop.status.success());
        runner.0.wait().unwrap();
        assert_eq!(
            weforge::node::probe(&processes, &rad, &profile, &identity.did).unwrap(),
            weforge::node::NodeState::Stopped
        );
    }
    // Generated helper paths and runner state contain no invocation credential.
    for path in walkdir(&home.join(".local")) {
        if fs::symlink_metadata(&path).unwrap().is_file() {
            assert!(
                !String::from_utf8_lossy(&fs::read(path).unwrap()).contains("native-runner-secret")
            );
        }
    }
}
