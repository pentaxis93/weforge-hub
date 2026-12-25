#![allow(clippy::unwrap_used)]

mod support;
use std::{fs, path::PathBuf};
use tempfile::TempDir;
use weforge::radicle::{self, ProfileState, SignerState};

const ARTIFACT_SOURCE: &str = "/tmp/weforge-radicle-artifact-0.20.0-verify";

fn authenticate(
    bundle: &TempDir,
    profile: &std::path::Path,
    alias: &str,
    passphrase: Option<&str>,
) -> radicle::ProfileInfo {
    authenticate_with(&find(bundle, "rad"), profile, alias, passphrase)
}

fn authenticate_with(
    rad: &std::path::Path,
    profile: &std::path::Path,
    alias: &str,
    passphrase: Option<&str>,
) -> radicle::ProfileInfo {
    fs::create_dir_all(profile.parent().unwrap()).unwrap();
    let processes = weforge::process::Processes::new(profile.parent().unwrap());
    let info = radicle::authenticate_new(&processes, rad, profile, alias, passphrase).unwrap();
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
    assert_eq!(error.code, "credential-required");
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
    assert_eq!(error.code, "profile-partial");
    let rad = find(&bundle, "rad");
    let processes = weforge::process::Processes::new(home.parent().unwrap());
    let create = radicle::authenticate_new(&processes, &rad, &home, "alice", None).unwrap_err();
    assert_eq!(create.code, "profile-partial");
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
        &test_fixture::system_program("ssh-keygen"),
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

struct NativeNode(std::process::Child);
impl Drop for NativeNode {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    let path = std::env::join_paths(
        std::iter::once(bin.clone()).chain(test_fixture::system_dirs(temp.path())),
    )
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

    let dispatch = std::env::join_paths(
        [home.join(".local/bin"), bin.clone()]
            .into_iter()
            .chain(test_fixture::system_dirs(temp.path())),
    )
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
    let path = std::env::join_paths(
        std::iter::once(rad.parent().unwrap().to_path_buf())
            .chain(test_fixture::system_dirs(temp.path())),
    )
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
        assert!(String::from_utf8_lossy(&locked.stderr).contains("unlock-required"));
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

/// A committed repository at `path` on branch `main`.
fn committed(path: &std::path::Path) {
    fs::create_dir_all(path).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@example.test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "first",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(path)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_rad_init_creates_a_public_unseeded_repository_this_adapter_reads() {
    let (bin, _bundle) = pinned_rad();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    let creator = authenticate_with(&bin.join("rad"), &profile, "native-init", None);
    let root = temp.path().join("orchard");
    committed(&root);
    let processes = native_processes_in(&bin, &home, &profile);
    radicle::rad_init(
        &processes,
        &bin.join("rad"),
        &root,
        "orchard",
        "Fruit",
        None,
    )
    .unwrap();
    let rid = remote_rid(&root);
    let radicle::StorageState::Present(stored) =
        radicle::stored_repository(&profile, &rid).unwrap()
    else {
        panic!("rad init left no readable repository at {rid}");
    };
    assert!(stored.public && stored.signed);
    assert_eq!(stored.delegates, [creator.did]);
    assert!(radicle::ensure_seeded(&profile, &rid).unwrap());
    assert!(!radicle::ensure_seeded(&profile, &rid).unwrap());
    let again = radicle::rad_init(
        &processes,
        &bin.join("rad"),
        &root,
        "orchard",
        "Fruit",
        None,
    )
    .unwrap_err();
    assert_eq!(again.code, "tool-failed");
    assert!(
        again.message.contains("already initialized"),
        "{}",
        again.message
    );
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_no_seed_repository_is_seeded_by_the_adapter() {
    let (bin, _bundle) = pinned_rad();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    authenticate_with(&bin.join("rad"), &profile, "native-seed", None);
    let root = temp.path().join("unseeded");
    committed(&root);
    let rad = bin.join("rad");
    let status = std::process::Command::new(&rad)
        .current_dir(&root)
        .env("RAD_HOME", &profile)
        .args([
            "init",
            "--public",
            "--name",
            "unseeded",
            "--description",
            "",
            "--no-confirm",
            "--no-seed",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let rid = remote_rid(&root);
    assert!(radicle::ensure_seeded(&profile, &rid).unwrap());
    assert!(!radicle::ensure_seeded(&profile, &rid).unwrap());
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_rad_init_existing_attaches_a_plain_clone() {
    let (bin, _bundle) = pinned_rad();
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    authenticate_with(&bin.join("rad"), &profile, "native-existing", None);
    let root = temp.path().join("original");
    committed(&root);
    let processes = native_processes_in(&bin, &home, &profile);
    let rad = bin.join("rad");
    radicle::rad_init(&processes, &rad, &root, "original", "", None).unwrap();
    let rid = remote_rid(&root);
    let clone = temp.path().join("clone");
    assert!(
        std::process::Command::new("git")
            .args([
                "clone",
                "-q",
                root.to_str().unwrap(),
                clone.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );
    radicle::rad_init_existing(&processes, &rad, &clone, &rid, None).unwrap();
    assert_eq!(remote_rid(&clone), rid);
}

/// Build the network state directly: a real fetch producing it needs a remote
/// holding invalid signed refs for this identity.
#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_own_repository_beside_another_identity_is_not_repaired() {
    let (bin, _bundle) = pinned_rad();
    let rad = bin.join("rad");
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    let creator = authenticate_with(&rad, &profile, "native-own", None);
    let root = temp.path().join("orchard");
    committed(&root);
    let processes = native_processes_in(&bin, &home, &profile);
    radicle::rad_init(&processes, &rad, &root, "orchard", "", None).unwrap();
    let rid = remote_rid(&root);
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    let refs = std::process::Command::new("git")
        .current_dir(&storage)
        .args(["for-each-ref", "--format=%(refname)", "refs/namespaces/"])
        .output()
        .unwrap();
    assert!(refs.status.success());
    let refs = String::from_utf8(refs.stdout).unwrap();
    assert!(!refs.is_empty());
    let prefix = format!(
        "refs/namespaces/{}/",
        creator.did.trim_start_matches("did:key:")
    );
    assert!(
        refs.lines().all(|reference| reference.starts_with(&prefix)),
        "{refs}"
    );
    support::remove_signed_refs(&profile, &rid, creator.did.trim_start_matches("did:key:"));
    let other = authenticate_with(
        &rad,
        &temp.path().join("other/.radicle"),
        "native-other",
        None,
    );
    support::add_namespace(&profile, &rid, other.did.trim_start_matches("did:key:"));
    assert!(matches!(
        radicle::stored_repository(&profile, &rid).unwrap(),
        radicle::StorageState::Present(ref stored) if !stored.signed && stored.others
    ));
    let before = support::snapshot(&storage);
    let mut env = weforge::setup::Environment::new(root.clone(), home);
    env.processes = processes;
    let request = support::init_request();
    let observation = weforge::init::observe_radicle(&root, &request, &env).unwrap();
    assert_eq!(
        observation.radicle,
        weforge::init::Radicle::Present(rid.clone())
    );
    assert!(observation.delegate);
    assert!(
        std::process::Command::new("git")
            .current_dir(&root)
            .args(["remote", "remove", "rad"])
            .status()
            .unwrap()
            .success()
    );
    let error = weforge::init::observe_radicle(&root, &request, &env).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(error.recovery.contains(&format!("--existing {rid}")));
    assert!(error.recovery.contains("--name"));
    let attach = weforge::cli::InitRequest {
        existing: Some(rid.clone()),
        ..request
    };
    let observation = weforge::init::observe_radicle(&root, &attach, &env).unwrap();
    assert_eq!(observation.radicle, weforge::init::Radicle::Attach(rid));
    assert!(observation.delegate);
    assert_eq!(support::snapshot(&storage), before);
}

/// The two states an interrupted `rad init` leaves, produced by reducing a
/// completed native `rad init` to what each write boundary leaves: the identity
/// document without this identity's signed refs, and a directory without a
/// document. Each with and without the `rad` remote. The repair the spec names,
/// run with the native commands, yields the same RID; a rerun of `rad init`
/// alone does not.
#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_interrupted_rad_init_states_are_repaired_with_the_same_rid() {
    for (readable, remote) in [(true, false), (false, false), (true, true), (false, true)] {
        let (bin, _bundle) = pinned_rad();
        let rad = bin.join("rad");
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let profile = home.join(".radicle");
        let creator = authenticate_with(&rad, &profile, "native-repair", None);
        let root = temp.path().join("orchard");
        committed(&root);
        let processes = native_processes_in(&bin, &home, &profile);
        radicle::rad_init(&processes, &rad, &root, "orchard", "", None).unwrap();
        let rid = remote_rid(&root);
        let nid = creator.did.trim_start_matches("did:key:");
        if readable {
            support::remove_signed_refs(&profile, &rid, nid);
        } else {
            support::empty_storage_directory(&profile, &rid);
        }
        if !remote {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(["remote", "remove", "rad"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        // What `init` observes.
        let state = radicle::stored_repository(&profile, &rid).unwrap();
        if readable {
            assert!(
                matches!(state, radicle::StorageState::Present(ref s) if !s.signed && s.delegates == [creator.did.clone()]),
                "{state:?}"
            );
        } else {
            assert!(
                matches!(
                    state,
                    radicle::StorageState::Unreadable { signed: false, .. }
                ),
                "{state:?}"
            );
        }
        let branch = "main";
        assert_eq!(
            radicle::would_be_rid("orchard", "", branch, &creator.did).unwrap(),
            rid
        );
        // Rerunning `rad init` alone does not recover.
        if !remote {
            let again =
                radicle::rad_init(&processes, &rad, &root, "orchard", "", None).unwrap_err();
            assert!(
                again.message.contains("attempt to reinitialize"),
                "readable={readable}: {}",
                again.message
            );
        }
        // The repair, in the spec's order: clean, check storage, then the
        // remote, then rad init.
        radicle::rad_clean(&processes, &rad, &root, &rid).unwrap();
        assert_eq!(
            radicle::stored_repository(&profile, &rid).unwrap(),
            radicle::StorageState::Absent
        );
        if remote {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(["remote", "remove", "rad"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        radicle::rad_init(&processes, &rad, &root, "orchard", "", None).unwrap();
        assert_eq!(
            remote_rid(&root),
            rid,
            "readable={readable} remote={remote}"
        );
        let repaired = radicle::stored_repository(&profile, &rid).unwrap();
        assert!(
            matches!(repaired, radicle::StorageState::Present(ref s) if s.signed),
            "{repaired:?}"
        );
    }
}

#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_rad_clean_keeps_a_repository_this_identity_has_signed() {
    let (bin, _bundle) = pinned_rad();
    let rad = bin.join("rad");
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    authenticate_with(&rad, &profile, "native-keep", None);
    let root = temp.path().join("kept");
    committed(&root);
    let processes = native_processes_in(&bin, &home, &profile);
    radicle::rad_init(&processes, &rad, &root, "kept", "", None).unwrap();
    let rid = remote_rid(&root);
    radicle::rad_clean(&processes, &rad, &root, &rid).unwrap();
    let state = radicle::stored_repository(&profile, &rid).unwrap();
    assert!(
        matches!(state, radicle::StorageState::Present(ref s) if s.signed),
        "{state:?}"
    );
}

/// Attaching and cleaning sign nothing: `rad init --existing` and `rad clean`
/// work with a protected key, no passphrase and no agent (observed with rad
/// 1.10.3 on 2026-10-08; this test keeps it true). The exclusions are
/// explicit: `RAD_PASSPHRASE` and `SSH_AUTH_SOCK` are removed from the
/// child's environment and its stdin is closed, as `Processes` does.
#[test]
#[ignore = "uses verified 1.10.3 bundle and disposable offline native node"]
fn native_rad_init_existing_and_rad_clean_need_no_key() {
    let (bin, _bundle) = pinned_rad();
    let rad = bin.join("rad");
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let profile = home.join(".radicle");
    let creator = authenticate_with(
        &rad,
        &profile,
        "native-locked",
        Some("disposable-passphrase"),
    );
    let root = temp.path().join("original");
    committed(&root);
    let mut processes = native_processes_in(&bin, &home, &profile);
    radicle::rad_init(
        &processes,
        &rad,
        &root,
        "original",
        "",
        Some("disposable-passphrase"),
    )
    .unwrap();
    let rid = remote_rid(&root);
    // From here nothing can unlock the key.
    processes
        .variables
        .remove(std::ffi::OsStr::new("RAD_PASSPHRASE"));
    processes
        .variables
        .remove(std::ffi::OsStr::new("SSH_AUTH_SOCK"));
    assert!(
        !processes
            .variables
            .contains_key(std::ffi::OsStr::new("SSH_AUTH_SOCK"))
    );
    let clone = temp.path().join("clone");
    assert!(
        std::process::Command::new("git")
            .args([
                "clone",
                "-q",
                root.to_str().unwrap(),
                clone.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );
    radicle::rad_init_existing(&processes, &rad, &clone, &rid, None).unwrap();
    assert_eq!(remote_rid(&clone), rid);
    radicle::rad_clean(&processes, &rad, &root, &rid).unwrap();
    let state = radicle::stored_repository(&profile, &rid).unwrap();
    assert!(
        matches!(state, radicle::StorageState::Present(ref s) if s.signed && s.delegates == [creator.did.clone()]),
        "{state:?}"
    );
}

/// The directory holding the pinned `rad`, `radicle-node` and
/// `git-remote-rad`: `WEFORGE_RAD_BIN`'s directory when the variable names
/// rad 1.10.3, else the verified bundle (kept alive by the returned guard).
fn pinned_rad() -> (PathBuf, Option<TempDir>) {
    if let Some(rad) = std::env::var_os("WEFORGE_RAD_BIN") {
        let rad = PathBuf::from(rad);
        let version = std::process::Command::new(&rad)
            .arg("--version")
            .output()
            .unwrap();
        let version = String::from_utf8_lossy(&version.stdout);
        assert!(
            version.starts_with("rad 1.10.3 (7e1cb406"),
            "WEFORGE_RAD_BIN is {version}"
        );
        return (rad.parent().unwrap().to_path_buf(), None);
    }
    let bundle = verified_bundle();
    (
        find(&bundle, "rad").parent().unwrap().to_path_buf(),
        Some(bundle),
    )
}

fn native_processes_in(
    bin: &std::path::Path,
    home: &std::path::Path,
    profile: &std::path::Path,
) -> weforge::process::Processes {
    let mut processes = weforge::process::Processes::new(home);
    processes.variables.insert(
        "PATH".into(),
        std::env::join_paths(
            std::iter::once(bin.to_path_buf())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap(),
    );
    processes
        .variables
        .insert("RAD_HOME".into(), profile.as_os_str().to_owned());
    processes
}

fn remote_rid(root: &std::path::Path) -> String {
    let url = std::process::Command::new("git")
        .current_dir(root)
        .args(["config", "--get", "remote.rad.url"])
        .output()
        .unwrap();
    assert!(url.status.success(), "{url:?}");
    format!(
        "rad:{}",
        String::from_utf8(url.stdout)
            .unwrap()
            .trim()
            .trim_start_matches("rad://")
    )
}
