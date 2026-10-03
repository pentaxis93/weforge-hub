#![allow(clippy::unwrap_used)]

mod support;
use std::fs;
use support::*;
#[test]
fn public_setup_refuses_the_retired_development_variable() {
    for args in [
        vec!["new", "my-project", "--json"],
        vec!["new", "my-project", "--public", "--json"],
    ] {
        let f = Fixture::new();
        let out = f
            .command()
            .env("WEFORGE_DEV_SEED_CONFIG", "/tmp/x")
            .args(&args)
            .output()
            .unwrap();
        let v = json(&out, 2, "invalid-input");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("WEFORGE_REGISTRY_CONFIG")
        );
        assert_eq!(fs::read_dir(&f.parent).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    }
    for args in [vec!["init", "--json"], vec!["init", "--public", "--json"]] {
        let f = Fixture::new();
        assert!(f.git(&f.parent, &["init", "--template="]).status.success());
        let config = fs::read(f.parent.join(".git/config")).unwrap();
        let out = f
            .command()
            .env("WEFORGE_DEV_SEED_CONFIG", "/tmp/x")
            .args(&args)
            .output()
            .unwrap();
        json(&out, 2, "invalid-input");
        assert_eq!(fs::read(f.parent.join(".git/config")).unwrap(), config);
        assert!(!f.home.join(".local/state/weforge").exists());
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    }
}
#[test]
fn public_setup_refuses_a_malformed_registry_override() {
    for (body, exit, code) in [
        (
            Some(format!(
                r#"{{"version":1,"url":"http://127.0.0.1:9/registry/v1","seed_nid":"{}","seed_address":"127.0.0.1:8776","extra":true}}"#,
                registry::RECEIVER_NID
            )),
            2,
            "invalid-input",
        ),
        (None, 1, "missing-prerequisite"),
    ] {
        for args in [
            vec!["new", "my-project", "--json"],
            vec!["new", "my-project", "--public", "--json"],
        ] {
            let f = Fixture::new();
            match &body {
                Some(body) => fs::write(f.registry_config(), body).unwrap(),
                None => f.without_registry(),
            }
            json(&f.cli(&args), exit, code);
            assert_eq!(fs::read_dir(&f.parent).unwrap().count(), 0);
            assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
        }
    }
}
#[test]
fn help_describes_seed_confirmation_without_naming_the_override() {
    let f = Fixture::new();
    let top = String::from_utf8(f.cli(&["--help"]).stdout).unwrap();
    assert!(top.contains("public setup is confirmed by the WeForge seed"));
    let new = String::from_utf8(f.cli(&["new", "--help"]).stdout).unwrap();
    assert!(new.contains("Seed waiting budget"));
    assert!(new.contains("(default 3m)"));
    for help in [top, new] {
        assert!(!help.contains("WEFORGE_REGISTRY_CONFIG"));
        assert!(!help.contains("development seed"));
    }
}
#[test]
fn invalid_inputs_fail_before_effects() {
    for name in ["", ".", "..", "a/b", "a\\b", "bad\nname", "white space"] {
        let f = Fixture::new();
        json(
            &f.cli(&["new", name, "--private", "--alias", "alice", "--json"]),
            2,
            "invalid-input",
        );
        assert_eq!(fs::read_dir(&f.parent).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    }
    for alias in ["white space", "123456789012345678901234567890123"] {
        let f = Fixture::new();
        json(
            &f.cli(&["new", "my-project", "--private", "--alias", alias, "--json"]),
            2,
            "invalid-input",
        );
        assert_eq!(fs::read_dir(&f.parent).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    }
}
#[test]
fn missing_alias_and_conflicting_flags_do_not_prompt() {
    let f = Fixture::new();
    json(
        &f.cli(&["new", "my-project", "--private", "--json"]),
        2,
        "invalid-input",
    );
    json(
        &f.cli(&["new", "my-project", "--private", "--public", "--json"]),
        2,
        "invalid-input",
    );
    json(
        &f.cli(&[
            "new",
            "my-project",
            "--private",
            "--alias",
            "alice",
            "--protect-key",
            "--json",
        ]),
        2,
        "credential-required",
    );
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
}
#[test]
fn json_has_fixed_keys_and_verified_ready_result() {
    let f = Fixture::new();
    let out = f.cli(&[
        "new",
        "my-project",
        "--private",
        "--alias",
        "alice",
        "--json",
    ]);
    let v = ready_json(&out);
    let mut keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "artifact_downloads",
            "error",
            "initial_commit",
            "next_steps",
            "path",
            "resume",
            "rid",
            "schema_version",
            "status",
            "visibility",
            "warnings"
        ]
    );
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["status"], "ready");
    assert_eq!(v["artifact_downloads"], "ready");
    assert_eq!(v["visibility"], "private");
    assert_eq!(v["path"], f.parent.join("my-project").to_str().unwrap());
    assert!(v["rid"].as_str().unwrap().starts_with("rad:"));
    let head = f.git(&f.parent.join("my-project"), &["rev-parse", "HEAD"]);
    assert!(head.status.success());
    assert_eq!(
        v["initial_commit"],
        String::from_utf8(head.stdout).unwrap().trim()
    );
    assert!(v["resume"].is_null());
    assert!(v["error"].is_null());
    assert!(!v["next_steps"].as_array().unwrap().is_empty());
}
#[test]
fn help_version_and_parse_errors_use_correct_exit() {
    let f = Fixture::new();
    for flag in ["--help", "--version"] {
        assert!(f.cli(&[flag]).status.success());
    }
    let init_help = f.cli(&["init", "--help"]);
    assert!(init_help.status.success());
    let help = String::from_utf8(init_help.stdout).unwrap();
    assert!(help.contains("safely add collaboration guidance"));
    assert!(help.contains("Preserve every occupied setup path"));
    json(&f.cli(&["new", "--json"]), 2, "invalid-input");
    json(
        &f.cli(&["new", "my-project", "--timeout", "3", "--json"]),
        2,
        "invalid-input",
    );
}
#[test]
fn init_rejects_non_git_and_adopts_an_ordinary_worktree() {
    let f = Fixture::new();
    json(&f.cli(&["init", "--json"]), 1, "not-git");
    assert!(f.git(&f.parent, &["init", "--template="]).status.success());
    let ready = ready_json(&f.cli(&["init", "--private", "--alias", "alice", "--json"]));
    assert_eq!(ready["status"], "ready");
    assert_eq!(f.state()["schema_version"], 2);
}

#[test]
fn non_tty_output_is_json_without_explicit_json_flag() {
    let f = Fixture::new();
    f.without_registry();
    let out = f.cli(&["new", "my-project"]);
    assert!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok(),
        "automation must receive JSON: {out:?}"
    );
    json(&out, 1, "missing-prerequisite");
}

#[test]
fn secrets_and_native_output_never_reach_result_or_journal() {
    let f = Fixture::new();
    let out = f
        .command()
        .env("RAD_PASSPHRASE", "swordfish-secret")
        .args([
            "new",
            "my-project",
            "--private",
            "--alias",
            "alice",
            "--protect-key",
            "--json",
        ])
        .output()
        .unwrap();
    let result = ready_json(&out);
    assert!(
        result["warnings"].as_array().unwrap().iter().any(|w| w
            .as_str()
            .unwrap()
            .contains("each login")
            && w.as_str().unwrap().contains("passphrase")),
        "protected startup must explain later login unlock"
    );
    for bytes in [out.stdout, out.stderr, fs::read(f.journal()).unwrap()] {
        assert!(!String::from_utf8_lossy(&bytes).contains("swordfish-secret"));
    }
    assert_eq!(f.state()["policy"]["protect_key"], true);
}

#[test]
fn terminal_visibility_defaults_public_and_accepts_explicit_private_choice() {
    let f = Fixture::new();
    f.without_registry();
    let (exit, out) = terminal(&f, &["new", "my-project"], b"\n");
    assert_eq!(exit, 1);
    assert!(out.contains("Public — accessible to anyone"));
    assert!(out.contains("missing-prerequisite"));
    assert!(!f.parent.join("my-project").exists());
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    let f = Fixture::new();
    let (exit, out) = terminal(&f, &["new", "my-project"], b"Private\nalice\n");
    assert_eq!(exit, 0);
    assert!(out.contains("Visibility: Private"));
    assert!(out.contains("Status: ready"));
    assert_eq!(f.state()["policy"]["alias"], "alice");
}

#[test]
fn json_suppresses_terminal_prompts_and_explicit_visibility_bypasses_menu() {
    let f = Fixture::new();
    f.without_registry();
    let (exit, out) = terminal(&f, &["new", "my-project", "--json"], b"");
    assert_eq!(exit, 1);
    let value: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["error"]["code"], "missing-prerequisite");
    let (exit, out) = terminal(
        &f,
        &["new", "my-project", "--private", "--alias", "alice"],
        b"",
    );
    assert_eq!(exit, 0);
    assert!(!out.contains("Enter Public or Private"));
    assert!(!out.contains("Native identity alias"));
    assert!(out.contains("Status: ready"));
}

#[test]
fn interactive_key_protection_uses_hidden_confirmed_input() {
    let f = Fixture::new();
    let (exit, out) = terminal_steps(
        &f,
        &[
            "new",
            "my-project",
            "--private",
            "--alias",
            "alice",
            "--protect-key",
        ],
        &[
            ("Enter key passphrase:", b"disposable-secret\n"),
            ("Confirm key passphrase:", b"disposable-secret\n"),
        ],
    );
    assert_eq!(exit, 0, "{out}");
    assert!(out.contains("Enter key passphrase:"), "{out}");
    assert!(out.contains("Confirm key passphrase:"), "{out}");
    assert!(!out.contains("disposable-secret"), "{out}");
}

fn ready_json(out: &std::process::Output) -> serde_json::Value {
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{value}");
    assert_eq!(value["status"], "ready");
    assert!(value["error"].is_null());
    value
}

/// The fake daemon runs detached; give it a moment to leave its mark.
fn eventually(path: &std::path::Path) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    path.exists()
}

#[test]
fn runner_starts_the_artifact_daemon_when_it_starts_the_node() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", None);
    let mut env = f.env();
    env.processes
        .variables
        .insert("PATH".into(), explicit_tool_path(&f));
    let out = env
        .processes
        .execute(
            &f.home,
            env!("CARGO_BIN_EXE_weforge"),
            &["node-runner", "--profile", profile.to_str().unwrap()],
            std::time::Duration::from_secs(4),
        )
        .unwrap();
    assert!(out.status.success());
    assert!(eventually(&profile.join(support::ARTIFACT_RUNNING)));
}

#[test]
fn runner_without_saved_artifact_paths_still_runs_the_node() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", None);
    let mut env = f.env();
    let tool_path = explicit_tool_path(&f);
    env.processes
        .variables
        .insert("PATH".into(), tool_path.clone());
    let five = weforge::tools::discover_on_path(&tool_path, &env.processes)
        .unwrap()
        .paths;
    weforge::node::save_runner_tools(&f.home, &fs::canonicalize(&profile).unwrap(), &five).unwrap();
    let bin = f.temp.path().join("weforge-tools");
    fs::write(bin.join("radicle-node"), "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi\n: > \"$RAD_HOME/.taken-over\"\n").unwrap();
    fs::set_permissions(bin.join("radicle-node"), fs::Permissions::from_mode(0o700)).unwrap();
    let out = env
        .processes
        .execute(
            &f.home,
            env!("CARGO_BIN_EXE_weforge"),
            &["node-runner", "--profile", profile.to_str().unwrap()],
            std::time::Duration::from_secs(4),
        )
        .unwrap();
    assert!(out.status.success());
    assert!(profile.join(".taken-over").exists());
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(!profile.join(support::ARTIFACT_RUNNING).exists());
}

#[test]
fn second_runner_for_a_profile_reports_busy() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", None);
    let key = format!(
        "{:x}",
        Sha256::digest(
            fs::canonicalize(&profile)
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
        )
    );
    let tools = f.home.join(".local/state/node-tools");
    fs::create_dir_all(&tools).unwrap();
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(tools.join(format!("{key}.lock")))
        .unwrap();
    held.try_lock().unwrap();
    let out = f
        .command()
        .env("PATH", explicit_tool_path(&f))
        .args(["node-runner", "--profile", profile.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "{\"event\":\"node-runner-failed\",\"code\":\"busy\",\"error\":\"A runner already supervises this profile.\"}\n"
    );
    assert!(out.stdout.is_empty());
}

#[test]
fn runner_with_outdated_saved_artifact_pair_still_runs_the_node() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", None);
    let mut env = f.env();
    let tool_path = explicit_tool_path(&f);
    env.processes
        .variables
        .insert("PATH".into(), tool_path.clone());
    let mut saved = weforge::tools::discover_on_path(&tool_path, &env.processes)
        .unwrap()
        .paths;
    let pair = f.temp.path().join("weforge-tools");
    saved.insert("rad-artifact".into(), pair.join("rad-artifact"));
    saved.insert("rad-artifact-node".into(), pair.join("rad-artifact-node"));
    weforge::node::save_runner_tools(&f.home, &fs::canonicalize(&profile).unwrap(), &saved)
        .unwrap();
    support::artifact_tools_at(&pair, "0.21.0");
    fs::write(pair.join("radicle-node"), "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi\n: > \"$RAD_HOME/.taken-over\"\n").unwrap();
    fs::set_permissions(pair.join("radicle-node"), fs::Permissions::from_mode(0o700)).unwrap();
    let out = f
        .command()
        .env("PATH", tool_path)
        .args(["node-runner", "--profile", profile.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(profile.join(".taken-over").exists());
    assert!(!profile.join(support::ARTIFACT_RUNNING).exists());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("weforge: artifact daemon: "), "{stderr}");
    assert!(
        stderr.contains("not an accepted radicle-artifact version"),
        "{stderr}"
    );
}

#[test]
fn protected_runner_keeps_passphrase_out_of_artifact_status_probe() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", Some("runner-secret"));
    let bin = f.temp.path().join("weforge-tools");
    let artifact = bin.join("rad-artifact");
    let script = fs::read_to_string(&artifact).unwrap();
    fs::write(
        &artifact,
        script.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\nif [ \"$1\" = node ] && [ \"$2\" = status ] && [ -n \"$RAD_PASSPHRASE\" ]; then : > \"$RAD_HOME/.status-saw-passphrase\"; fi\n",
            1,
        ),
    )
    .unwrap();
    fs::write(bin.join("radicle-node"), "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi\ntest \"$RAD_PASSPHRASE\" = runner-secret || exit 7\n: > \"$RAD_HOME/.taken-over\"\n").unwrap();
    fs::set_permissions(bin.join("radicle-node"), fs::Permissions::from_mode(0o700)).unwrap();
    let out = f
        .command()
        .env("PATH", explicit_tool_path(&f))
        .env("RAD_PASSPHRASE", "runner-secret")
        .args(["node-runner", "--profile", profile.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(profile.join(".taken-over").exists());
    assert!(eventually(&profile.join(support::ARTIFACT_RUNNING)));
    assert!(!profile.join(".status-saw-passphrase").exists());
}

#[test]
fn cli_preserves_session_environment_for_user_manager_and_git() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let bin = f.temp.path().join("weforge-tools");
    weforge::radicle::authenticate_new(
        &f.env().processes,
        &bin.join("rad"),
        &f.home.join(".radicle"),
        "alice",
        None,
    )
    .unwrap();
    let manager = bin.join("systemctl");
    let original = fs::read_to_string(&manager).unwrap();
    fs::write(&manager, original.replacen("#!/bin/sh\n", "#!/bin/sh\n test \"$XDG_RUNTIME_DIR\" = /test/runtime || exit 71\n test \"$DBUS_SESSION_BUS_ADDRESS\" = unix:path=/test/bus || exit 72\n", 1)).unwrap();
    let git = bin.join("git");
    fs::write(&git, "#!/bin/sh\nif [ \"$1\" != --version ]; then test \"$SSH_AUTH_SOCK\" = /test/agent || exit 73; fi\nexec /usr/bin/git \"$@\"\n").unwrap();
    fs::set_permissions(git, fs::Permissions::from_mode(0o700)).unwrap();
    let out = f
        .command()
        .env("XDG_RUNTIME_DIR", "/test/runtime")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/test/bus")
        .env("SSH_AUTH_SOCK", "/test/agent")
        .args([
            "new",
            "my-project",
            "--private",
            "--alias",
            "alice",
            "--no-commit",
            "--json",
        ])
        .output()
        .unwrap();
    json(&out, 1, "initial-commit-required");
}

#[test]
fn protected_runner_declines_without_passphrase_and_reports_unlock() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", Some("runner-secret"));
    let env = f.env();
    let out = env
        .processes
        .execute(
            &f.home,
            env!("CARGO_BIN_EXE_weforge"),
            &["node-runner", "--profile", profile.to_str().unwrap()],
            std::time::Duration::from_secs(1),
        )
        .expect("locked runner must return promptly");
    assert!(
        out.status.success(),
        "unlock is an expected login limitation, not a restartable crash"
    );
    let out = f
        .command()
        .args(["node-runner", "--profile", profile.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let event: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(event["event"], "node-runner-waiting");
    assert_eq!(event["code"], "unlock-required");
    assert!(
        event["error"]
            .as_str()
            .unwrap()
            .starts_with("Protected node startup requires a passphrase at each login.")
    );
    assert!(!profile.join(".weforge-test-node-running").exists());
    assert!(!profile.join(support::ARTIFACT_RUNNING).exists());
}

#[test]
fn runner_monitors_reused_node_and_takes_over_only_after_it_stops() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let info = support::create_profile(&profile, "alice", None);
    let bin = f.temp.path().join("weforge-tools");
    fs::write(
        bin.join("rad"),
        format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ ! -f "$RAD_HOME/.probed" ]; then : > "$RAD_HOME/.probed"; echo '{}'; exit 0; fi
exit 1
"#,
            info.did.strip_prefix("did:key:").unwrap()
        ),
    )
    .unwrap();
    fs::write(bin.join("radicle-node"), "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'radicle-node 1.10.3'; exit 0; fi\n: > \"$RAD_HOME/.taken-over\"\n").unwrap();
    fs::set_permissions(bin.join("radicle-node"), fs::Permissions::from_mode(0o700)).unwrap();
    let out = f
        .env()
        .processes
        .execute(
            &f.home,
            env!("CARGO_BIN_EXE_weforge"),
            &["node-runner", "--profile", profile.to_str().unwrap()],
            std::time::Duration::from_secs(4),
        )
        .unwrap();
    assert!(out.status.success());
    assert!(
        profile.join(".taken-over").exists(),
        "runner must remain to observe node disappearance and take over"
    );
    assert!(
        eventually(&profile.join(support::ARTIFACT_RUNNING)),
        "the reused node gets its artifact daemon"
    );
}

#[test]
fn runner_validates_tools_before_executing_them() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", None);
    let earlier = f.temp.path().join("bad-tools");
    fs::create_dir(&earlier).unwrap();
    fs::write(earlier.join("radicle-node"), "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'radicle-node 0.1.0'; exit 0; fi\n: > \"$HOME/.wrong-runner\"\nexit 9\n").unwrap();
    fs::set_permissions(
        earlier.join("radicle-node"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let out = f
        .command()
        .env(
            "PATH",
            std::env::join_paths(
                std::iter::once(earlier).chain(std::env::split_paths(&f.tool_path)),
            )
            .unwrap(),
        )
        .args(["node-runner", "--profile", profile.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!f.home.join(".wrong-runner").exists());
    assert!(out.status.success());
}

fn stalled_agent_case(cancel: bool) {
    use std::{
        os::unix::net::UnixListener,
        sync::mpsc,
        time::{Duration, Instant},
    };
    let f = Fixture::new();
    support::create_profile(&f.home.join(".radicle"), "alice", Some("agent-secret"));
    let socket = f.temp.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (_connection, _) = listener.accept().unwrap();
        accepted_tx.send(()).unwrap();
        let _ = stop_rx.recv();
    });
    let mut child = f
        .command()
        .env("SSH_AUTH_SOCK", &socket)
        .args(["new", "my-project", "--private", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    if cancel {
        rustix::process::kill_process(
            rustix::process::Pid::from_child(&child),
            rustix::process::Signal::TERM,
        )
        .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(if cancel { 2 } else { 12 });
    let mut timed_out = false;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            timed_out = true;
            child.kill().unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    stop_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(
        !timed_out,
        "agent operation must obey the deadline and cancellation"
    );
    if cancel {
        interrupted_json(&out, test_fixture::conformance::Signal::TERM);
    } else {
        json(&out, 2, "credential-required");
    }
    assert!(
        !f.parent.join("my-project").exists(),
        "preflight failure must remain before project effects"
    );
}

#[test]
fn stalled_agent_obeys_execution_deadline() {
    stalled_agent_case(false);
}
#[test]
fn stalled_agent_obeys_cancellation() {
    stalled_agent_case(true);
}

#[test]
fn init_discovery_uses_a_validated_git() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    assert!(f.git(&f.parent, &["init", "--template="]).status.success());
    let bin = f.temp.path().join("bad-init-tools");
    fs::create_dir(&bin).unwrap();
    fs::write(
        bin.join("git"),
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'git version 2.0.0'; exit 0; fi\nexit 9\n",
    )
    .unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o700)).unwrap();
    let out = f
        .command()
        .env(
            "PATH",
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&f.tool_path)))
                .unwrap(),
        )
        .args(["init", "--private", "--alias", "alice", "--json"])
        .output()
        .unwrap();
    assert_eq!(ready_json(&out)["status"], "ready");
}

#[test]
fn runner_preserves_stale_socket_and_reports_recovery() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    support::create_profile(&profile, "alice", None);
    let socket = profile.join("node/control.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let out = f
        .command()
        .args(["node-runner", "--profile", profile.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let event: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(event["event"], "node-runner-failed");
    assert_eq!(event["code"], "node-unavailable");
    assert!(event["error"].as_str().unwrap().contains("control.sock"));
    assert!(fs::symlink_metadata(socket).is_ok());
}

#[test]
fn fresh_adoption_rejections_preserve_repository_and_setup_state() {
    for case in [
        "public",
        "default",
        "foreign_pointer",
        "missing_journal",
        "multiple_pointer",
        "empty_pointer",
        "rad_remote",
        "native_url",
        "native_pushurl",
        "detached",
        "git_file",
        "git_symlink",
        "common_dir",
        "basename",
        "bad_config",
    ] {
        let f = Fixture::new();
        let mut root = independent(&f, true);
        let mut args = vec![
            "init",
            "--private",
            "--no-update-existing",
            "--alias",
            "alice",
            "--json",
        ];
        let expected = match case {
            "public" => {
                f.without_registry();
                args[1] = "--public";
                "missing-prerequisite"
            }
            "default" => {
                f.without_registry();
                args.retain(|s| *s != "--private");
                "missing-prerequisite"
            }
            "foreign_pointer" | "empty_pointer" | "missing_journal" | "multiple_pointer" => {
                let journal = weforge::state::journal_path(&f.home, &root);
                let value = match case {
                    "foreign_pointer" => "/foreign",
                    "empty_pointer" => "",
                    _ => journal.to_str().unwrap(),
                };
                assert!(
                    f.git(&root, &["config", "weforge.operation", value])
                        .status
                        .success()
                );
                if case == "multiple_pointer" {
                    assert!(
                        f.git(&root, &["config", "--add", "weforge.operation", value])
                            .status
                            .success()
                    );
                }
                "state-conflict"
            }
            "rad_remote" | "native_url" | "native_pushurl" => {
                let (key, value) = match case {
                    "rad_remote" => ("remote.rad.fetch", "+refs/*:refs/*"),
                    "native_url" => ("remote.other.url", "rad:foreign"),
                    _ => ("remote.other.pushurl", "rad:foreign"),
                };
                assert!(f.git(&root, &["config", key, value]).status.success());
                "unowned-radicle-repository"
            }
            "detached" => {
                assert!(f.git(&root, &["checkout", "--detach"]).status.success());
                "unowned-repository"
            }
            "git_file" | "git_symlink" => {
                let git = f.parent.join("separate-git");
                fs::rename(root.join(".git"), &git).unwrap();
                if case == "git_file" {
                    fs::write(root.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
                } else {
                    std::os::unix::fs::symlink(git, root.join(".git")).unwrap();
                }
                "unowned-repository"
            }
            "common_dir" => {
                fs::write(root.join(".git/commondir"), ".\n").unwrap();
                "unowned-repository"
            }
            "basename" => {
                let renamed = f.parent.join("invalid name");
                fs::rename(&root, &renamed).unwrap();
                root = renamed;
                "invalid-input"
            }
            _ => {
                fs::write(root.join(".git/config"), "[invalid").unwrap();
                "not-git"
            }
        };
        let before = snapshot(f.temp.path());
        let out = f
            .command()
            .current_dir(root.join("sub"))
            .args(&args)
            .output()
            .unwrap();
        json(
            &out,
            if expected == "invalid-input" { 2 } else { 1 },
            expected,
        );
        assert!(
            snapshot(f.temp.path()) == before,
            "{case}: rejection changed repository or setup state"
        );
    }
}

#[test]
fn adoption_rejects_non_worktrees_and_linked_worktrees_without_effects() {
    for kind in ["non_git", "bare", "linked"] {
        let f = Fixture::new();
        let root = match kind {
            "non_git" => f.parent.clone(),
            "bare" => {
                let root = f.parent.join("bare");
                assert!(
                    f.git(
                        &f.parent,
                        &["init", "--bare", "--template=", root.to_str().unwrap()]
                    )
                    .status
                    .success()
                );
                root
            }
            _ => {
                let root = independent(&f, true);
                let linked = f.parent.join("linked");
                assert!(
                    f.git(
                        &root,
                        &["worktree", "add", "-b", "linked", linked.to_str().unwrap()]
                    )
                    .status
                    .success()
                );
                linked
            }
        };
        let before = snapshot(f.temp.path());
        let out = f
            .command()
            .current_dir(root)
            .args([
                "init",
                "--private",
                "--no-update-existing",
                "--alias",
                "alice",
                "--json",
            ])
            .output()
            .unwrap();
        json(
            &out,
            1,
            if kind == "linked" {
                "unowned-repository"
            } else {
                "not-git"
            },
        );
        assert!(snapshot(f.temp.path()) == before, "{kind}");
    }
}

#[test]
fn tools_reports_each_tool_and_changes_nothing_on_rerun() {
    let f = Fixture::new();
    let path = explicit_tool_path(&f);
    let first = f
        .command()
        .env("PATH", &path)
        .args(["tools", "--json"])
        .output()
        .unwrap();
    let second = f
        .command()
        .env("PATH", &path)
        .args(["tools", "--json"])
        .output()
        .unwrap();
    for out in [&first, &second] {
        assert_eq!(out.status.code(), Some(0), "{out:?}");
    }
    assert_eq!(first.stdout, second.stdout);
    let v: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let mut keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "error",
            "initial_commit",
            "next_steps",
            "path",
            "resume",
            "rid",
            "schema_version",
            "status",
            "tools",
            "visibility",
            "warnings"
        ]
    );
    assert_eq!(v["status"], "ready");
    let tools = v["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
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
    for tool in tools {
        assert_eq!(tool["outcome"], "reused", "{tool}");
        assert!(std::path::Path::new(tool["path"].as_str().unwrap()).is_absolute());
    }
    assert!(!f.home.join(".local/share/weforge").exists());
    assert!(
        !f.home.join(".local/state/weforge").exists(),
        "reuse takes no lock"
    );
}

fn explicit_tool_path(f: &Fixture) -> std::ffi::OsString {
    std::env::join_paths([
        f.temp.path().join("weforge-tools"),
        std::path::PathBuf::from("/usr/bin"),
        std::path::PathBuf::from("/bin"),
    ])
    .unwrap()
}

#[test]
fn tools_reports_the_blocking_tool_and_preserves_an_occupied_install_path() {
    let f = Fixture::new();
    let radicle = f.temp.path().join("radicle-only");
    support::radicle_tools(&radicle);
    let versions = f
        .home
        .join(".local/share/weforge/toolchains/radicle-artifact/0.20.0");
    for target in [
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
    ] {
        fs::create_dir_all(versions.join(target)).unwrap();
        fs::write(versions.join(target).join("user-file"), b"kept").unwrap();
    }
    let out = f
        .command()
        .env(
            "PATH",
            std::env::join_paths([
                radicle.as_path(),
                std::path::Path::new("/usr/bin"),
                std::path::Path::new("/bin"),
            ])
            .unwrap(),
        )
        .args(["tools", "--json"])
        .output()
        .unwrap();
    let v = json(&out, 1, "state-conflict");
    let tools = v["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);
    assert_eq!(tools[2]["name"], "rad");
    assert_eq!(tools[2]["outcome"], "reused");
    for tool in &tools[5..] {
        assert_eq!(tool["outcome"], "blocked", "{tool}");
        assert!(tool["path"].is_null());
    }
    for entry in fs::read_dir(&versions).unwrap() {
        assert_eq!(
            fs::read(entry.unwrap().path().join("user-file")).unwrap(),
            b"kept"
        );
    }
}

#[test]
fn tools_text_report_lists_each_tool() {
    let f = Fixture::new();
    let mut env = f.env();
    env.processes
        .variables
        .insert("PATH".into(), explicit_tool_path(&f));
    let (report, exit) =
        weforge::toolchain::run(&weforge::cli::ToolsRequest { json: false }, &mut env).unwrap();
    assert_eq!(exit, conventions::Exit::Done);
    let text = weforge::report::render(&report, false);
    assert!(
        text.starts_with("Status: ready\nTool: git reused /"),
        "{text}"
    );
    assert!(
        text.contains("\nTool: rad-artifact-node reused /"),
        "{text}"
    );
    assert!(text.contains("\nNext: Run weforge new"), "{text}");
}

#[test]
fn help_lists_the_tools_command() {
    let f = Fixture::new();
    let top = String::from_utf8(f.cli(&["--help"]).stdout).unwrap();
    let tools_line = top
        .lines()
        .find(|line| line.trim_start().starts_with("tools "))
        .expect("tools command appears in short help");
    assert!(
        tools_line.ends_with("Install or repair the Radicle tools WeForge uses."),
        "{top}"
    );
    assert!(
        !top.contains("Repairs the verified toolchain when needed"),
        "{top}"
    );
    let long = String::from_utf8(f.cli(&["tools", "--help"]).stdout).unwrap();
    assert!(
        long.starts_with("Install or repair the Radicle tools WeForge uses.\n"),
        "{long}"
    );
    assert!(
        !long.contains("Repairs the verified toolchain when needed"),
        "{long}"
    );
}
