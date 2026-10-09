#![allow(clippy::unwrap_used)]

mod support;
use radicle::identity::Visibility;
use std::{fs, process::Command, thread, time::Duration};
use support::seed::{self, NativeControl, Seed};
use support::*;
#[test]
fn init_refuses_the_retired_development_variable() {
    {
        let args = ["init", "my-project", "--json"];
        let f = Fixture::new();
        let out = f
            .command()
            .env("WEFORGE_DEV_SEED_CONFIG", "/tmp/x")
            .args(args)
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
    {
        let args = ["init", "--json"];
        let f = Fixture::new();
        let root = independent(&f, true);
        let config = fs::read(root.join(".git/config")).unwrap();
        let out = f
            .command()
            .current_dir(&root)
            .env("WEFORGE_DEV_SEED_CONFIG", "/tmp/x")
            .args(args)
            .output()
            .unwrap();
        json(&out, 2, "invalid-input");
        assert_eq!(fs::read(root.join(".git/config")).unwrap(), config);
        assert!(!f.home.join(".local/state/weforge").exists());
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    }
}
#[test]
fn init_refuses_a_malformed_registry_override() {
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
        {
            let args = ["init", "my-project", "--json"];
            let f = Fixture::new();
            match &body {
                Some(body) => fs::write(f.registry_config(), body).unwrap(),
                None => f.without_registry(),
            }
            json(&f.cli(&args), exit, code);
            assert_eq!(fs::read_dir(&f.parent).unwrap().count(), 0);
            assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
        }
        let f = Fixture::new();
        let root = independent(&f, true);
        match &body {
            Some(body) => fs::write(f.registry_config(), body).unwrap(),
            None => f.without_registry(),
        }
        let config = fs::read(root.join(".git/config")).unwrap();
        let out = f
            .command()
            .current_dir(&root)
            .args(["init", "--json"])
            .output()
            .unwrap();
        json(&out, exit, code);
        assert_eq!(fs::read(root.join(".git/config")).unwrap(), config);
    }
}
#[test]
fn init_help_lists_every_option_with_its_help() {
    let f = Fixture::new();
    let out = f.cli(&["init", "--help"]);
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8(out.stdout).unwrap();
    for (option, text) in [
        ("[DIRECTORY]", "The project root"),
        ("--name <NAME>", "The repository's name"),
        ("--description <TEXT>", "The repository's description"),
        ("--existing <RID>", "rad init --existing"),
        (
            "--alias <ALIAS>",
            "The node alias of a new Radicle identity",
        ),
        ("--protect-key", "Protect a new Radicle identity's key"),
        ("--timeout <DURATION>", "How long to wait for registration"),
        ("--json", "Write the report as JSON"),
        ("--no-install", "Do not install missing Radicle tools"),
        ("--no-startup", "Do not register the node to start at login"),
        ("--external-node", "Use a node that something else starts"),
    ] {
        assert!(help.contains(option), "{option}: {help}");
        assert!(help.contains(text), "{text}: {help}");
    }
    assert!(
        help.contains("public Radicle repository"),
        "init publishes: {help}"
    );
    for removed in [
        "--private",
        "--public",
        "--no-commit",
        "--no-update-existing",
        "WEFORGE_REGISTRY_CONFIG",
    ] {
        assert!(!help.contains(removed), "{removed}: {help}");
    }
    let top = String::from_utf8(f.cli(&["--help"]).stdout).unwrap();
    assert!(
        !top.lines()
            .any(|line| line.trim_start().starts_with("new ")),
        "{top}"
    );
}
#[test]
fn invalid_inputs_fail_before_effects() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let before = snapshot(&root);
    let long = "d".repeat(256);
    for args in [
        vec!["init", "my-project", "--name", "white space", "--json"],
        vec![
            "init",
            "my-project",
            "--description",
            long.as_str(),
            "--json",
        ],
        vec!["init", "my-project", "--alias", "white space", "--json"],
        vec!["init", "my-project", "--existing", "rad:nonsense", "--json"],
        vec!["init", "my-project", "--timeout", "3", "--json"],
        vec!["init", "my-project", "--private", "--json"],
        vec!["init", "my-project", "--no-commit", "--json"],
        vec!["new", "my-project", "--json"],
    ] {
        json(&f.cli(&args), 2, "invalid-input");
    }
    assert_eq!(snapshot(&root), before);
    assert!(!f.home.join(".radicle").exists());
}

#[test]
fn a_missing_alias_in_automation_does_not_prompt() {
    let f = Fixture::new();
    independent(&f, true);
    let value = json(
        &f.cli(&["init", "my-project", "--json"]),
        2,
        "invalid-input",
    );
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--alias")
    );
    assert!(!f.home.join(".radicle").exists());
}

/// Alice's profile, a scripted seed that registers her repository, and its
/// node control socket, for runs of the built command that reach `ready`.
fn ready_site(f: &Fixture) -> (Seed, NativeControl) {
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let nid = alice.did.trim_start_matches("did:key:").to_owned();
    let seed = Seed::start();
    seed.script(seed::registering(&nid));
    f.use_registry(&seed.config());
    let native = NativeControl::start(&profile, &nid);
    (seed, native)
}

#[test]
fn json_has_fixed_keys_and_a_ready_result() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let _site = ready_site(&f);
    let out = f.cli(&["init", "my-project", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let keys: std::collections::BTreeSet<_> = value.as_object().unwrap().keys().cloned().collect();
    let expected: std::collections::BTreeSet<String> = [
        "schema_version",
        "status",
        "path",
        "rid",
        "visibility",
        "initial_commit",
        "warnings",
        "error",
        "resume",
        "next_steps",
        "artifact_downloads",
    ]
    .map(String::from)
    .into();
    assert_eq!(keys, expected);
    assert_eq!(value["status"], "ready");
    assert_eq!(
        value["path"],
        fs::canonicalize(&root).unwrap().to_str().unwrap()
    );
    assert!(value["rid"].as_str().unwrap().starts_with("rad:z"));
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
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
    assert!(help.contains("[DIRECTORY]"));
    json(&f.cli(&["new", "my-project", "--json"]), 2, "invalid-input");
    independent(&f, true);
    json(
        &f.cli(&["init", "my-project", "--timeout", "3", "--json"]),
        2,
        "invalid-input",
    );
}
#[test]
fn init_in_a_plain_directory_initializes_git_and_waits_for_a_commit() {
    let f = Fixture::new();
    fs::write(f.parent.join("notes.txt"), "mine\n").unwrap();
    let value = json(&f.cli(&["init", "--json"]), 1, "initial-commit-required");
    assert_eq!(value["status"], "error");
    assert!(f.parent.join(".git").is_dir());
    assert_eq!(
        fs::read_to_string(f.parent.join("notes.txt")).unwrap(),
        "mine\n"
    );
}

#[test]
fn non_tty_output_is_json_without_explicit_json_flag() {
    let f = Fixture::new();
    independent(&f, true);
    let out = f.cli(&["init", "my-project"]);
    assert!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok(),
        "automation must receive JSON: {out:?}"
    );
    json(&out, 2, "invalid-input");
}

#[test]
fn secrets_and_native_output_never_reach_the_report() {
    let f = Fixture::new();
    independent(&f, true);
    let out = f
        .command()
        .env("RAD_PASSPHRASE", "swordfish-secret")
        .args([
            "init",
            "my-project",
            "--alias",
            "alice",
            "--protect-key",
            "--json",
            "--timeout",
            "1s",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "incomplete");
    assert_eq!(
        result["resume"]["argv"],
        serde_json::json!([
            "weforge",
            "init",
            "--alias=alice",
            "--protect-key",
            "--timeout=1s",
            "--json",
            "my-project"
        ])
    );
    assert_eq!(
        result["resume"]["cwd"],
        fs::canonicalize(&f.parent).unwrap().to_str().unwrap()
    );
    for bytes in [out.stdout, out.stderr] {
        assert!(!String::from_utf8_lossy(&bytes).contains("swordfish-secret"));
    }
    assert!(
        weforge::radicle::inspect_profile(&f.home.join(".radicle"), Some("swordfish-secret"))
            .unwrap()
            .ready()
            .unwrap()
            .encrypted
    );
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| { warning.as_str().unwrap().contains("each login") })
    );
    // The protected-startup warning also survives a completed rerun.
    let profile = f.home.join(".radicle");
    let alice = weforge::radicle::inspect_profile(&profile, Some("swordfish-secret"))
        .unwrap()
        .ready()
        .unwrap();
    let nid = alice.did.trim_start_matches("did:key:").to_owned();
    let seed = Seed::start();
    seed.script(seed::registering(&nid));
    f.use_registry(&seed.config());
    let _native = NativeControl::start(&profile, &nid);
    let out = f
        .command()
        .env("RAD_PASSPHRASE", "swordfish-secret")
        .args([
            "init",
            "my-project",
            "--alias",
            "alice",
            "--protect-key",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "ready");
    assert!(
        result["warnings"].as_array().unwrap().iter().any(|w| w
            .as_str()
            .unwrap()
            .contains("each login")
            && w.as_str().unwrap().contains("passphrase")),
        "protected startup must explain later login unlock"
    );
    for bytes in [out.stdout, out.stderr] {
        assert!(!String::from_utf8_lossy(&bytes).contains("swordfish-secret"));
    }
}

#[test]
fn a_terminal_report_names_the_outcome_in_git_init_terms() {
    let f = Fixture::new();
    let root = fs::canonicalize(independent(&f, true)).unwrap();
    let _site = ready_site(&f);
    let (exit, out) = terminal(&f, &["init", "my-project"], b"");
    assert_eq!(exit, 0, "{out}");
    assert!(
        out.contains(&format!(
            "Initialized WeForge project in {} (rad:z",
            root.display()
        )),
        "{out}"
    );
    assert!(!out.contains("Status:"), "{out}");
}

#[test]
fn json_suppresses_the_alias_prompt_at_a_terminal() {
    let f = Fixture::new();
    independent(&f, true);
    let (exit, out) = terminal(&f, &["init", "my-project", "--json"], b"");
    assert_eq!(exit, 2, "{out}");
    assert!(!out.contains("Radicle identity alias"), "{out}");
    assert!(out.contains("invalid-input"), "{out}");
}

#[test]
fn interactive_key_protection_uses_hidden_confirmed_input() {
    let f = Fixture::new();
    independent(&f, true);
    let (exit, out) = terminal_steps(
        &f,
        &["init", "my-project", "--protect-key", "--timeout", "1s"],
        &[
            ("Radicle identity alias", b"alice\n"),
            ("Enter key passphrase:", b"disposable-secret\n"),
            ("Confirm key passphrase:", b"disposable-secret\n"),
        ],
    );
    assert_eq!(exit, 1, "{out}");
    assert!(out.contains("Enter key passphrase:"), "{out}");
    assert!(out.contains("Confirm key passphrase:"), "{out}");
    assert!(!out.contains("disposable-secret"), "{out}");
    assert!(
        weforge::radicle::inspect_profile(&f.home.join(".radicle"), Some("disposable-secret"))
            .unwrap()
            .ready()
            .unwrap()
            .encrypted
    );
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
    independent(&f, true);
    let bin = f.temp.path().join("weforge-tools");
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
            "init",
            "my-project",
            "--alias",
            "alice",
            "--json",
            "--timeout",
            "1s",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["status"], "incomplete");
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
    independent(&f, true);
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
        .args(["init", "my-project", "--json", "--timeout", "1s"])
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
    let root = independent(&f, true);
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
        .current_dir(&root)
        .env(
            "PATH",
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&f.tool_path)))
                .unwrap(),
        )
        .args(["init", "--alias", "alice", "--json", "--timeout", "1s"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["status"], "incomplete");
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
    assert!(text.contains("\nNext: Run weforge init in a Git project to set up an identity and the background services and add the project to WeForge."), "{text}");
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one interrupted invocation and its exact resume, kept together"
)]
fn the_reported_resume_command_reruns_the_same_invocation() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let nid = alice.did.trim_start_matches("did:key:").to_owned();
    fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    // A directory beginning with `-` and a `--description=` value: the
    // reported argv must carry both in a form that parses again.
    assert!(
        f.git(&f.parent, &["clone", "-q", "my-project", "--", "-clone"])
            .status
            .success()
    );
    let seed = Seed::start();
    seed.script(seed::registering(&nid));
    f.use_registry(&seed.config());
    let _native = NativeControl::start(&profile, &nid);

    // Interrupted inside `rad init --existing`: the remote is not set yet.
    // Options come before `--`; everything after it is positional.
    f.hang_rad("init");
    let mut child = f
        .command()
        .args([
            "init",
            "--existing",
            &rid,
            "--description=Fruit trees",
            "--no-startup",
            "--",
            "-clone",
        ])
        .current_dir(&f.parent)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !f.rad_started("init").exists() {
        if let Some(status) = child.try_wait().unwrap() {
            let out = child.wait_with_output().unwrap();
            panic!(
                "weforge exited ({status}) before reaching rad init: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
        assert!(
            std::time::Instant::now() < deadline,
            "rad init was not reached in 30s"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let out = child.wait_with_output().unwrap();
    test_fixture::conformance::assert_ended_by(out.status, test_fixture::conformance::Signal::INT);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["status"], "incomplete");
    assert_eq!(report["error"]["code"], "interrupted");
    let resume = &report["resume"];
    assert_eq!(
        resume["cwd"],
        fs::canonicalize(&f.parent).unwrap().to_str().unwrap()
    );
    let argv: Vec<&str> = resume["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let existing = format!("--existing={rid}");
    assert_eq!(
        argv,
        [
            "weforge",
            "init",
            "--description=Fruit trees",
            existing.as_str(),
            "--no-startup",
            "--",
            "-clone"
        ]
    );
    assert!(
        !f.git(
            &f.parent.join("-clone"),
            &["config", "--get", "remote.rad.url"]
        )
        .status
        .success()
    );

    // Run exactly what was reported, where it was reported.
    f.release_rad("init");
    let out = f
        .command()
        .args(&argv[1..])
        .current_dir(resume["cwd"].as_str().unwrap())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let ready: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ready["status"], "ready");
    assert_eq!(
        ready["rid"],
        rid.as_str(),
        "the same attachment, not a new repository"
    );
    assert!(
        ready["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "re-init: ignored --description=Fruit trees")
    );
    assert_eq!(seed.stub.count("PUT"), 1);
}
