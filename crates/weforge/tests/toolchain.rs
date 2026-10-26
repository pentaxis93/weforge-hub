#![allow(clippy::unwrap_used)]

mod support;

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;
use weforge::{
    platform::{Architecture, Host, Platform},
    process::Processes,
    setup::Environment,
    state,
    toolchain::{self, ToolEntry, ToolOutcome, Toolchain},
    tools::{self, InstallOutcome},
};

const TARGET: &str = "x86_64-unknown-linux-musl";

/// The given directories, then the system's Git and OpenSSH, never a Radicle
/// on the operator's inherited PATH. `scratch` holds the system directories
/// that leave Radicle out.
fn search_path(scratch: &Path, directories: &[&Path]) -> OsString {
    std::env::join_paths(
        directories
            .iter()
            .map(|directory| directory.to_path_buf())
            .chain(test_fixture::system_dirs(scratch)),
    )
    .unwrap()
}

fn processes(home: &Path, path: &OsString) -> Processes {
    let mut processes = Processes::new(home);
    processes.variables.insert("PATH".into(), path.clone());
    processes
}

/// The embedded manifest with every artifact binary replaced by a fake whose
/// download is already cached under `home`. The URLs are unreachable, so a
/// test that needs a real download fails instead of using the network.
fn fake_manifest(home: &Path) -> tools::ToolchainManifest {
    let mut manifest = tools::manifest().unwrap();
    let cache = home.join(".cache/weforge/downloads/radicle-artifact/0.20.0");
    fs::create_dir_all(&cache).unwrap();
    for target in &mut manifest.artifact_tools.targets {
        for binary in &mut target.binaries {
            let bytes = support::artifact_script(&binary.name, "0.20.0");
            let file = format!("{}_0.20.0_{}", binary.name, target.target);
            binary.url = format!("https://127.0.0.1:9/{file}");
            binary.sha256 = format!("{:x}", Sha256::digest(bytes.as_bytes()));
            fs::write(cache.join(&file), bytes).unwrap();
        }
    }
    manifest
}

fn managed(home: &Path) -> PathBuf {
    home.join(".local/share/weforge/toolchains/radicle-artifact/0.20.0")
        .join(TARGET)
}

fn home(temp: &TempDir) -> PathBuf {
    let home = temp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    home
}

fn install(
    home: &Path,
    manifest: &tools::ToolchainManifest,
) -> Result<tools::ArtifactInstall, weforge::report::Error> {
    let path = search_path(home.parent().unwrap(), &[]);
    tools::install_artifact_tools_with(
        home,
        &manifest.artifact_tools,
        TARGET,
        &processes(home, &path),
    )
}

fn radicle_bin(temp: &TempDir) -> PathBuf {
    let bin = temp.path().join("radicle");
    support::radicle_tools(&bin);
    bin
}

fn toolchain_env(temp: &TempDir, directories: &[&Path]) -> (PathBuf, Environment) {
    let home = home(temp);
    let mut env = Environment::new(temp.path().to_path_buf(), home.clone());
    env.processes
        .variables
        .insert("PATH".into(), search_path(temp.path(), directories));
    env.host = Some(Host {
        platform: Platform::LinuxApt,
        architecture: Architecture::X86_64,
        target: TARGET.into(),
    });
    env.toolchain_wait = Duration::from_secs(30);
    (home, env)
}

fn entry<'a>(report: &'a Toolchain, name: &str) -> &'a ToolEntry {
    report
        .tools
        .iter()
        .find(|entry| entry.name == name)
        .unwrap()
}

fn lock_file(home: &Path) -> PathBuf {
    home.join(".local/state/weforge/toolchain.lock")
}

#[test]
fn a_compatible_toolchain_is_reused_without_taking_the_lock() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let pair = temp.path().join("pair");
    fs::create_dir(&pair).unwrap();
    support::artifact_tools(&pair);
    let (home, env) = toolchain_env(&temp, &[&radicle, &pair]);
    let mut report = Toolchain::default();
    let paths = toolchain::ensure(&env, &home, true, &mut report).unwrap();
    let names: Vec<_> = report
        .tools
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "git",
            "ssh-keygen",
            "rad",
            "radicle-node",
            "git-remote-rad",
            "rad-artifact",
            "rad-artifact-node"
        ]
    );
    for entry in &report.tools {
        assert_eq!(entry.outcome, ToolOutcome::Reused, "{}", entry.name);
        assert_eq!(entry.path.as_ref(), Some(&paths[&entry.name]));
    }
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(
        !lock_file(&home).exists(),
        "a run that changes nothing takes no lock"
    );
}

#[test]
fn supplied_manifest_accepts_and_reuses_a_newer_artifact_pair() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let pair = temp.path().join("pair-0.21.0");
    fs::create_dir(&pair).unwrap();
    support::artifact_tools_at(&pair, "0.21.0");
    let (home, env) = toolchain_env(&temp, &[&radicle, &pair]);
    let mut manifest = tools::manifest().unwrap();
    manifest.artifact_tools.accepted_versions = vec!["0.21.0".into()];

    let mut report = Toolchain::default();
    let paths = toolchain::ensure_with(&manifest, &env, &home, true, &mut report).unwrap();
    for name in tools::ARTIFACT_TOOLS {
        assert_eq!(entry(&report, name).outcome, ToolOutcome::Reused);
        assert_eq!(paths[name], fs::canonicalize(pair.join(name)).unwrap());
    }
    assert!(!lock_file(&home).exists());
}

#[test]
fn the_artifact_pair_is_installed_beside_a_reused_system_radicle() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let (home, env) = toolchain_env(&temp, &[&radicle]);
    let manifest = fake_manifest(&home);
    let mut report = Toolchain::default();
    let paths = toolchain::ensure_with(&manifest, &env, &home, true, &mut report).unwrap();
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        assert_eq!(entry(&report, name).outcome, ToolOutcome::Reused);
        assert_eq!(paths[name], fs::canonicalize(radicle.join(name)).unwrap());
    }
    let managed = fs::canonicalize(managed(&home)).unwrap();
    for name in tools::ARTIFACT_TOOLS {
        assert_eq!(entry(&report, name).outcome, ToolOutcome::Installed);
        assert!(
            paths[name].starts_with(&managed),
            "{}",
            paths[name].display()
        );
    }
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("rad-artifact is not on PATH")),
        "{:?}",
        report.warnings
    );
}

#[test]
fn an_older_rad_artifact_is_preserved_and_its_shadowing_reported() {
    let temp = TempDir::new().unwrap();
    let old = temp.path().join("old");
    fs::create_dir(&old).unwrap();
    support::artifact_tools_at(&old, "0.18.0");
    let radicle = radicle_bin(&temp);
    let (home, env) = toolchain_env(&temp, &[&old, &radicle]);
    let manifest = fake_manifest(&home);
    let before = fs::read(old.join("rad-artifact")).unwrap();
    let mut report = Toolchain::default();
    let paths = toolchain::ensure_with(&manifest, &env, &home, true, &mut report).unwrap();
    assert_eq!(
        entry(&report, "rad-artifact").outcome,
        ToolOutcome::Installed
    );
    assert!(paths["rad-artifact"].starts_with(fs::canonicalize(managed(&home)).unwrap()));
    assert_eq!(fs::read(old.join("rad-artifact")).unwrap(), before);
    let warning = report
        .warnings
        .iter()
        .find(|w| w.contains("rad artifact in your shell runs"))
        .expect("the shadowing copy is named");
    assert!(
        warning.contains(old.join("rad-artifact").to_str().unwrap()),
        "{warning}"
    );
    assert!(warning.contains("0.18.0"), "{warning}");
}

#[test]
fn no_install_blocks_missing_artifact_tools_with_recovery() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let (home, env) = toolchain_env(&temp, &[&radicle]);
    let manifest = fake_manifest(&home);
    let mut report = Toolchain::default();
    let error = toolchain::ensure_with(&manifest, &env, &home, false, &mut report).unwrap_err();
    assert_eq!(error.code, "missing-prerequisite");
    assert!(error.message.contains("rad-artifact"), "{}", error.message);
    assert!(error.message.contains("--no-install"), "{}", error.message);
    assert!(
        error.recovery.contains("weforge tools"),
        "{}",
        error.recovery
    );
    assert_eq!(entry(&report, "rad").outcome, ToolOutcome::Reused);
    for name in tools::ARTIFACT_TOOLS {
        assert_eq!(entry(&report, name).outcome, ToolOutcome::Blocked);
        assert_eq!(entry(&report, name).path, None);
    }
    assert!(!home.join(".local/share/weforge").exists());
    assert!(!lock_file(&home).exists());
}

#[test]
fn a_second_run_installs_nothing() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let (home, env) = toolchain_env(&temp, &[&radicle]);
    let manifest = fake_manifest(&home);
    toolchain::ensure_with(&manifest, &env, &home, true, &mut Toolchain::default()).unwrap();
    let inode = fs::metadata(managed(&home)).unwrap().ino();
    let mut report = Toolchain::default();
    toolchain::ensure_with(&manifest, &env, &home, true, &mut report).unwrap();
    assert!(
        report
            .tools
            .iter()
            .all(|entry| entry.outcome == ToolOutcome::Reused)
    );
    assert_eq!(fs::metadata(managed(&home)).unwrap().ino(), inode);
}

#[test]
fn concurrent_runs_serialize_on_the_toolchain_lock() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let (home, env) = toolchain_env(&temp, &[&radicle]);
    let manifest = fake_manifest(&home);
    let held = state::toolchain_lock(&home, &env.processes, Duration::ZERO).unwrap();
    let worker = {
        let home = home.clone();
        std::thread::spawn(move || {
            let mut report = Toolchain::default();
            let result = toolchain::ensure_with(&manifest, &env, &home, true, &mut report);
            (result.map(|_| ()), report)
        })
    };
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !managed(&home).exists(),
        "the later run waits while the lock is held"
    );
    drop(held);
    let (result, report) = worker.join().unwrap();
    result.unwrap();
    assert_eq!(
        entry(&report, "rad-artifact").outcome,
        ToolOutcome::Installed
    );
    assert!(managed(&home).join("bin/rad-artifact").is_file());
}

#[test]
fn a_lock_held_past_the_wait_reports_busy_and_changes_nothing() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let (home, mut env) = toolchain_env(&temp, &[&radicle]);
    env.toolchain_wait = Duration::from_millis(200);
    let manifest = fake_manifest(&home);
    let _held = state::toolchain_lock(&home, &env.processes, Duration::ZERO).unwrap();
    let error = toolchain::ensure_with(&manifest, &env, &home, true, &mut Toolchain::default())
        .unwrap_err();
    assert_eq!(error.code, "busy");
    assert!(
        !home
            .join(".local/share/weforge/toolchains/radicle-artifact")
            .exists()
    );
}

#[test]
fn interrupted_staging_is_removed_under_the_lock() {
    let temp = TempDir::new().unwrap();
    let radicle = radicle_bin(&temp);
    let (home, env) = toolchain_env(&temp, &[&radicle]);
    let manifest = fake_manifest(&home);
    let staging = managed(&home)
        .parent()
        .unwrap()
        .join(format!(".{TARGET}.weforge-staging"));
    fs::create_dir_all(staging.join("bin")).unwrap();
    fs::write(staging.join("bin/rad-artifact"), b"partial").unwrap();
    let user_bin = home.join(".local/bin");
    fs::create_dir_all(&user_bin).unwrap();
    fs::write(user_bin.join("rad-artifact-node"), b"foreign").unwrap();

    let mut report = Toolchain::default();
    let paths = toolchain::ensure_with(&manifest, &env, &home, true, &mut report).unwrap();
    assert!(!staging.exists());
    assert!(managed(&home).join(".weforge-operation").is_file());
    assert_eq!(
        fs::read(user_bin.join("rad-artifact-node")).unwrap(),
        b"foreign"
    );
    assert!(paths["rad-artifact-node"].starts_with(fs::canonicalize(managed(&home)).unwrap()));
    assert!(
        report.warnings.iter().any(|w| {
            w.contains(user_bin.join("rad-artifact-node").to_str().unwrap())
                && w.contains("was not replaced")
        }),
        "{:?}",
        report.warnings
    );
}

#[test]
fn artifact_pair_is_discovered_only_as_an_accepted_same_directory_pair() {
    let temp = TempDir::new().unwrap();
    let old = temp.path().join("old");
    let split = temp.path().join("split");
    let split_node = temp.path().join("split-node");
    let pair = temp.path().join("pair");
    for directory in [&old, &split, &split_node, &pair] {
        fs::create_dir(directory).unwrap();
    }
    support::artifact_tools_at(&old, "0.18.0");
    support::artifact_tools(&split);
    fs::remove_file(split.join("rad-artifact-node")).unwrap();
    support::artifact_tools(&split_node);
    fs::remove_file(split_node.join("rad-artifact")).unwrap();
    support::artifact_tools(&pair);
    let accepted = vec!["0.20.0".to_owned()];

    let path = search_path(temp.path(), &[&old, &split, &split_node, &pair]);
    let found = tools::discover_artifact_on_path(&path, &accepted, &processes(temp.path(), &path))
        .unwrap()
        .expect("the accepted same-directory pair");
    for name in tools::ARTIFACT_TOOLS {
        assert_eq!(found[name], fs::canonicalize(pair.join(name)).unwrap());
    }

    let path = search_path(temp.path(), &[&old, &split, &split_node]);
    assert!(
        tools::discover_artifact_on_path(&path, &accepted, &processes(temp.path(), &path))
            .unwrap()
            .is_none(),
        "an old pair and a split pair are not reusable"
    );
}

#[test]
fn artifact_tools_publish_verified_executables_and_links_them() {
    let temp = TempDir::new().unwrap();
    let home = home(&temp);
    let manifest = fake_manifest(&home);

    let first = install(&home, &manifest).unwrap();
    assert_eq!(first.outcome, InstallOutcome::Installed);
    assert!(first.preserved.is_empty());
    let target = managed(&home);
    for name in tools::ARTIFACT_TOOLS {
        let binary = target.join("bin").join(name);
        assert_eq!(
            fs::metadata(&binary).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(first.paths[name], fs::canonicalize(&binary).unwrap());
        assert_eq!(
            fs::canonicalize(home.join(".local/bin").join(name)).unwrap(),
            first.paths[name]
        );
    }
    assert!(!home.join(".local/bin/rad-art").exists());
    let version = std::process::Command::new(&first.paths["rad-artifact"])
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        "radicle-artifact 0.20.0"
    );

    // Reuse checks the published binaries against the pins, not the cache.
    let inode = fs::metadata(&target).unwrap().ino();
    fs::remove_dir_all(home.join(".cache")).unwrap();
    let second = install(&home, &manifest).unwrap();
    assert_eq!(second.outcome, InstallOutcome::Reused);
    assert_eq!(second.paths, first.paths);
    assert_eq!(fs::metadata(&target).unwrap().ino(), inode);
}

#[test]
fn a_failed_download_leaves_nothing_executable_or_exposed() {
    let temp = TempDir::new().unwrap();
    let home = home(&temp);
    let manifest = fake_manifest(&home);
    let cached = home
        .join(".cache/weforge/downloads/radicle-artifact/0.20.0")
        .join(format!("rad-artifact_0.20.0_{TARGET}"));
    fs::write(&cached, b"tampered").unwrap();

    let error = install(&home, &manifest).unwrap_err();
    assert_eq!(error.code, "tool-failed", "{}", error.message);
    assert!(
        !cached.exists(),
        "a cached file that fails its pin is discarded"
    );
    assert!(!managed(&home).parent().unwrap().exists());
    assert!(!home.join(".local/bin").exists());
}

#[test]
fn managed_artifact_reuse_rejects_a_modified_binary() {
    let temp = TempDir::new().unwrap();
    let home = home(&temp);
    let manifest = fake_manifest(&home);
    install(&home, &manifest).unwrap();
    let binary = managed(&home).join("bin/rad-artifact-node");
    test_fixture::write_executable(&binary, "#!/bin/sh\necho modified\n");

    let error = install(&home, &manifest).unwrap_err();
    assert_eq!(error.code, "tool-verification-failed");
    assert!(
        error.message.contains("artifact tools"),
        "{}",
        error.message
    );
    assert_eq!(fs::read(&binary).unwrap(), b"#!/bin/sh\necho modified\n");

    fs::remove_file(managed(&home).join(".weforge-operation")).unwrap();
    let error = install(&home, &manifest).unwrap_err();
    assert_eq!(
        error.code, "state-conflict",
        "an unmarked target is not WeForge's"
    );
}

#[test]
fn artifact_exposure_preserves_a_foreign_command() {
    let temp = TempDir::new().unwrap();
    let home = home(&temp);
    let manifest = fake_manifest(&home);
    let user_bin = home.join(".local/bin");
    fs::create_dir_all(&user_bin).unwrap();
    fs::write(user_bin.join("rad-artifact"), b"foreign").unwrap();

    let installed = install(&home, &manifest).unwrap();
    assert_eq!(installed.preserved, vec![user_bin.join("rad-artifact")]);
    assert_eq!(fs::read(user_bin.join("rad-artifact")).unwrap(), b"foreign");
    assert_eq!(
        fs::canonicalize(user_bin.join("rad-artifact-node")).unwrap(),
        installed.paths["rad-artifact-node"]
    );
}

#[test]
fn remove_interrupted_staging_removes_only_dot_directories() {
    let temp = TempDir::new().unwrap();
    let home = home(&temp);
    let manifest = tools::manifest().unwrap();
    tools::remove_interrupted_staging(&home, &manifest).unwrap();

    let root = home.join(".local/share/weforge/toolchains");
    let radicle = root.join("radicle/1.10.3");
    let artifact = root.join("radicle-artifact/0.20.0");
    for versions in [&radicle, &artifact] {
        fs::create_dir_all(versions.join(format!(".{TARGET}.weforge-staging/bin"))).unwrap();
        fs::create_dir_all(versions.join(".weforge-layout-abc")).unwrap();
        fs::create_dir_all(versions.join(".backup")).unwrap();
        fs::create_dir_all(versions.join(".weforge-cache")).unwrap();
        fs::create_dir_all(versions.join(TARGET).join("bin")).unwrap();
        fs::write(versions.join(".stray-file"), b"kept").unwrap();
        std::os::unix::fs::symlink(temp.path(), versions.join(".dot-link")).unwrap();
    }
    fs::create_dir(radicle.join(format!(".{TARGET}.weforge-5f0c-legacy-setup"))).unwrap();

    tools::remove_interrupted_staging(&home, &manifest).unwrap();
    for versions in [&radicle, &artifact] {
        let names: BTreeSet<_> = fs::read_dir(versions)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(
            names,
            BTreeSet::from([
                ".backup".into(),
                ".dot-link".into(),
                ".stray-file".into(),
                ".weforge-cache".into(),
                TARGET.to_owned()
            ])
        );
    }
    assert!(
        temp.path().is_dir(),
        "a dot-named link's target is never followed"
    );
}

#[test]
fn composed_toolset_accepts_the_artifact_pair_and_rejects_half_a_pair() {
    let temp = TempDir::new().unwrap();
    let radicle = temp.path().join("radicle");
    let pair = temp.path().join("pair");
    let old = temp.path().join("old");
    support::radicle_tools(&radicle);
    fs::create_dir(&pair).unwrap();
    fs::create_dir(&old).unwrap();
    support::artifact_tools(&pair);
    support::artifact_tools_at(&old, "0.18.0");
    let path = search_path(temp.path(), &[&radicle]);
    let processes = processes(temp.path(), &path);
    let five = tools::discover_on_path(&path, &processes).unwrap().paths;
    assert_eq!(five.len(), 5);
    assert_eq!(
        tools::validate_composed(&five, &processes)
            .unwrap()
            .paths
            .len(),
        5
    );

    let with = |directory: &Path, names: &[&str]| {
        let mut paths = five.clone();
        for name in names {
            paths.insert((*name).to_owned(), directory.join(name));
        }
        paths
    };
    assert_eq!(
        tools::validate_composed(&with(&pair, &tools::ARTIFACT_TOOLS), &processes)
            .unwrap()
            .paths
            .len(),
        7
    );
    let half = tools::validate_composed(&with(&pair, &["rad-artifact"]), &processes).unwrap_err();
    assert_eq!(half.code, "missing-prerequisite");
    assert!(
        half.message.contains("rad-artifact-node"),
        "{}",
        half.message
    );
    let old =
        tools::validate_composed(&with(&old, &tools::ARTIFACT_TOOLS), &processes).unwrap_err();
    assert!(old.message.contains("0.18.0"), "{}", old.message);
}

#[test]
fn manifest_declares_both_components_for_every_target() {
    let manifest = tools::manifest().unwrap();
    let artifact_tools = manifest.artifact_tools;

    let radicle_targets: BTreeSet<_> = manifest
        .artifacts
        .iter()
        .map(|artifact| artifact.target.clone())
        .collect();
    let artifact_targets: BTreeSet<_> = artifact_tools
        .targets
        .iter()
        .map(|target| target.target.clone())
        .collect();
    assert_eq!(artifact_targets, radicle_targets);
    assert_eq!(artifact_targets.len(), 4);

    for target in &artifact_tools.targets {
        let names: BTreeSet<_> = target
            .binaries
            .iter()
            .map(|binary| binary.name.as_str())
            .collect();
        assert_eq!(
            names,
            BTreeSet::from(["rad-artifact", "rad-artifact-node"]),
            "target {} does not declare exactly the two artifact binaries",
            target.target
        );

        for binary in &target.binaries {
            let expected_url = format!(
                "https://files.radicle.dev/releases/radicle-artifact/0.20.0/{}_0.20.0_{}",
                binary.name, target.target
            );
            assert_eq!(binary.url, expected_url);

            assert_eq!(
                binary.sha256.len(),
                64,
                "sha256 for {} {} is not 64 characters",
                target.target,
                binary.name
            );
            assert!(
                binary
                    .sha256
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "sha256 for {} {} is not lowercase hex",
                target.target,
                binary.name
            );

            assert!(
                binary.cid.starts_with("bafkr4i"),
                "cid for {} {} does not start with bafkr4i",
                target.target,
                binary.name
            );
            assert_eq!(
                binary.cid.len(),
                59,
                "cid for {} {} is not 59 characters",
                target.target,
                binary.name
            );
        }
    }

    assert_eq!(artifact_tools.accepted_versions, vec!["0.20.0".to_string()]);
    assert_eq!(
        artifact_tools.source.delegate,
        "did:key:z6MktwkohCx8aHZ1QCjVZUiLmX92oPZFxRiFZkbq32Tk5Tkm"
    );
    assert_eq!(
        artifact_tools.source.release,
        "b49aa41f1a11ad53f47245dd946cb4a48828ee5e"
    );
    assert!(!artifact_tools.source.sources.is_empty());

    // A transposed table would still pass the generic checks above; pin one
    // literal binary so a swapped SHA-256/CID pair is caught.
    let linux_target = artifact_tools
        .targets
        .iter()
        .find(|target| target.target == "x86_64-unknown-linux-musl")
        .expect("x86_64-unknown-linux-musl target present");
    let rad_artifact = linux_target
        .binaries
        .iter()
        .find(|binary| binary.name == "rad-artifact")
        .expect("rad-artifact binary present");
    assert_eq!(
        rad_artifact.sha256,
        "46c4556a06046328a8bd3a1b2b145a031a243b1a4ced1676e944a01c25893b00"
    );
    assert_eq!(
        rad_artifact.cid,
        "bafkr4ic6qhlwp6uwav2djstqkyxogigmxmyq3fgehfciicw7etkzighy5u"
    );
}
