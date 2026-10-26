#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    time::{Duration, Instant},
};
use support::{ARTIFACT_RUNNING, Fixture, create_profile, local_request, script, systemctl_script};
use weforge::{
    local::{self, LocalRequest},
    platform::{self, Architecture, Platform},
    radicle::{self as adapter, ProfileState},
    report::ArtifactDownloads,
};

#[test]
fn an_existing_identity_is_reused_and_its_options_are_ignored_with_warnings() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let request = LocalRequest {
        alias: Some("bob".into()),
        protect_key: true,
        no_startup: true,
        ..local_request()
    };
    let local = local::ensure(&request, &mut f.env()).unwrap();
    assert_eq!(local.did, alice.did);
    assert!(!local.encrypted);
    assert_eq!(local.signer, adapter::SignerState::Active);
    assert_eq!(
        local.warnings[..2],
        [
            "re-init: ignored --alias=bob",
            "re-init: ignored --protect-key"
        ]
    );
    let after = adapter::inspect_profile(&profile, None)
        .unwrap()
        .ready()
        .unwrap();
    assert_eq!(after.alias, "alice");
}

#[test]
fn a_new_identity_takes_the_given_alias() {
    let f = Fixture::new();
    let request = LocalRequest {
        no_startup: true,
        ..local_request()
    };
    let local = local::ensure(&request, &mut f.env()).unwrap();
    let created = adapter::inspect_profile(&f.home.join(".radicle"), None)
        .unwrap()
        .ready()
        .unwrap();
    assert_eq!(created.alias, "alice");
    assert_eq!(local.did, created.did);
    assert!(!local.encrypted);
    assert_eq!(local.signer, adapter::SignerState::Active);
    assert!(!local.warnings.iter().any(|w| w.starts_with("re-init")));
}

#[test]
fn automation_without_an_identity_needs_an_alias_before_any_effect() {
    let f = Fixture::new();
    let request = LocalRequest {
        alias: None,
        ..local_request()
    };
    let error = local::ensure(&request, &mut f.env()).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert!(error.message.contains("--alias"), "{}", error.message);
    assert_eq!(
        adapter::inspect_profile(&f.home.join(".radicle"), None).unwrap(),
        ProfileState::Absent
    );
    assert!(!f.home.join(".local/state/weforge").exists());
}

#[test]
fn protect_key_without_a_passphrase_in_automation_is_credential_required() {
    let f = Fixture::new();
    let request = LocalRequest {
        protect_key: true,
        ..local_request()
    };
    let error = local::ensure(&request, &mut f.env()).unwrap_err();
    assert_eq!(error.code, "credential-required");
    assert!(!f.home.join(".radicle").exists());
}

#[test]
fn no_startup_is_a_choice_of_this_run_only() {
    let f = Fixture::new();
    create_profile(&f.home.join(".radicle"), "alice", None);
    support::executable(&f.temp.path().join("weforge-tools/systemctl"), "exit 1");
    fs::write(f.home.join(".radicle/.weforge-test-node-running"), "").unwrap();
    let request = LocalRequest {
        no_startup: true,
        ..local_request()
    };
    assert!(local::ensure(&request, &mut f.env()).is_ok());
    assert_eq!(
        local::ensure(&local_request(), &mut f.env())
            .unwrap_err()
            .code,
        "startup-unavailable"
    );
}

#[test]
fn a_reused_protected_key_without_a_credential_reports_a_locked_signer() {
    let f = Fixture::new();
    create_profile(
        &f.home.join(".radicle"),
        "alice",
        Some("disposable-passphrase"),
    );
    fs::write(f.home.join(".radicle/.weforge-test-node-running"), "").unwrap();
    let request = LocalRequest {
        no_startup: true,
        ..local_request()
    };
    let local = local::ensure(&request, &mut f.env()).unwrap();
    assert!(local.encrypted);
    assert_eq!(local.signer, adapter::SignerState::Locked);
}

#[test]
fn an_existing_identity_is_reused_before_any_tool_effect() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = support::create_native_profile(&profile, "native-alice", None);
    let mut request = local_request();
    request.alias = None;
    request.no_startup = true;
    let mut env = fixture.env();
    env.processes
        .variables
        .insert("PATH".into(), support::complete_tool_path(&fixture.temp));
    let local = local::ensure(&request, &mut env).unwrap();

    assert_eq!(local.did, identity.did);
    assert_eq!(local.signer, adapter::SignerState::Active);
}

#[test]
fn missing_tools_stop_before_the_identity() {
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
    let mut request = local_request();
    request.no_install = true;
    request.no_startup = true;
    let mut env = fixture.env();
    env.processes
        .variables
        .insert("PATH".into(), bin.into_os_string());
    let error = local::ensure(&request, &mut env).unwrap_err();
    assert_eq!(error.code, "missing-prerequisite");
    assert_eq!(
        adapter::inspect_profile(&fixture.home.join(".radicle"), None).unwrap(),
        ProfileState::Absent
    );
}

#[test]
fn locked_identity_is_preserved_until_node_reports_unlock_required() {
    let fixture = support::Fixture::new();
    support::create_native_profile(
        &fixture.home.join(".radicle"),
        "alice",
        Some("disposable-passphrase"),
    );
    support::executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*|*daemon-reload*|*enable*--now*|*is-enabled*|*is-active*) exit 0;;
  *) exit 1;;
esac"#,
    );
    let request = LocalRequest {
        alias: Some("bob".into()),
        protect_key: true,
        ..local_request()
    };
    let error = local::ensure(&request, &mut fixture.env()).unwrap_err();
    assert_eq!(error.code, "unlock-required", "{}", error.message);
    assert_eq!(
        error.report().warnings,
        [
            "re-init: ignored --alias=bob",
            "re-init: ignored --protect-key",
        ]
    );
}

#[test]
fn supplied_passphrase_is_scoped_to_current_node_start() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = support::create_native_profile(&profile, "alice", Some("disposable-passphrase"));
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    let rad = fixture.temp.path().join("weforge-tools/rad");
    support::node_tool(
        &rad,
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.running" || exit 1; echo '{nid}'; exit 0; fi
if [ -n "$RAD_PASSPHRASE" ]; then exit 91; fi
if [ "$1" = node ] && [ "$2" = start ]; then exit 92; fi
exit 1"#
        ),
    );
    support::executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in *is-active*) exit 1;; *) exit 0;; esac"#,
    );
    support::executable(
        &fixture.temp.path().join("weforge-tools/radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi
test "$RAD_PASSPHRASE" = disposable-passphrase || exit 7
: > "$RAD_HOME/.credential-present"
: > "$RAD_HOME/.running"
"#,
    );
    let request = local_request();
    let mut env = fixture.env();
    env.passphrase_present = true;
    env.passphrase = Some("disposable-passphrase".into());
    let local = local::ensure(&request, &mut env).unwrap();

    assert!(
        local
            .warnings
            .iter()
            .any(|w| w.contains("each login") && w.contains("passphrase"))
    );
    assert!(profile.join(".credential-present").is_file());
    assert_eq!(local.signer, adapter::SignerState::Active);
}

#[test]
fn protected_session_passes_the_passphrase_only_to_the_daemon() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = support::create_native_profile(&profile, "alice", Some("disposable-passphrase"));
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    let tools = fixture.temp.path().join("weforge-tools");
    // rad and rad-artifact fail if they ever see the passphrase.
    support::node_tool(
        &tools.join("rad"),
        &format!(
            r#"if [ -n "$RAD_PASSPHRASE" ]; then exit 91; fi
if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.running" || exit 1; echo '{nid}'; exit 0; fi
exit 1"#
        ),
    );
    let status = fs::read_to_string(tools.join("rad-artifact")).unwrap();
    test_fixture::write_executable(
        &tools.join("rad-artifact"),
        &status.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\nif [ -n \"$RAD_PASSPHRASE\" ]; then exit 91; fi\n",
            1,
        ),
    );
    support::executable(
        &tools.join("radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi
test "$RAD_PASSPHRASE" = disposable-passphrase || exit 7
: > "$RAD_HOME/.running""#,
    );
    support::executable(
        &tools.join("rad-artifact-node"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad-artifact-node 0.20.0'; exit 0; fi
test "$RAD_PASSPHRASE" = disposable-passphrase || exit 7
: > "$RAD_HOME/{}""#,
            support::ARTIFACT_RUNNING
        ),
    );
    let mut request = local_request();
    request.no_startup = true;
    let mut env = fixture.env();
    env.passphrase_present = true;
    env.passphrase = Some("disposable-passphrase".into());
    env.artifact_wait = std::time::Duration::from_secs(2);
    let local = local::ensure(&request, &mut env).unwrap();

    assert_eq!(
        local.artifact_downloads,
        ArtifactDownloads::Ready,
        "{:?}",
        local.warnings
    );
    assert!(profile.join(support::ARTIFACT_RUNNING).exists());
    assert!(!format!("{local:?}").contains("disposable-passphrase"));
}

#[test]
fn package_success_requires_tool_readback_before_completion() {
    let fixture = support::Fixture::new();
    support::create_native_profile(&fixture.home.join(".radicle"), "alice", None);
    let bin = fixture.temp.path().join("package-tools");
    fs::create_dir(&bin).unwrap();
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        support::executable(&bin.join(name), &format!("echo '{name} 1.10.3'"));
    }
    support::executable(&bin.join("git"), "echo 'git version 2.20.0'");
    support::executable(
        &bin.join("ssh-keygen"),
        "test \"$1\" = -Y && exit 255; exit 1",
    );
    support::executable(&bin.join("apt-get"), "exit 0");
    support::executable(&bin.join("sudo"), "shift; exec \"$@\"");
    let mut env = fixture.env();
    env.processes
        .variables
        .insert("PATH".into(), bin.into_os_string());
    env.host = Some(platform::Host {
        platform: Platform::LinuxApt,
        architecture: Architecture::X86_64,
        target: "x86_64-unknown-linux-musl".into(),
    });
    let error = local::ensure(&local_request(), &mut env).unwrap_err();
    assert_eq!(error.code, "missing-prerequisite", "{}", error.message);
}

#[test]
fn supervisor_activation_is_reprobed_before_direct_node_start() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = support::create_native_profile(&profile, "alice", None);
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    support::node_tool(
        &fixture.temp.path().join("weforge-tools/rad"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.service-running" || exit 1; echo '{nid}'; exit 0; fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.direct-start"; exit 0; fi
exit 1"#
        ),
    );
    support::executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*) exit 0;;
  *daemon-reload*) exit 0;;
  *enable*--now*) : > "$RAD_HOME/.service-running"; : > "$RAD_HOME/.weforge-test-artifact-running"; exit 0;;
  *is-active*) test -f "$RAD_HOME/.service-running";;
  *) exit 0;;
esac"#,
    );
    local::ensure(&local_request(), &mut fixture.env()).unwrap();

    assert!(!profile.join(".direct-start").exists());
}

#[test]
fn supervisor_gets_thirty_seconds_to_become_ready_before_direct_start() {
    let fixture = support::Fixture::new();
    let profile = fixture.home.join(".radicle");
    let identity = support::create_native_profile(&profile, "alice", None);
    let nid = identity.did.strip_prefix("did:key:").unwrap();
    support::node_tool(
        &fixture.temp.path().join("weforge-tools/rad"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/.delayed-service" || exit 1; echo '{nid}'; exit 0; fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.direct-start"; exit 0; fi
exit 1"#
        ),
    );
    support::executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*|*daemon-reload*|*is-enabled*|*is-active*) exit 0;;
  *enable*--now*) (sleep 3; : > "$RAD_HOME/.delayed-service"; : > "$RAD_HOME/.weforge-test-artifact-running") >/dev/null 2>&1 & exit 0;;
  *) exit 1;;
esac"#,
    );
    let mut env = fixture.env();
    let started = std::time::Instant::now();
    local::ensure(&local_request(), &mut env).unwrap();
    assert!(!profile.join(".direct-start").exists());

    assert!(started.elapsed() >= std::time::Duration::from_secs(2));
}

#[test]
fn inactive_systemd_readback_is_startup_unavailable() {
    let fixture = support::Fixture::new();
    support::create_native_profile(&fixture.home.join(".radicle"), "alice", None);
    support::executable(
        &fixture.temp.path().join("weforge-tools/systemctl"),
        r#"case "$*" in
  *show-environment*|*daemon-reload*|*enable*--now*|*is-enabled*) exit 0;;
  *is-active*) exit 1;;
  *) exit 2;;
esac"#,
    );
    let error = local::ensure(&local_request(), &mut fixture.env()).unwrap_err();
    assert_eq!(error.code, "startup-unavailable", "{}", error.message);
}

#[test]
fn the_environment_runs_the_selected_git_and_native_helper() {
    let f = support::Fixture::new();
    let bad = f.temp.path().join("earlier");
    fs::create_dir(&bad).unwrap();
    let system_git =
        weforge::report::shell_quote(&test_fixture::system_program("git").to_string_lossy());
    support::executable(
        &bad.join("git"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'git version 2.0.0'; exit 0; fi
: > "$HOME/.wrong-git"
exec {system_git} "$@""#
        ),
    );
    support::executable(
        &bad.join("radicle-node"),
        r#"if [ "$1" = --version ]; then echo 'radicle-node 0.1.0'; exit 0; fi
: > "$HOME/.wrong-node"
exit 9"#,
    );
    let bin = f.temp.path().join("weforge-tools");
    let selected_git = bin.join("git");
    support::executable(&selected_git, &format!("exec {system_git} \"$@\""));
    let base = fs::read_to_string(bin.join("rad")).unwrap();
    test_fixture::write_executable(
        &bin.join("rad"),
        &base.replace(
            ": > \"$RAD_HOME/.weforge-test-node-running\"; exit 0;",
            "radicle-node --fixture-start; exit $?;",
        ),
    );
    support::executable(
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
    let mut request = local_request();
    request.no_startup = true;
    let result = local::ensure(&request, &mut env);
    assert!(
        !f.home.join(".wrong-git").exists(),
        "execution must use the validated Git path"
    );
    assert!(
        !f.home.join(".wrong-node").exists(),
        "native helper PATH must select the validated node"
    );
    let local = result.unwrap();
    assert_eq!(local.tools["git"], fs::canonicalize(selected_git).unwrap());
    assert_eq!(
        local.tools["radicle-node"],
        fs::canonicalize(bin.join("radicle-node")).unwrap()
    );
}

#[test]
fn startup_succeeds_on_a_rerun_once_the_manager_is_available() {
    let f = support::Fixture::new();
    let manager = f.temp.path().join("weforge-tools/systemctl");
    let good = fs::read_to_string(&manager).unwrap();
    support::executable(&manager, "exit 1");
    assert_eq!(
        local::ensure(&local_request(), &mut f.env())
            .unwrap_err()
            .code,
        "startup-unavailable"
    );
    test_fixture::write_executable(&manager, &good);
    assert!(local::ensure(&local_request(), &mut f.env()).is_ok());
}

#[test]
fn a_protected_key_signs_through_a_bounded_agent() {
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
    let mut request = local_request();
    request.no_startup = true;
    let local = local::ensure(&request, &mut env).unwrap();

    assert_eq!(local.signer, adapter::SignerState::Active);
    assert_eq!(local.artifact_downloads, ArtifactDownloads::NotRunning);
    assert!(
        local.warnings.iter().any(|warning| {
            warning.contains("rad artifact node start") && warning.contains("RAD_PASSPHRASE")
        }),
        "{:?}",
        local.warnings
    );
    assert!(!profile.join(support::ARTIFACT_RUNNING).exists());
    assert_eq!(fs::read(profile.join("keys/radicle")).unwrap(), before);
}

#[test]
fn no_startup_setup_starts_the_artifact_daemon_for_the_session() {
    let f = Fixture::new();
    let mut request = local_request();
    request.no_startup = true;
    let local = local::ensure(&request, &mut f.env()).unwrap();
    assert_eq!(local.artifact_downloads, ArtifactDownloads::Ready);
    assert!(f.home.join(".radicle").join(ARTIFACT_RUNNING).exists());
}

#[test]
fn default_setup_waits_for_the_runner_then_starts_the_daemon_itself() {
    let f = Fixture::new();
    // A supervisor that brings up the node but not the artifact daemon, like
    // a runner from an earlier weforge that was reused rather than restarted.
    script(
        &f.temp.path().join("weforge-tools/systemctl"),
        &systemctl_script(false),
    );
    let mut env = f.env();
    env.artifact_wait = Duration::from_millis(500);
    let started = Instant::now();
    let local = local::ensure(&local_request(), &mut env).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(500));
    assert_eq!(local.artifact_downloads, ArtifactDownloads::Ready);
    assert!(f.home.join(".radicle").join(ARTIFACT_RUNNING).exists());
}

#[test]
fn slow_artifact_status_respects_the_runner_wait_before_fallback() {
    const SLOW_STATUS_FINISHED: &str = ".weforge-test-slow-status-finished";
    let f = Fixture::new();
    let bin = f.temp.path().join("weforge-tools");
    script(&bin.join("systemctl"), &systemctl_script(false));
    script(
        &bin.join("rad-artifact"),
        &format!(
            r#"if [ "$1" = --version ]; then echo 'radicle-artifact 0.20.0'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then
  for attempt in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    if [ -f "$RAD_HOME/{ARTIFACT_RUNNING}" ]; then exit 0; fi
    sleep 0.05
  done
  sleep 5
  : > "$RAD_HOME/{SLOW_STATUS_FINISHED}"
  exit 1
fi
exit 1"#
        ),
    );
    let mut env = f.env();
    env.artifact_wait = Duration::from_secs(1);
    let local = local::ensure(&local_request(), &mut env).unwrap();
    assert!(
        !f.home.join(".radicle").join(SLOW_STATUS_FINISHED).exists(),
        "setup waited for a status probe past the runner's wait"
    );

    assert_eq!(
        local.artifact_downloads,
        ArtifactDownloads::Ready,
        "{:?}",
        local.warnings
    );
    assert!(f.home.join(".radicle").join(ARTIFACT_RUNNING).exists());
}

#[test]
fn a_daemon_that_never_comes_up_reports_recovery() {
    for no_startup in [true, false] {
        let f = Fixture::new();
        let bin = f.temp.path().join("weforge-tools");
        script(
            &bin.join("rad-artifact-node"),
            "if [ \"$1\" = --version ]; then echo 'rad-artifact-node 0.20.0'; exit 0; fi\nexit 1",
        );
        script(&bin.join("systemctl"), &systemctl_script(false));
        let mut request = local_request();
        if no_startup {
            request.no_startup = true;
        }
        let mut env = f.env();
        env.artifact_wait = Duration::from_millis(500);
        let local = local::ensure(&request, &mut env).unwrap();

        assert_eq!(local.artifact_downloads, ArtifactDownloads::NotRunning);
        let warning = local
            .warnings
            .iter()
            .find(|w| w.contains("rad artifact node start"))
            .expect("the recovery step");
        assert!(warning.contains("artifacts/node.log"), "{warning}");
    }
}

#[test]
fn external_node_setup_reports_but_never_starts_the_artifact_daemon() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    let mut request = local_request();
    request.external_node = true;
    let local = local::ensure(&request, &mut f.env()).unwrap();
    assert_eq!(local.artifact_downloads, ArtifactDownloads::NotRunning);
    assert!(
        local.warnings.iter().any(|w| w.contains("--external-node")),
        "{:?}",
        local.warnings
    );
    assert!(!profile.join(ARTIFACT_RUNNING).exists());

    fs::write(profile.join(ARTIFACT_RUNNING), "").unwrap();
    let local = local::ensure(&request, &mut f.env()).unwrap();
    assert_eq!(local.artifact_downloads, ArtifactDownloads::Ready);
}
