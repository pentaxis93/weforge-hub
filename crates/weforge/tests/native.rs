#![allow(clippy::unwrap_used)]

mod support;
use std::fs;
use tempfile::TempDir;
use weforge::radicle::{self, ProfileState, SignerState};

const ARTIFACT_SOURCE: &str = "/tmp/weforge-radicle-artifact-0.20.0-verify";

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
