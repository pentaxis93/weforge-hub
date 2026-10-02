#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use weforge::radicle as native;
use weforge::setup::run;
use weforge::{
    node::{self, ServiceAdapter, StartupService, StartupState},
    platform::{self, Architecture, Facts, Platform},
    tools::{self, InstallOutcome},
};

#[test]
fn service_files_are_byte_identical() {
    let home = Path::new("/home/alice");
    let exe = Path::new("/usr/bin/weforge");
    let profile = Path::new("/home/alice/.radicle");
    let systemd = StartupService::systemd(home, exe, profile).unwrap();
    assert_eq!(systemd.name, "weforge-node-0476314e94b433d4");
    assert_eq!(
        String::from_utf8(systemd.bytes).unwrap(),
        "[Unit]\nDescription=WeForge Radicle node (/home/alice/.radicle)\n\n[Service]\nType=simple\nExecStart=/usr/bin/weforge node-runner --profile /home/alice/.radicle\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n"
    );
    let launchd = StartupService::launchd(home, exe, profile).unwrap();
    assert_eq!(
        String::from_utf8(launchd.bytes).unwrap(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>dev.weforge.node.0476314e94b433d4</string>\n<key>ProgramArguments</key><array><string>/usr/bin/weforge</string><string>node-runner</string><string>--profile</string><string>/home/alice/.radicle</string></array>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n<key>ThrottleInterval</key><integer>5</integer>\n</dict></plist>\n"
    );
}

#[test]
fn pinned_manifest_drives_target_and_trust_verification() {
    let manifest = tools::manifest().unwrap();
    assert_eq!(manifest.version, "1.10.3");
    assert_eq!(manifest.commit, "7e1cb406bb935c3de008d2171e8961f57b4336ea");
    assert_eq!(manifest.signers.len(), 3);
    assert!(manifest.signers.iter().any(|signer| {
        signer.fingerprint == "SHA256:xX6bpr+AeF5G0wIvU8nLisgYRM6XjQVNJs3hkMGt+T0"
            && signer
                .key
                .ends_with("IFhK7CqgIIbSthoNn8ea32krOnMzC807Z+PpBkR2YOVj")
            && signer.sources.len() == 2
    }));
    let linux = manifest
        .artifacts
        .iter()
        .find(|artifact| artifact.target == "x86_64-unknown-linux-musl")
        .unwrap();
    assert_eq!(
        linux.sha256,
        "3d78e3ffc17f9e6eca7fcd3acc439f2252060532eb457cf17f2747fed4cc6751"
    );
    assert!(linux.url.contains("/releases/1.10.3/"));
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn create_native_profile(
    path: &Path,
    alias: &str,
    passphrase: Option<&str>,
) -> native::ProfileInfo {
    support::create_profile(path, alias, passphrase)
}

#[test]
fn detects_supported_linux_macos_and_wsl2_targets() {
    let linux = platform::detect(&Facts {
        os: "linux".into(),
        arch: "x86_64".into(),
        os_release: "ID=ubuntu\nVERSION_ID=\"22.04\"\n".into(),
        proc_version: "Linux version 5.15.0".into(),
        wsl_version: None,
        filesystem: "ext4".into(),
        systemd_version: Some("systemd 249".into()),
    })
    .unwrap();
    assert_eq!(linux.platform, Platform::LinuxApt);
    assert_eq!(linux.architecture, Architecture::X86_64);
    assert_eq!(linux.target, "x86_64-unknown-linux-musl");

    let mac = platform::detect(&Facts {
        os: "macos".into(),
        arch: "aarch64".into(),
        os_release: "13.0".into(),
        proc_version: String::new(),
        wsl_version: None,
        filesystem: "apfs".into(),
        systemd_version: None,
    })
    .unwrap();
    assert_eq!(mac.platform, Platform::MacOs);
    assert_eq!(mac.target, "aarch64-apple-darwin");

    let wsl = platform::detect(&Facts {
        os: "linux".into(),
        arch: "aarch64".into(),
        os_release: "ID=debian\nVERSION_ID=\"12\"\n".into(),
        proc_version: "Linux 5.15.90.1-microsoft-standard-WSL2".into(),
        wsl_version: Some("0.67.6".into()),
        filesystem: "ext4".into(),
        systemd_version: Some("systemd 252".into()),
    })
    .unwrap();
    assert_eq!(wsl.platform, Platform::Wsl2);
    assert_eq!(wsl.target, "aarch64-unknown-linux-musl");
}

#[test]
fn prerequisite_install_commands_are_direct_and_noninteractive_in_automation() {
    let apt = platform::prerequisite_command(Platform::LinuxApt, false, true).unwrap();
    assert_eq!(apt.program, "sudo");
    assert_eq!(
        apt.args,
        ["-n", "apt-get", "install", "-y", "git", "openssh-client"]
    );
    let root = platform::prerequisite_command(Platform::Wsl2, true, true).unwrap();
    assert_eq!(root.program, "apt-get");
    assert_eq!(root.args, ["install", "-y", "git", "openssh-client"]);
    let mac = platform::prerequisite_command(Platform::MacOs, false, true).unwrap_err();
    assert_eq!(mac.code, "missing_prerequisite");
    assert!(mac.message.contains("xcode-select --install"));
}

#[test]
fn rejects_wsl1_drvfs_and_unsupported_architecture() {
    let base = Facts {
        os: "linux".into(),
        arch: "x86_64".into(),
        os_release: "ID=ubuntu\nVERSION_ID=\"22.04\"\n".into(),
        proc_version: "Microsoft WSL".into(),
        wsl_version: Some("0.67.6".into()),
        filesystem: "ext4".into(),
        systemd_version: Some("systemd 249".into()),
    };
    assert_eq!(
        platform::detect(&base).unwrap_err().code,
        "unsupported_environment"
    );
    let mut drvfs = base.clone();
    drvfs.proc_version = "microsoft-standard-WSL2".into();
    drvfs.filesystem = "9p".into();
    assert!(
        platform::detect(&drvfs)
            .unwrap_err()
            .message
            .contains("Linux home")
    );
    let mut arch = base;
    arch.proc_version = "Linux 6.0".into();
    arch.arch = "riscv64".into();
    assert_eq!(
        platform::detect(&arch).unwrap_err().code,
        "unsupported_environment"
    );
    let old_kernel = Facts {
        os: "linux".into(),
        arch: "x86_64".into(),
        os_release: "ID=ubuntu\nVERSION_ID=\"22.04\"\n".into(),
        proc_version: "Linux version 5.4.0".into(),
        wsl_version: None,
        filesystem: "ext4".into(),
        systemd_version: Some("systemd 249".into()),
    };
    assert_eq!(
        platform::detect(&old_kernel).unwrap_err().code,
        "unsupported_environment"
    );
}

#[test]
fn wsl_requires_observed_version_distribution_systemd_and_filesystem_floors() {
    let supported = Facts {
        os: "linux".into(),
        arch: "x86_64".into(),
        os_release: "ID=ubuntu\nVERSION_ID=\"22.04\"\n".into(),
        proc_version: "Linux 5.15.90.1-microsoft-standard-WSL2".into(),
        wsl_version: Some("0.67.6".into()),
        filesystem: "ext4".into(),
        systemd_version: Some("systemd 249".into()),
    };
    assert_eq!(
        platform::detect(&supported).unwrap().platform,
        Platform::Wsl2
    );

    let mut missing_version = supported.clone();
    missing_version.wsl_version = None;
    let error = platform::detect(&missing_version).unwrap_err();
    assert_eq!(error.code, "unverified_environment");
    assert!(error.message.contains("wsl.exe --version"));

    let mut old_version = supported.clone();
    old_version.wsl_version = Some("0.67.5".into());
    assert_eq!(
        platform::detect(&old_version).unwrap_err().code,
        "unsupported_environment"
    );

    let mut unknown_distribution = supported.clone();
    unknown_distribution.os_release.clear();
    assert_eq!(
        platform::detect(&unknown_distribution).unwrap_err().code,
        "unverified_environment"
    );

    let mut old_distribution = supported.clone();
    old_distribution.os_release = "ID=ubuntu\nVERSION_ID=\"20.04\"\n".into();
    assert_eq!(
        platform::detect(&old_distribution).unwrap_err().code,
        "unsupported_environment"
    );

    let mut unknown_filesystem = supported.clone();
    unknown_filesystem.filesystem.clear();
    assert_eq!(
        platform::detect(&unknown_filesystem).unwrap_err().code,
        "unverified_environment"
    );

    let mut unknown_systemd = supported;
    unknown_systemd.systemd_version = None;
    assert_eq!(
        platform::detect(&unknown_systemd).unwrap_err().code,
        "unverified_environment"
    );
}

#[test]
fn discovers_only_a_complete_compatible_toolset() {
    let temp = TempDir::new().unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    executable(&bin.join("git"), "echo 'git version 2.55.0'");
    executable(&bin.join("ssh-keygen"), "echo 'ssh-keygen 9.9'");
    executable(
        &bin.join("rad"),
        r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.weforge-test-node-running"; exit $?; fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.weforge-test-node-running"; exit 0; fi
exit 1"#,
    );
    executable(&bin.join("radicle-node"), "echo 'radicle-node 1.10.3'");
    executable(&bin.join("git-remote-rad"), "echo 'git-remote-rad 1.10.3'");
    let found = tools::discover(&bin).unwrap();
    assert_eq!(found.version, "1.10.3");
    assert_eq!(found.paths.len(), 5);
    assert!(found.paths.values().all(|path| path.is_absolute()));

    fs::remove_file(bin.join("radicle-node")).unwrap();
    let error = tools::discover(&bin).unwrap_err();
    assert_eq!(error.code, "missing_prerequisite", "{}", error.message);
    assert!(error.message.contains("radicle-node"));
}

#[test]
fn discovery_reports_every_missing_or_incompatible_component() {
    let temp = TempDir::new().unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    executable(&bin.join("git"), "echo 'git version 2.20.0'");
    fs::write(bin.join("ssh-keygen"), b"not executable").unwrap();
    executable(&bin.join("rad"), "echo 'rad 1.10.3'");

    let error = tools::discover(&bin).unwrap_err();
    assert_eq!(error.code, "missing_prerequisite");
    for component in ["git", "ssh-keygen", "radicle-node", "git-remote-rad"] {
        assert!(
            error.message.contains(component),
            "missing {component} from aggregate diagnostic: {}",
            error.message
        );
    }
}

fn make_bundle(path: &Path, unsafe_name: Option<&str>) {
    let file = fs::File::create(path).unwrap();
    let encoder = xz2::write::XzEncoder::new(file, 6);
    let mut archive = tar::Builder::new(encoder);
    for name in ["bin/rad", "bin/radicle-node", "bin/git-remote-rad"] {
        let mut header = tar::Header::new_gnu();
        let body = b"#!/bin/sh\nexit 0\n";
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive.append_data(&mut header, name, &body[..]).unwrap();
    }
    if let Some(name) = unsafe_name {
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        let bytes = header.as_mut_bytes();
        bytes[..100].fill(0);
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        archive.append(&header, &b"x"[..]).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap();
}

fn signing_key(temp: &TempDir, name: &str) -> (PathBuf, String) {
    let key = temp.path().join(name);
    let status = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(status.success());
    let public = fs::read_to_string(key.with_extension("pub")).unwrap();
    (key, public.trim().to_owned())
}

fn sign(key: &Path, archive: &Path) -> PathBuf {
    let status = std::process::Command::new("ssh-keygen")
        .args(["-Y", "sign", "-f"])
        .arg(key)
        .args(["-n", "file"])
        .arg(archive)
        .status()
        .unwrap();
    assert!(status.success());
    archive.with_extension("xz.sig")
}

#[test]
fn signature_verification_rejects_modified_archive_and_unpinned_signer() {
    let temp = TempDir::new().unwrap();
    let archive = temp.path().join("bundle.tar.xz");
    make_bundle(&archive, None);
    let (trusted, trusted_public) = signing_key(&temp, "trusted");
    let (_, foreign_public) = signing_key(&temp, "foreign");
    let signature = sign(&trusted, &archive);
    let verifier = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join("ssh-keygen"))
        .find(|candidate| candidate.is_file())
        .and_then(|candidate| fs::canonicalize(candidate).ok())
        .unwrap();
    let processes = weforge::process::Processes::new(temp.path());

    tools::verify_signature_with(
        &archive,
        &signature,
        std::slice::from_ref(&trusted_public),
        &verifier,
        &processes,
    )
    .unwrap();
    let error = tools::verify_signature_with(
        &archive,
        &signature,
        std::slice::from_ref(&trusted_public),
        Path::new("/bin/false"),
        &processes,
    )
    .unwrap_err();
    assert_eq!(error.code, "tool_verification_failed");
    let error = tools::verify_signature_with(
        &archive,
        &signature,
        &[foreign_public],
        &verifier,
        &processes,
    )
    .unwrap_err();
    assert_eq!(error.code, "tool_verification_failed");

    fs::OpenOptions::new()
        .append(true)
        .open(&archive)
        .unwrap()
        .write_all(b"modified")
        .unwrap();
    let error = tools::verify_signature_with(
        &archive,
        &signature,
        &[trusted_public],
        &verifier,
        &processes,
    )
    .unwrap_err();
    assert_eq!(error.code, "tool_verification_failed");
}

#[test]
fn downloads_use_five_minute_attempts_and_honor_preexisting_cancellation() {
    assert_eq!(
        tools::DownloadPolicy::default().attempt_timeout,
        std::time::Duration::from_secs(300)
    );
    let temp = TempDir::new().unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    processes.cancelled.store(
        usize::try_from(signal_hook::consts::SIGTERM).unwrap(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let error = tools::fetch_with_policy(
        "https://127.0.0.1:9/not-contacted",
        &temp.path().join("download"),
        1024,
        tools::DownloadPolicy::default(),
        &processes,
    )
    .unwrap_err();
    assert_eq!(error.code, "interrupted");
    assert!(!temp.path().join("download").exists());
}

#[test]
fn native_authentication_uses_absolute_rad_and_explicit_empty_stdin() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("auth-called");
    let empty = temp.path().join("empty-passphrase");
    let rad = temp.path().join("rad");
    executable(
        &rad,
        &format!(
            r#"test "$1" = auth || exit 10
test "$2" = --stdin || exit 11
test "$3" = --alias || exit 12
test "$4" = alice || exit 13
IFS= read -r phrase || exit 14
: > '{}'
test -z "$phrase" && : > '{}'
exit 17"#,
            marker.display(),
            empty.display()
        ),
    );
    let processes = weforge::process::Processes::new(temp.path());
    let error = native::authenticate_new(
        &processes,
        &rad,
        &temp.path().join("profile"),
        "alice",
        None,
    )
    .unwrap_err();
    assert_eq!(error.code, "credential_required");
    assert!(marker.is_file());
    assert!(empty.is_file());
}

use std::io::Write as _;

#[test]
fn installation_rejects_traversal_and_never_replaces_partial_target() {
    let temp = TempDir::new().unwrap();
    let unsafe_archive = temp.path().join("unsafe.tar.xz");
    make_bundle(&unsafe_archive, Some("../escape"));
    let target = temp.path().join("toolchain");
    let error = tools::install_archive(&unsafe_archive, &target).unwrap_err();
    assert_eq!(error.code, "tool_verification_failed");
    assert!(!temp.path().join("escape").exists());

    fs::create_dir(&target).unwrap();
    fs::write(target.join("partial"), b"preserve").unwrap();
    let safe_archive = temp.path().join("safe.tar.xz");
    make_bundle(&safe_archive, None);
    let error = tools::install_archive(&safe_archive, &target).unwrap_err();
    assert_eq!(error.code, "state_conflict");
    assert_eq!(fs::read(target.join("partial")).unwrap(), b"preserve");
}

#[test]
fn completed_install_is_reused_without_replacement() {
    let temp = TempDir::new().unwrap();
    let archive = temp.path().join("safe.tar.xz");
    make_bundle(&archive, None);
    let target = temp.path().join("toolchain");
    assert_eq!(
        tools::install_archive(&archive, &target).unwrap(),
        InstallOutcome::Installed
    );
    let inode = fs::metadata(&target).unwrap().ino();
    assert_eq!(
        tools::install_archive(&archive, &target).unwrap(),
        InstallOutcome::Reused
    );
    assert_eq!(fs::metadata(&target).unwrap().ino(), inode);
}

#[test]
fn managed_reuse_rejects_modified_content_and_modes() {
    let temp = TempDir::new().unwrap();
    let archive = temp.path().join("safe.tar.xz");
    make_bundle(&archive, None);
    let target = temp.path().join("toolchain");
    tools::install_archive(&archive, &target).unwrap();

    fs::write(target.join("bin/rad"), b"modified executable").unwrap();
    let error = tools::install_archive(&archive, &target).unwrap_err();
    assert_eq!(error.code, "tool_verification_failed");
    assert_eq!(
        fs::read(target.join("bin/rad")).unwrap(),
        b"modified executable"
    );

    fs::remove_dir_all(&target).unwrap();
    tools::install_archive(&archive, &target).unwrap();
    fs::set_permissions(
        target.join("bin/radicle-node"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let error = tools::install_archive(&archive, &target).unwrap_err();
    assert_eq!(error.code, "tool_verification_failed");
}

#[test]
fn path_exposure_is_non_overwriting_and_duplicate_free() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("toolchain");
    fs::create_dir_all(root.join("bin")).unwrap();
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        executable(&root.join("bin").join(name), "exit 0");
    }
    let user_bin = temp.path().join("home/.local/bin");
    tools::expose(&root, &user_bin).unwrap();
    tools::expose(&root, &user_bin).unwrap();
    assert_eq!(
        fs::read_link(user_bin.join("rad")).unwrap(),
        root.join("bin/rad")
    );
    fs::remove_file(user_bin.join("radicle-node")).unwrap();
    fs::write(user_bin.join("radicle-node"), b"foreign").unwrap();
    let error = tools::expose(&root, &user_bin).unwrap_err();
    assert_eq!(error.code, "state_conflict");
    assert_eq!(fs::read(user_bin.join("radicle-node")).unwrap(), b"foreign");
}

use std::os::unix::fs::MetadataExt as _;

#[derive(Default)]
struct FakeServices {
    files: BTreeMap<PathBuf, Vec<u8>>,
    available: bool,
    activated: Vec<String>,
    compatible: Option<StartupService>,
    active: bool,
    activation_sets_active: bool,
}

impl ServiceAdapter for FakeServices {
    fn available(&mut self, _platform: Platform) -> Result<bool, weforge::report::Error> {
        Ok(self.available)
    }

    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>, weforge::report::Error> {
        Ok(self.files.get(path).cloned())
    }

    fn find_compatible(
        &mut self,
        _platform: Platform,
        _registration: &StartupService,
    ) -> Result<Option<StartupService>, weforge::report::Error> {
        Ok(self.compatible.clone())
    }

    fn install(&mut self, path: &Path, bytes: &[u8]) -> Result<(), weforge::report::Error> {
        self.files.insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    fn activate(
        &mut self,
        _platform: Platform,
        name: &str,
        _path: &Path,
    ) -> Result<(), weforge::report::Error> {
        self.activated.push(name.to_owned());
        if self.activation_sets_active {
            self.active = true;
        }
        Ok(())
    }

    fn active(&mut self, _platform: Platform, _name: &str) -> Result<bool, weforge::report::Error> {
        Ok(self.active)
    }
}

#[test]
fn startup_registration_reuses_owned_bytes_and_rejects_foreign_service() {
    let temp = TempDir::new().unwrap();
    let registration = StartupService::systemd(
        temp.path(),
        Path::new("/opt/we forge/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    assert!(String::from_utf8_lossy(&registration.bytes).contains("\\x20"));
    let mut services = FakeServices {
        available: true,
        activation_sets_active: true,
        ..Default::default()
    };
    assert_eq!(
        node::ensure_startup(&mut services, Platform::LinuxApt, &registration).unwrap(),
        StartupState::Installed
    );
    assert_eq!(
        node::ensure_startup(&mut services, Platform::LinuxApt, &registration).unwrap(),
        StartupState::Reused
    );
    services
        .files
        .insert(registration.path.clone(), b"foreign".to_vec());
    let error = node::ensure_startup(&mut services, Platform::LinuxApt, &registration).unwrap_err();
    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("--no-startup"));
}

#[test]
fn startup_reuses_compatible_registration_and_requires_activation_readback() {
    let temp = TempDir::new().unwrap();
    let expected = StartupService::systemd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    let mut compatible = expected.clone();
    compatible.name = "existing-radicle-node".into();
    compatible.path = temp.path().join("existing-radicle-node.service");

    let mut services = FakeServices {
        available: true,
        compatible: Some(compatible.clone()),
        activation_sets_active: true,
        ..Default::default()
    };
    assert_eq!(
        node::ensure_startup(&mut services, Platform::LinuxApt, &expected).unwrap(),
        StartupState::Reused
    );
    assert!(!services.files.contains_key(&expected.path));
    assert_eq!(services.activated, [compatible.name]);

    let mut no_readback = FakeServices {
        available: true,
        ..Default::default()
    };
    let error = node::ensure_startup(&mut no_readback, Platform::LinuxApt, &expected).unwrap_err();
    assert_eq!(error.code, "startup_unavailable");
}

#[test]
fn compatible_registration_requires_structural_command_ownership() {
    let temp = TempDir::new().unwrap();
    let systemd = StartupService::systemd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    fs::create_dir_all(systemd.path.parent().unwrap()).unwrap();
    fs::write(
        systemd.path.parent().unwrap().join("foreign.service"),
        b"[Unit]\nDescription=ExecStart=/usr/bin/weforge node-runner --profile /home/alice/.radicle\n\n[Service]\nExecStart=/usr/bin/foreign\n",
    )
    .unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    let mut services = node::NativeServices {
        processes: &processes,
    };
    assert!(
        services
            .find_compatible(Platform::LinuxApt, &systemd)
            .unwrap()
            .is_none()
    );
    fs::remove_file(systemd.path.parent().unwrap().join("foreign.service")).unwrap();
    let owned_systemd = systemd.path.parent().unwrap().join("owned.service");
    fs::write(&owned_systemd, &systemd.bytes).unwrap();
    let compatible = services
        .find_compatible(Platform::LinuxApt, &systemd)
        .unwrap()
        .unwrap();
    assert_eq!(compatible.name, "owned");
    assert_eq!(compatible.path, owned_systemd);

    let launchd = StartupService::launchd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/Users/alice/.radicle"),
    )
    .unwrap();
    fs::create_dir_all(launchd.path.parent().unwrap()).unwrap();
    fs::write(
        launchd.path.parent().unwrap().join("foreign.plist"),
        br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>foreign.agent</string>
<!-- <key>ProgramArguments</key><array><string>/usr/bin/weforge</string><string>node-runner</string><string>--profile</string><string>/Users/alice/.radicle</string></array> -->
<key>ProgramArguments</key><array><string>/usr/bin/foreign</string></array>
</dict></plist>
"#,
    )
    .unwrap();
    assert!(
        services
            .find_compatible(Platform::MacOs, &launchd)
            .unwrap()
            .is_none()
    );
    fs::remove_file(launchd.path.parent().unwrap().join("foreign.plist")).unwrap();
    let owned_launchd = launchd.path.parent().unwrap().join("owned.plist");
    fs::write(&owned_launchd, &launchd.bytes).unwrap();
    let compatible = services
        .find_compatible(Platform::MacOs, &launchd)
        .unwrap()
        .unwrap();
    assert_eq!(compatible.name, launchd.name);
    assert_eq!(compatible.path, owned_launchd);
}

#[test]
fn compatible_launchd_registration_rejects_program_override() {
    let temp = TempDir::new().unwrap();
    let expected = StartupService::launchd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/Users/alice/.radicle"),
    )
    .unwrap();
    fs::create_dir_all(expected.path.parent().unwrap()).unwrap();
    let path = expected.path.parent().unwrap().join("foreign.plist");
    let contents = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>foreign.agent</string>
<key>Program</key><string>/usr/bin/foreign</string>
<key>ProgramArguments</key><array><string>/usr/bin/weforge</string><string>node-runner</string><string>--profile</string><string>/Users/alice/.radicle</string></array>
</dict></plist>
"#;
    fs::write(&path, contents).unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    let mut services = node::NativeServices {
        processes: &processes,
    };

    let error = services
        .find_compatible(Platform::MacOs, &expected)
        .unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("--no-startup"));
    assert!(error.message.contains("external management"));
    assert_eq!(fs::read(path).unwrap(), contents);
}

#[test]
fn compatible_launchd_registration_rejects_ambiguous_program() {
    let temp = TempDir::new().unwrap();
    let expected = StartupService::launchd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/Users/alice/.radicle"),
    )
    .unwrap();
    fs::create_dir_all(expected.path.parent().unwrap()).unwrap();
    let path = expected.path.parent().unwrap().join("ambiguous.plist");
    let contents = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>ambiguous.agent</string>
<key>Program</key><string>/usr/bin/weforge</string>
<key>Program</key><string>/usr/bin/weforge</string>
<key>ProgramArguments</key><array><string>/usr/bin/weforge</string><string>node-runner</string><string>--profile</string><string>/Users/alice/.radicle</string></array>
</dict></plist>
"#;
    fs::write(&path, contents).unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    let mut services = node::NativeServices {
        processes: &processes,
    };

    let error = services
        .find_compatible(Platform::MacOs, &expected)
        .unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("--no-startup"));
    assert_eq!(fs::read(path).unwrap(), contents);
}

#[test]
fn compatible_systemd_registration_rejects_exec_start_drop_in() {
    let temp = TempDir::new().unwrap();
    let expected = StartupService::systemd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    let parent = expected.path.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    let path = parent.join("owned.service");
    fs::write(&path, &expected.bytes).unwrap();
    let drop_in = parent.join("owned.service.d/override.conf");
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    let override_contents = b"[Service]\nExecStart=\nExecStart=/usr/bin/foreign\n";
    fs::write(&drop_in, override_contents).unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    let mut services = node::NativeServices {
        processes: &processes,
    };

    let error = services
        .find_compatible(Platform::LinuxApt, &expected)
        .unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("--no-startup"));
    assert!(error.message.contains("external management"));
    assert_eq!(fs::read(path).unwrap(), expected.bytes);
    assert_eq!(fs::read(drop_in).unwrap(), override_contents);
}

#[test]
fn compatible_systemd_registration_rejects_search_path_drop_in() {
    let temp = TempDir::new().unwrap();
    let expected = StartupService::systemd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    let parent = expected.path.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    let path = parent.join("owned.service");
    fs::write(&path, &expected.bytes).unwrap();
    let drop_in = temp
        .path()
        .join(".local/share/systemd/user/owned.service.d/override.conf");
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    fs::write(
        &drop_in,
        b"[Service]\nExecStart=\nExecStart=/usr/bin/foreign\n",
    )
    .unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    let mut services = node::NativeServices {
        processes: &processes,
    };

    let error = services
        .find_compatible(Platform::LinuxApt, &expected)
        .unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("--no-startup"));
    assert!(path.is_file());
    assert!(drop_in.is_file());
}

#[test]
fn compatible_systemd_registration_rejects_execution_root_override() {
    let temp = TempDir::new().unwrap();
    let expected = StartupService::systemd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    let parent = expected.path.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    let path = parent.join("owned.service");
    let contents = String::from_utf8(expected.bytes.clone()).unwrap().replace(
        "[Service]\n",
        "[Service]\nRootDirectory=/tmp/foreign-root\n",
    );
    fs::write(&path, &contents).unwrap();
    let processes = weforge::process::Processes::new(temp.path());
    let mut services = node::NativeServices {
        processes: &processes,
    };

    let error = services
        .find_compatible(Platform::LinuxApt, &expected)
        .unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("--no-startup"));
    assert!(error.message.contains("external management"));
    assert_eq!(fs::read_to_string(path).unwrap(), contents);
}

#[test]
fn launch_agent_escapes_paths_and_never_contains_credentials() {
    let temp = TempDir::new().unwrap();
    let registration = StartupService::launchd(
        temp.path(),
        Path::new("/Applications/WeForge & Co/weforge"),
        Path::new("/Users/alice/Radicle & Work"),
    )
    .unwrap();
    let plist = String::from_utf8(registration.bytes).unwrap();
    assert!(plist.contains("WeForge &amp; Co"));
    assert!(plist.contains("Radicle &amp; Work"));
    assert!(!plist.contains("RAD_PASSPHRASE"));
    assert!(
        registration
            .path
            .starts_with(temp.path().join("Library/LaunchAgents"))
    );
}

#[test]
fn unavailable_user_manager_is_actionable_and_does_not_install() {
    let temp = TempDir::new().unwrap();
    let registration = StartupService::systemd(
        temp.path(),
        Path::new("/usr/bin/weforge"),
        Path::new("/home/alice/.radicle"),
    )
    .unwrap();
    let mut services = FakeServices::default();
    let error = node::ensure_startup(&mut services, Platform::LinuxApt, &registration).unwrap_err();
    assert_eq!(error.code, "startup_unavailable");
    assert!(services.files.is_empty());
}

#[test]
fn node_decisions_reuse_health_reject_foreign_and_wait_for_locked_signer() {
    assert_eq!(
        node::decide_node(node::NodeState::Healthy, native::SignerState::Active, false).unwrap(),
        node::NodeAction::Reuse
    );
    assert_eq!(
        node::decide_node(node::NodeState::Stopped, native::SignerState::Active, false).unwrap(),
        node::NodeAction::Start
    );
    assert_eq!(
        node::decide_node(node::NodeState::Stopped, native::SignerState::Locked, false).unwrap(),
        node::NodeAction::WaitForUnlock
    );
    assert_eq!(
        node::decide_node(node::NodeState::Foreign, native::SignerState::Active, false)
            .unwrap_err()
            .code,
        "state_conflict"
    );
    assert_eq!(
        node::decide_node(node::NodeState::Stopped, native::SignerState::Active, true)
            .unwrap_err()
            .code,
        "missing_prerequisite"
    );
}

#[test]
fn node_probe_requires_exact_nonempty_nid() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("profile");
    fs::create_dir(&profile).unwrap();
    let rad = temp.path().join("rad");
    let processes = weforge::process::Processes::new(temp.path());

    executable(&rad, "exit 0");
    assert_eq!(
        node::probe(&processes, &rad, &profile, "did:key:z6MkExpected").unwrap(),
        node::NodeState::Stopped
    );

    executable(&rad, "echo 'prefix-z6MkExpected-suffix'");
    assert_eq!(
        node::probe(&processes, &rad, &profile, "did:key:z6MkExpected").unwrap(),
        node::NodeState::Foreign
    );
}

#[test]
fn launchd_activation_is_idempotent_when_agent_is_already_loaded() {
    let temp = TempDir::new().unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let loaded = temp.path().join("loaded");
    executable(
        &bin.join("launchctl"),
        &format!(
            r#"case "$1" in
  print) if [ "$2" = "gui/{}" ]; then exit 0; fi; test -f '{}';;
  bootstrap) test ! -f '{}' || exit 17; : > '{}';;
  kickstart) test -f '{}';;
  *) exit 2;;
esac"#,
            rustix::process::geteuid().as_raw(),
            loaded.display(),
            loaded.display(),
            loaded.display(),
            loaded.display()
        ),
    );
    let mut processes = weforge::process::Processes::new(temp.path());
    processes
        .variables
        .insert("PATH".into(), bin.into_os_string());
    let registration = StartupService::launchd(
        temp.path(),
        Path::new("/opt/weforge/bin/weforge"),
        Path::new("/Users/alice/.radicle"),
    )
    .unwrap();
    let mut services = node::NativeServices {
        processes: &processes,
    };
    services
        .activate(Platform::MacOs, &registration.name, &registration.path)
        .unwrap();
    services
        .activate(Platform::MacOs, &registration.name, &registration.path)
        .unwrap();
}

#[test]
fn enabled_but_inactive_systemd_unit_is_not_active() {
    let temp = TempDir::new().unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("systemctl"),
        r#"case "$*" in
  *is-enabled*) exit 0;;
  *is-active*) exit 1;;
  *) exit 2;;
esac"#,
    );
    let mut processes = weforge::process::Processes::new(temp.path());
    processes
        .variables
        .insert("PATH".into(), bin.into_os_string());
    let mut services = node::NativeServices {
        processes: &processes,
    };
    assert!(
        !services
            .active(Platform::LinuxApt, "weforge-node-test")
            .unwrap()
    );
}

fn complete_tool_path(temp: &TempDir) -> std::ffi::OsString {
    let bin = temp.path().join("complete-tools");
    fs::create_dir(&bin).unwrap();
    executable(&bin.join("rad"), &support::rad_fixture_script());
    executable(&bin.join("radicle-node"), "echo 'radicle-node 1.10.3'");
    executable(&bin.join("git-remote-rad"), "echo 'git-remote-rad 1.10.3'");
    support::artifact_tools(&bin);
    std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap()
}

#[test]
fn existing_native_alias_is_reused_before_owned_effects() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = create_native_profile(&profile, "native-alice", None);
    let mut request = support::request();
    request.alias = None;
    request.no_startup = Some(true);
    let mut env = fixture.env();
    env.processes
        .variables
        .insert("PATH".into(), complete_tool_path(&fixture.temp));
    let ready = run(request, &mut env).unwrap();
    assert_eq!(ready.status, "ready");
    let state = fixture.state();
    assert_eq!(state["policy"]["alias"], "native-alice");
    assert_eq!(state["did"], identity.did);
}

#[test]
fn explicit_alias_mismatch_has_no_effects() {
    let fixture = support::Fixture::new();
    create_native_profile(&fixture.home.join(".radicle"), "native-alice", None);
    let mut request = support::request();
    request.alias = Some("bob".into());
    let error = run(request, &mut fixture.env()).unwrap_err();
    assert_eq!(error.code, "choice_conflict");
    assert!(!fixture.parent.join("my-project").exists());
    assert!(!state_root_exists(&fixture.home));
}

fn state_root_exists(home: &Path) -> bool {
    home.join(".local/state/weforge").exists()
}

#[test]
fn missing_tools_leave_owned_project_before_git_or_identity() {
    let fixture = support::Fixture::new();
    let bin = fixture.temp.path().join("system-only");
    fs::create_dir(&bin).unwrap();
    for name in ["git", "ssh-keygen"] {
        let source = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap();
        std::os::unix::fs::symlink(source, bin.join(name)).unwrap();
    }
    let mut request = support::request();
    request.no_install = Some(true);
    request.no_startup = Some(true);
    let mut env = fixture.env();
    env.processes
        .variables
        .insert("PATH".into(), bin.into_os_string());
    let error = run(request, &mut env).unwrap_err();
    assert_eq!(error.code, "missing_prerequisite");
    assert!(fixture.parent.join("my-project").is_dir());
    assert!(!fixture.parent.join("my-project/.git").exists());
    assert!(fixture.state()["did"].is_null());
}

#[test]
fn locked_identity_is_preserved_until_node_reports_unlock_required() {
    let fixture = support::Fixture::new();
    create_native_profile(
        &fixture.home.join(".radicle"),
        "alice",
        Some("disposable-passphrase"),
    );
    executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*|*daemon-reload*|*enable*--now*|*is-enabled*|*is-active*) exit 0;;
  *) exit 1;;
esac"#,
    );
    let error = run(support::request(), &mut fixture.env()).unwrap_err();
    assert_eq!(error.code, "unlock_required", "{}", error.message);
    assert_eq!(fixture.state()["transitions"]["identity"], "complete");
    assert_eq!(fixture.state()["transitions"]["startup"], "uncertain");
}

#[test]
fn supplied_passphrase_is_scoped_to_current_node_start() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = create_native_profile(&profile, "alice", Some("disposable-passphrase"));
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    let rad = fixture.temp.path().join("weforge-tools/rad");
    node_tool(
        &rad,
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.running" || exit 1; echo '{nid}'; exit 0; fi
if [ -n "$RAD_PASSPHRASE" ]; then exit 91; fi
if [ "$1" = node ] && [ "$2" = start ]; then exit 92; fi
exit 1"#
        ),
    );
    executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in *is-active*) exit 1;; *) exit 0;; esac"#,
    );
    executable(
        &fixture.temp.path().join("weforge-tools/radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi
test "$RAD_PASSPHRASE" = disposable-passphrase || exit 7
: > "$RAD_HOME/.credential-present"
: > "$RAD_HOME/.running"
"#,
    );
    let request = support::request();
    let mut env = fixture.env();
    env.passphrase_present = true;
    env.passphrase = Some("disposable-passphrase".into());
    let ready = run(request, &mut env).unwrap();
    assert_eq!(ready.status, "ready");
    assert!(
        ready
            .warnings
            .iter()
            .any(|w| w.contains("each login") && w.contains("passphrase"))
    );
    assert!(profile.join(".credential-present").is_file());
}

#[test]
fn protected_session_passes_the_passphrase_only_to_the_daemon() {
    use weforge::report::ArtifactDownloads;
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = create_native_profile(&profile, "alice", Some("disposable-passphrase"));
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    let tools = fixture.temp.path().join("weforge-tools");
    // rad and rad-artifact fail if they ever see the passphrase.
    node_tool(
        &tools.join("rad"),
        &format!(
            r#"if [ -n "$RAD_PASSPHRASE" ]; then exit 91; fi
if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.running" || exit 1; echo '{nid}'; exit 0; fi
exit 1"#
        ),
    );
    let status = fs::read_to_string(tools.join("rad-artifact")).unwrap();
    fs::write(
        tools.join("rad-artifact"),
        status.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\nif [ -n \"$RAD_PASSPHRASE\" ]; then exit 91; fi\n",
            1,
        ),
    )
    .unwrap();
    executable(
        &tools.join("radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi
test "$RAD_PASSPHRASE" = disposable-passphrase || exit 7
: > "$RAD_HOME/.running""#,
    );
    executable(
        &tools.join("rad-artifact-node"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad-artifact-node 0.20.0'; exit 0; fi
test "$RAD_PASSPHRASE" = disposable-passphrase || exit 7
: > "$RAD_HOME/{}""#,
            support::ARTIFACT_RUNNING
        ),
    );
    let mut request = support::request();
    request.no_startup = Some(true);
    let mut env = fixture.env();
    env.passphrase_present = true;
    env.passphrase = Some("disposable-passphrase".into());
    env.artifact_wait = std::time::Duration::from_secs(2);
    let ready = run(request, &mut env).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(
        ready.artifact_downloads,
        Some(ArtifactDownloads::Ready),
        "{:?}",
        ready.warnings
    );
    assert!(profile.join(support::ARTIFACT_RUNNING).exists());
    for rendered in [
        weforge::report::render(&ready, true),
        weforge::report::render(&ready, false),
        fs::read_to_string(fixture.journal()).unwrap(),
    ] {
        assert!(!rendered.contains("disposable-passphrase"));
    }
}

#[test]
fn resumed_operation_inspects_profile_before_tool_effects() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    create_native_profile(&profile, "alice", None);
    let mut request = support::request();
    request.no_install = Some(true);
    request.no_startup = Some(true);
    let ready = run(request.clone(), &mut fixture.env()).unwrap();
    assert_eq!(ready.status, "ready");

    fs::remove_file(profile.join("config.json")).unwrap();
    fs::set_permissions(
        fixture.temp.path().join("weforge-tools/rad"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let resumed = run(request, &mut fixture.env()).unwrap_err();
    assert_eq!(resumed.code, "profile_partial", "{}", resumed.message);
}

#[test]
fn package_success_requires_tool_readback_before_completion() {
    let fixture = support::Fixture::new();
    create_native_profile(&fixture.home.join(".radicle"), "alice", None);
    let bin = fixture.temp.path().join("package-tools");
    fs::create_dir(&bin).unwrap();
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        executable(&bin.join(name), &format!("echo '{name} 1.10.3'"));
    }
    executable(&bin.join("git"), "echo 'git version 2.20.0'");
    executable(
        &bin.join("ssh-keygen"),
        "test \"$1\" = -Y && exit 255; exit 1",
    );
    executable(&bin.join("apt-get"), "exit 0");
    executable(&bin.join("sudo"), "shift; exec \"$@\"");
    let mut env = fixture.env();
    env.processes
        .variables
        .insert("PATH".into(), bin.into_os_string());
    env.host = Some(platform::Host {
        platform: Platform::LinuxApt,
        architecture: Architecture::X86_64,
        target: "x86_64-unknown-linux-musl".into(),
    });
    let error = run(support::request(), &mut env).unwrap_err();
    assert_eq!(error.code, "missing_prerequisite", "{}", error.message);
    assert!(
        fixture.state()["transitions"]
            .get("system_prerequisites")
            .is_none(),
        "prerequisite installation keeps no project state"
    );
}

#[test]
fn supervisor_activation_is_reprobed_before_direct_node_start() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = create_native_profile(&profile, "alice", None);
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    node_tool(
        &fixture.temp.path().join("weforge-tools/rad"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.service-running" || exit 1; echo '{nid}'; exit 0; fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.direct-start"; exit 0; fi
exit 1"#
        ),
    );
    executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*) exit 0;;
  *daemon-reload*) exit 0;;
  *enable*--now*) : > "$RAD_HOME/.service-running"; : > "$RAD_HOME/.weforge-test-artifact-running"; exit 0;;
  *is-active*) test -f "$RAD_HOME/.service-running";;
  *) exit 0;;
esac"#,
    );
    let ready = run(support::request(), &mut fixture.env()).unwrap();
    assert_eq!(ready.status, "ready");
    assert!(!profile.join(".direct-start").exists());
}

#[test]
fn supervisor_gets_thirty_seconds_to_become_ready_before_direct_start() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = create_native_profile(&profile, "alice", None);
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    node_tool(
        &fixture.temp.path().join("weforge-tools/rad"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.delayed-service" || exit 1; echo '{nid}'; exit 0; fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.direct-start"; exit 0; fi
exit 1"#
        ),
    );
    executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*|*daemon-reload*|*is-enabled*|*is-active*) exit 0;;
  *enable*--now*) (sleep 3; : > "$RAD_HOME/.delayed-service"; : > "$RAD_HOME/.weforge-test-artifact-running") >/dev/null 2>&1 & exit 0;;
  *) exit 1;;
esac"#,
    );
    let mut env = fixture.env();
    let started = std::time::Instant::now();
    let ready = run(support::request(), &mut env).unwrap();
    assert!(!profile.join(".direct-start").exists());
    assert_eq!(ready.status, "ready");
    assert!(started.elapsed() >= std::time::Duration::from_secs(2));
    assert_eq!(fixture.state()["transitions"]["startup"], "complete");
}

#[test]
fn inactive_systemd_readback_keeps_startup_uncertain() {
    let fixture = support::Fixture::new();
    create_native_profile(&fixture.home.join(".radicle"), "alice", None);
    executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*|*daemon-reload*|*enable*--now*|*is-enabled*) exit 0;;
  *is-active*) exit 1;;
  *) exit 2;;
esac"#,
    );
    let error = run(support::request(), &mut fixture.env()).unwrap_err();
    assert_eq!(error.code, "startup_unavailable", "{}", error.message);
    assert_eq!(fixture.state()["transitions"]["startup"], "uncertain");
}

#[test]
fn uncertain_startup_is_reconciled_from_registration_and_manager_readback() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = create_native_profile(&profile, "alice", None);
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    node_tool(
        &fixture.temp.path().join("weforge-tools/rad"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.weforge-test-node-running" || exit 1; echo '{nid}'; exit 0; fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.weforge-test-node-running"; exit 0; fi
exit 1"#
        ),
    );
    let ready = run(support::request(), &mut fixture.env()).unwrap();
    assert_eq!(ready.status, "ready");
    let journal = fixture.journal();
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    state["transitions"]["startup"] = serde_json::json!("uncertain");
    fs::write(&journal, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let ready = run(support::request(), &mut fixture.env()).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(fixture.state()["transitions"]["startup"], "complete");
}

// Override node lifecycle while retaining the fixture's auth/link contract.
fn node_tool(path: &Path, body: &str) {
    let base = support::rad_fixture_script();
    executable(
        path,
        &format!("if [ \"$1\" = init ] || [ \"$1\" = auth ]; then\n{base}\nfi\n{body}"),
    );
}

#[test]
fn setup_executes_selected_git_and_selected_native_helper() {
    let f = support::Fixture::new();
    let bad = f.temp.path().join("earlier");
    fs::create_dir(&bad).unwrap();
    executable(
        &bad.join("git"),
        r#"if [ "$1" = --version ]; then echo 'git version 2.0.0'; exit 0; fi
: > "$HOME/.wrong-git"
exec /usr/bin/git "$@""#,
    );
    executable(
        &bad.join("radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 0.1.0'; exit 0; fi
: > "$HOME/.wrong-node"
exit 9"#,
    );
    let bin = f.temp.path().join("weforge-tools");
    let base = fs::read_to_string(bin.join("rad")).unwrap();
    fs::write(
        bin.join("rad"),
        base.replace(
            ": > \"$RAD_HOME/.weforge-test-node-running\"; exit 0;",
            "radicle-node --fixture-start; exit $?;",
        ),
    )
    .unwrap();
    executable(
        &bin.join("radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi
: > "$RAD_HOME/.weforge-test-node-running""#,
    );
    let mut env = f.env();
    env.processes.variables.insert(
        "PATH".into(),
        std::env::join_paths(std::iter::once(bad).chain(std::env::split_paths(&f.tool_path)))
            .unwrap(),
    );
    let mut request = support::request();
    request.no_startup = Some(true);
    let result = run(request, &mut env);
    assert!(
        !f.home.join(".wrong-git").exists(),
        "execution must use the validated Git path"
    );
    assert!(
        !f.home.join(".wrong-node").exists(),
        "native helper PATH must select the validated node"
    );
    assert_eq!(result.unwrap().status, "ready");
}

#[test]
fn startup_failure_resumes_after_manager_becomes_available() {
    let f = support::Fixture::new();
    let manager = f.temp.path().join("weforge-tools/systemctl");
    let good = fs::read(&manager).unwrap();
    executable(&manager, "exit 1");
    assert_eq!(
        run(support::request(), &mut f.env()).unwrap_err().code,
        "startup_unavailable"
    );
    let id = f.state()["id"].clone();
    fs::write(&manager, good).unwrap();
    assert_eq!(
        run(support::request(), &mut f.env()).unwrap().status,
        "ready"
    );
    assert_eq!(f.state()["id"], id);
}

#[test]
fn startup_failure_accepts_explicit_journaled_override() {
    let f = support::Fixture::new();
    executable(&f.temp.path().join("weforge-tools/systemctl"), "exit 1");
    assert_eq!(
        run(support::request(), &mut f.env()).unwrap_err().code,
        "startup_unavailable"
    );
    let mut request = support::request();
    request.no_startup = Some(true);
    assert_eq!(run(request, &mut f.env()).unwrap().status, "ready");
    assert_eq!(f.state()["policy"]["no_startup"], true);
    assert_eq!(
        f.state()["policy_updates"][0]["before"]["no_startup"],
        false
    );
    assert_eq!(f.state()["policy_updates"][0]["after"]["no_startup"], true);
    assert_eq!(
        run(support::request(), &mut f.env()).unwrap().status,
        "ready"
    );
    assert_eq!(f.state()["policy_updates"].as_array().unwrap().len(), 1);
}

#[test]
fn protected_repository_uses_bounded_agent_signing() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    struct Agent(std::process::Child);
    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = support::Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", Some("agent-test-secret"));
    let before = fs::read(profile.join("keys/radicle")).unwrap();
    let socket = f.temp.path().join("ssh-agent.sock");
    let mut agent = Agent(
        Command::new("ssh-agent")
            .args(["-D", "-a", socket.to_str().unwrap()])
            .env_clear()
            .env("HOME", &f.home)
            .env("RAD_HOME", &profile)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while !socket.exists() {
        assert!(agent.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut env = f.env();
    env.processes
        .variables
        .insert("SSH_AUTH_SOCK".into(), socket.into_os_string());
    env.processes
        .variables
        .insert("WEFORGE_AGENT_LOAD".into(), "1".into());
    let load = env
        .processes
        .execute_with_input(
            &f.home,
            std::env::current_exe().unwrap().to_str().unwrap(),
            &["--exact", "support::profile_child", "--ignored"],
            Duration::from_secs(5),
            b"agent-test-secret",
        )
        .unwrap();
    assert!(load.status.success(), "{}", load.stdout);
    env.processes
        .variables
        .remove(std::ffi::OsStr::new("WEFORGE_AGENT_LOAD"));
    fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    let mut request = support::request();
    request.no_startup = Some(true);
    let ready = run(request, &mut env).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(
        ready.artifact_downloads,
        Some(weforge::report::ArtifactDownloads::NotRunning)
    );
    assert!(
        ready.warnings.iter().any(|warning| {
            warning.contains("rad artifact node start") && warning.contains("RAD_PASSPHRASE")
        }),
        "{:?}",
        ready.warnings
    );
    assert!(!profile.join(support::ARTIFACT_RUNNING).exists());
    assert_eq!(fs::read(profile.join("keys/radicle")).unwrap(), before);
}

#[test]
#[cfg(target_os = "linux")]
fn protected_start_cancellation_stops_owned_descendants() {
    use std::{
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };
    let f = support::Fixture::new();
    let profile = f.home.join(".radicle");
    let info = support::create_profile(&profile, "alice", None);
    let node = f.temp.path().join("parked-node");
    executable(
        &node,
        "sleep 30 &\nprintf '%s' \"$!\" > \"$RAD_HOME/descendant-pid\"\nwait",
    );
    let env = f.env();
    let cancel = env.processes.cancelled.clone();
    let pidfile = profile.join("descendant-pid");
    let waitfile = pidfile.clone();
    let signal = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !waitfile.is_file() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel.store(
            usize::try_from(signal_hook::consts::SIGTERM).unwrap(),
            Ordering::Relaxed,
        );
    });
    let error = node::start_protected(
        &env.processes,
        &node,
        &f.temp.path().join("weforge-tools/rad"),
        &profile,
        &info.did,
        "invocation-only",
    )
    .unwrap_err();
    signal.join().unwrap();
    assert_eq!(error.code, "interrupted");
    let pid: i32 = fs::read_to_string(pidfile).unwrap().parse().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let alive = || {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| !stat.split_once(") ").unwrap().1.starts_with('Z'))
    };
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let leaked = alive();
    if leaked {
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(pid).unwrap(),
            rustix::process::Signal::KILL,
        );
    }
    assert!(
        !leaked,
        "cancelled node startup must stop owned descendants as well as its direct child"
    );
}
