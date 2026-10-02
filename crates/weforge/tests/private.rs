#![allow(clippy::unwrap_used)]

mod support;
use std::fs;
use std::time::{Duration, Instant};
use support::*;
use weforge::{
    cli::SetupRequest,
    report::{ArtifactDownloads, Error},
    setup::{Boundary, run},
};

fn local_config(
    f: &Fixture,
    path: &std::path::Path,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let output = f.git(path, &["config", "--local", "--null", "--list"]);
    assert!(output.status.success(), "{output:?}");
    let mut config = std::collections::BTreeMap::<String, Vec<String>>::new();
    for entry in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let split = entry
            .iter()
            .position(|byte| *byte == b'\n')
            .expect("config entry has a key and value");
        let key = String::from_utf8(entry[..split].to_vec()).unwrap();
        let value = String::from_utf8(entry[split + 1..].to_vec()).unwrap();
        config.entry(key).or_default().push(value);
    }
    config
}

fn expected_adopted_remote(setup: &weforge::state::Setup) -> Vec<(String, Vec<String>)> {
    let rid = setup.rid.as_deref().unwrap().strip_prefix("rad:").unwrap();
    let nid = setup
        .did
        .as_deref()
        .unwrap()
        .strip_prefix("did:key:")
        .unwrap();
    vec![
        ("remote.rad.url".into(), vec![format!("rad://{rid}")]),
        (
            "remote.rad.pushurl".into(),
            vec![format!("rad://{rid}/{nid}")],
        ),
        (
            "remote.rad.fetch".into(),
            vec![
                "+refs/heads/*:refs/remotes/rad/*".into(),
                "+refs/tags/*:refs/remotes/rad/tags/*".into(),
            ],
        ),
    ]
}

#[test]
fn no_startup_setup_starts_the_artifact_daemon_for_the_session() {
    let f = Fixture::new();
    let mut request = request();
    request.no_startup = Some(true);
    let ready = run(request, &mut f.env()).unwrap();
    assert_eq!(ready.artifact_downloads, Some(ArtifactDownloads::Ready));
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
    let ready = run(request(), &mut env).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(500));
    assert_eq!(ready.artifact_downloads, Some(ArtifactDownloads::Ready));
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
    let ready = run(request(), &mut env).unwrap();
    assert!(
        !f.home.join(".radicle").join(SLOW_STATUS_FINISHED).exists(),
        "setup waited for a status probe past the runner's wait"
    );
    assert_eq!(ready.status, "ready");
    assert_eq!(
        ready.artifact_downloads,
        Some(ArtifactDownloads::Ready),
        "{:?}",
        ready.warnings
    );
    assert!(f.home.join(".radicle").join(ARTIFACT_RUNNING).exists());
}

#[test]
fn a_daemon_that_never_comes_up_leaves_setup_ready_and_reports_recovery() {
    for no_startup in [true, false] {
        let f = Fixture::new();
        let bin = f.temp.path().join("weforge-tools");
        script(
            &bin.join("rad-artifact-node"),
            "if [ \"$1\" = --version ]; then echo 'rad-artifact-node 0.20.0'; exit 0; fi\nexit 1",
        );
        script(&bin.join("systemctl"), &systemctl_script(false));
        let mut request = request();
        if no_startup {
            request.no_startup = Some(true);
        }
        let mut env = f.env();
        env.artifact_wait = Duration::from_millis(500);
        let ready = run(request, &mut env).unwrap();
        assert_eq!(ready.status, "ready");
        assert_eq!(
            ready.artifact_downloads,
            Some(ArtifactDownloads::NotRunning)
        );
        let warning = ready
            .warnings
            .iter()
            .find(|w| w.contains("rad artifact node start"))
            .expect("the recovery step");
        assert!(warning.contains("artifacts/node.log"), "{warning}");
        assert_eq!(f.state()["transitions"]["ready"], "complete");
        assert!(
            !f.state().to_string().contains("rad artifact node start"),
            "the observation is reported, never journaled"
        );
        assert!(
            weforge::report::render(&ready, false).contains("\nArtifact downloads: not running\n")
        );
    }
}

#[test]
fn external_node_setup_reports_but_never_starts_the_artifact_daemon() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    let mut request = request();
    request.external_node = Some(true);
    let ready = run(request.clone(), &mut f.env()).unwrap();
    assert_eq!(
        ready.artifact_downloads,
        Some(ArtifactDownloads::NotRunning)
    );
    assert!(
        ready.warnings.iter().any(|w| w.contains("--external-node")),
        "{:?}",
        ready.warnings
    );
    assert!(!profile.join(ARTIFACT_RUNNING).exists());

    fs::write(profile.join(ARTIFACT_RUNNING), "").unwrap();
    let ready = run(request, &mut f.env()).unwrap();
    assert_eq!(ready.artifact_downloads, Some(ArtifactDownloads::Ready));
}

// Catches a missing private native repository or a premature readiness claim.
#[test]
fn private_creation_is_ready_and_owned_init_returns_the_same_repository() {
    let f = Fixture::new();
    let ready = run(request(), &mut f.env()).expect("private setup must reach readiness");
    assert_eq!(ready.status, "ready");
    assert_eq!(ready.visibility.as_deref(), Some("private"));
    let setup = f.state();
    let rid = ready.rid.as_ref().unwrap();
    let stored = f
        .home
        .join(".radicle/storage")
        .join(rid.strip_prefix("rad:").unwrap());
    assert!(stored.join("HEAD").is_file());
    let output = f.git(&stored, &["show", "refs/rad/id:embeds/radicle.json"]);
    assert!(output.status.success(), "{output:?}");
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["visibility"]["type"], "private");
    assert_eq!(doc["delegates"], serde_json::json!([setup["did"]]));
    assert_eq!(doc["threshold"], 1);
    assert!(
        doc["visibility"]["allow"].is_null() || doc["visibility"]["allow"] == serde_json::json!([])
    );
    let refs = f.git(&stored, &["show-ref"]);
    let mut env = f.env();
    env.cwd = f.parent.join("my-project");
    let resumed = run(
        SetupRequest {
            json: true,
            ..Default::default()
        },
        &mut env,
    )
    .unwrap();
    assert_eq!(ready.rid, resumed.rid);
    assert_eq!(ready.initial_commit, resumed.initial_commit);
    assert_eq!(refs.stdout, f.git(&stored, &["show-ref"]).stdout);
    assert_eq!(run(request(), &mut f.env()).unwrap().rid, ready.rid);
}

// Catches replay creating another identity/repository or mutating completed refs.
#[test]
fn private_boundaries_resume_one_rid() {
    for boundary in [
        "DocumentRecorded",
        "ScratchInitialized",
        "StorageRenamed",
        "RemoteLinked",
        "PolicySet",
        "ReadySaved",
    ] {
        let f = Fixture::new();
        let mut env = f.env();
        env.fault_hook = Some(Box::new(move |b, _| {
            if format!("{b:?}") == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        let error = run(request(), &mut env).unwrap_err();
        assert_eq!(error.code, "interrupted", "{boundary}: {error:?}");
        let before = f.state();
        let staged_inode = (boundary == "ScratchInitialized").then(|| {
            weforge::state::FileIdentity::read(&staged_repository(
                &weforge::state::load(&f.journal()).unwrap(),
            ))
            .unwrap()
        });
        let ready = run(request(), &mut f.env()).unwrap();
        assert_eq!(before["rid"], ready.rid.unwrap(), "{boundary}");
        assert_eq!(before["prepared_identity"], f.state()["prepared_identity"]);
        let storage = f.home.join(".radicle/storage");
        let repos = fs::read_dir(storage)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('z')
            })
            .count();
        assert_eq!(repos, 1, "{boundary}");
        if let Some(inode) = staged_inode {
            assert_eq!(
                weforge::state::FileIdentity::read(&stored(&f)).unwrap(),
                inode,
                "complete staging must be reused without native initialization"
            );
        }
    }
}

// Catches accidental adoption of a native repository unrelated to WeForge.
#[test]
fn init_rejects_unowned_radicle_setup_precisely() {
    let f = Fixture::new();
    let p = f.parent.join("existing");
    fs::create_dir(&p).unwrap();
    assert!(f.git(&p, &["init"]).status.success());
    assert!(
        f.git(
            &p,
            &["remote", "add", "rad", "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5"]
        )
        .status
        .success()
    );
    let mut env = f.env();
    env.cwd = p;
    let e = run(SetupRequest::default(), &mut env).unwrap_err();
    assert_eq!(e.code, "unowned_radicle_repository");
}

fn paused(boundary: &'static str) -> Fixture {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |b, _| {
        if format!("{b:?}") == boundary {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "interrupted");
    f
}
fn stored(f: &Fixture) -> std::path::PathBuf {
    f.home.join(".radicle/storage").join(
        f.state()["rid"]
            .as_str()
            .unwrap()
            .strip_prefix("rad:")
            .unwrap(),
    )
}

#[test]
fn owned_worktree_with_foreign_remote_is_rejected_before_native_storage_creation() {
    let f = paused("MarkerRemoved");
    let p = f.parent.join("my-project");
    assert!(
        f.git(
            &p,
            &["remote", "add", "rad", "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5"]
        )
        .status
        .success()
    );
    let before = fs::read(p.join(".git/config")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert!(
        f.state()["rid"].is_null(),
        "reject unrelated Radicle setup before preparing a new RID"
    );
    assert_eq!(fs::read(p.join(".git/config")).unwrap(), before);
}

#[test]
fn collision_never_adopts_or_replaces_existing_native_rid() {
    let f = paused("DocumentRecorded");
    let live = stored(&f);
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("precious"), "foreign native storage").unwrap();
    let e = run(request(), &mut f.env()).unwrap_err();
    assert_eq!(e.code, "state_conflict");
    assert!(e.message.contains("choose another name"));
    assert_eq!(
        fs::read_to_string(live.join("precious")).unwrap(),
        "foreign native storage"
    );
}

#[test]
fn storage_publication_race_never_replaces_the_foreign_winner() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, setup| {
        if format!("{b:?}") == "ScratchInitialized" {
            let live = setup
                .profile
                .as_ref()
                .unwrap()
                .join("storage")
                .join(setup.rid.as_ref().unwrap().strip_prefix("rad:").unwrap());
            fs::create_dir(&live).unwrap();
            fs::write(live.join("precious"), "winner").unwrap();
        }
        Ok(())
    }));
    assert!(run(request(), &mut env).is_err());
    assert_eq!(
        fs::read_to_string(stored(&f).join("precious")).unwrap(),
        "winner"
    );
    assert!(run(request(), &mut f.env()).is_err());
}

#[test]
fn uncertain_native_steps_without_readback_are_not_replayed() {
    for (boundary, step) in [
        ("DocumentRecorded", "native_init"),
        ("StorageRenamed", "native_link"),
        ("RemoteLinked", "native_seed"),
    ] {
        let f = paused(boundary);
        let mut setup = weforge::state::load(&f.journal()).unwrap();
        setup
            .transition(step, weforge::state::Transition::Uncertain)
            .unwrap();
        let e = run(request(), &mut f.env()).unwrap_err();
        assert_eq!(e.code, "state_conflict", "{step}");
        assert!(!weforge::state::load(&f.journal()).unwrap().complete(step));
    }
}

#[test]
fn completed_rerun_preserves_user_commits_staging_and_generated_edits() {
    let f = Fixture::new();
    let ready = run(request(), &mut f.env()).unwrap();
    let p = f.parent.join("my-project");
    fs::write(p.join("user.txt"), "new work").unwrap();
    assert!(f.git(&p, &["add", "user.txt"]).status.success());
    assert!(f.git(&p, &["commit", "-m", "user work"]).status.success());
    fs::write(p.join("README.md"), "my documentation").unwrap();
    assert!(f.git(&p, &["add", "README.md"]).status.success());
    let index = fs::read(p.join(".git/index")).unwrap();
    let head = f.git(&p, &["rev-parse", "HEAD"]).stdout;
    let refs = f.git(&stored(&f), &["show-ref"]).stdout;
    let resumed = run(request(), &mut f.env()).unwrap();
    assert_eq!(resumed.rid, ready.rid);
    assert_eq!(resumed.initial_commit, ready.initial_commit);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(f.git(&p, &["rev-parse", "HEAD"]).stdout, head);
    assert_eq!(f.git(&stored(&f), &["show-ref"]).stdout, refs);
    assert_eq!(
        fs::read_to_string(p.join("README.md")).unwrap(),
        "my documentation"
    );
}

#[test]
fn mismatched_profile_blocks_resume_before_native_effects() {
    let f = paused("DocumentRecorded");
    let mut env = f.env();
    let other = f.home.join("another-profile");
    let rad = std::env::split_paths(&f.tool_path)
        .next()
        .unwrap()
        .join("rad");
    weforge::radicle::authenticate_new(&env.processes, &rad, &other, "alice", None).unwrap();
    env.processes
        .variables
        .insert("RAD_HOME".into(), other.into_os_string());
    let before = fs::read(f.journal()).unwrap();
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert_eq!(fs::read(f.journal()).unwrap(), before);
    assert!(!stored(&f).exists());
}

#[test]
fn native_link_does_not_overwrite_conflicting_push_override() {
    let f = paused("StorageRenamed");
    let p = f.parent.join("my-project");
    assert!(
        f.git(&p, &["config", "remote.rad.push", "HEAD:refs/heads/other"])
            .status
            .success()
    );
    let before = fs::read(p.join(".git/config")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(fs::read(p.join(".git/config")).unwrap(), before);
}

#[test]
fn adopted_native_link_adds_only_owned_remote_configuration() {
    let f = Fixture::new();
    let path = independent(&f, true);
    for (key, value) in [
        ("remote.origin.url", "https://example.test/project.git"),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("remote.origin.pushurl", "ssh://example.test/project.git"),
        ("branch.topic.remote", "origin"),
        ("branch.topic.merge", "refs/heads/topic"),
        ("push.default", "current"),
        ("branch.topic.pushRemote", "origin"),
        ("remote.pushDefault", "origin"),
    ] {
        assert!(f.git(&path, &["config", key, value]).status.success());
    }
    let before = local_config(&f, &path);

    let ready = run(adoption_request(), &mut {
        let mut env = f.env();
        env.cwd = path.clone();
        env
    })
    .unwrap();
    let setup = weforge::state::load(&f.journal()).unwrap();
    let mut after = local_config(&f, &path);
    for (key, expected) in expected_adopted_remote(&setup) {
        assert_eq!(after.remove(&key), Some(expected), "{key}");
    }
    assert_eq!(
        after.remove("weforge.operation"),
        Some(vec![f.journal().to_string_lossy().into_owned()])
    );
    assert_eq!(after, before);
    assert_eq!(ready.initial_commit, setup.initial_commit);

    let config = local_config(&f, &path);
    let mut env = f.env();
    env.cwd = path.join("sub");
    let rerun = run(SetupRequest::default(), &mut env).unwrap();
    assert_eq!(rerun.rid, ready.rid);
    assert_eq!(rerun.initial_commit, ready.initial_commit);
    assert_eq!(local_config(&f, &path), config);

    let conflict = SetupRequest {
        private: Some(false),
        ..Default::default()
    };
    assert_eq!(run(conflict, &mut env).unwrap_err().code, "choice_conflict");
    assert_eq!(local_config(&f, &path), config);
}

#[test]
fn adopted_native_link_recovers_complete_readback_and_diagnoses_partial_configuration() {
    for complete in [false, true] {
        let f = Fixture::new();
        let path = independent(&f, true);
        assert!(
            f.git(&path, &["config", "push.default", "simple"])
                .status
                .success()
        );
        let mut env = f.env();
        env.cwd = path.clone();
        env.fault_hook = Some(Box::new(move |boundary, _| {
            if boundary
                == if complete {
                    Boundary::RemoteLinked
                } else {
                    Boundary::StorageRenamed
                }
            {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let setup = weforge::state::load(&f.journal()).unwrap();
        let expected = expected_adopted_remote(&setup);
        if complete {
            let ready = run(adoption_request(), &mut {
                let mut env = f.env();
                env.cwd = path.clone();
                env
            })
            .unwrap();
            assert_eq!(ready.rid, setup.rid);
            assert_eq!(
                f.git(&path, &["config", "--get", "push.default"]).stdout,
                b"simple\n"
            );
            assert_eq!(
                weforge::state::load(&f.journal()).unwrap().transitions["native_link"],
                weforge::state::Transition::Complete
            );
        } else {
            assert!(
                f.git(&path, &["config", &expected[0].0, &expected[0].1[0]])
                    .status
                    .success()
            );
            let before = local_config(&f, &path);
            let error = run(adoption_request(), &mut {
                let mut env = f.env();
                env.cwd = path.clone();
                env
            })
            .unwrap_err();
            assert_eq!(error.code, "state_conflict");
            for (key, values) in expected {
                assert!(error.message.contains(&key), "{}", error.message);
                for value in values {
                    assert!(error.message.contains(&value), "{}", error.message);
                }
            }
            assert!(error.message.contains("inspect"), "{}", error.message);
            assert!(error.message.contains("restore"), "{}", error.message);
            assert_eq!(local_config(&f, &path), before);
        }
    }
}

#[test]
fn adopted_partial_native_link_with_recorded_transition_reports_exact_recovery() {
    for transition in [
        weforge::state::Transition::Intent,
        weforge::state::Transition::Uncertain,
    ] {
        let f = Fixture::new();
        let path = independent(&f, true);
        let mut env = f.env();
        env.cwd = path.clone();
        env.fault_hook = Some(Box::new(|boundary, _| {
            if boundary == Boundary::StorageRenamed {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let mut setup = weforge::state::load(&f.journal()).unwrap();
        let expected = expected_adopted_remote(&setup);
        setup.transition("native_link", transition).unwrap();
        assert!(
            f.git(&path, &["config", &expected[0].0, &expected[0].1[0]])
                .status
                .success()
        );
        let before = local_config(&f, &path);

        let error = run(adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = path.clone();
            env
        })
        .unwrap_err();

        assert_eq!(error.code, "state_conflict", "{transition:?}");
        for (key, values) in &expected {
            assert!(error.message.contains(key), "{}", error.message);
            for value in values {
                assert!(error.message.contains(value), "{}", error.message);
            }
        }
        assert!(error.message.contains("inspect"), "{}", error.message);
        assert!(error.message.contains("restore"), "{}", error.message);
        assert_eq!(local_config(&f, &path), before);
        assert_eq!(
            weforge::state::load(&f.journal()).unwrap().transitions["native_link"],
            transition
        );
    }
}

#[test]
fn adopted_native_link_accepts_semantically_equivalent_fetch_order() {
    let f = Fixture::new();
    let path = independent(&f, true);
    let ready = run(adoption_request(), &mut {
        let mut env = f.env();
        env.cwd = path.clone();
        env
    })
    .unwrap();
    assert!(
        f.git(&path, &["config", "--unset-all", "remote.rad.fetch"])
            .status
            .success()
    );
    for value in [
        "+refs/tags/*:refs/remotes/rad/tags/*",
        "+refs/heads/*:refs/remotes/rad/*",
    ] {
        assert!(
            f.git(&path, &["config", "--add", "remote.rad.fetch", value])
                .status
                .success()
        );
    }
    let config = local_config(&f, &path);
    let mut env = f.env();
    env.cwd = path;
    let rerun = run(SetupRequest::default(), &mut env).unwrap();
    assert_eq!(rerun.rid, ready.rid);
    assert_eq!(local_config(&f, &env.cwd), config);
}

#[test]
fn adopted_ready_steps_name_the_recorded_branch_and_only_present_guidance() {
    let f = Fixture::new();
    let path = independent(&f, true);
    fs::write(path.join("CONTRIBUTING.md"), "existing\n").unwrap();
    assert!(f.git(&path, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&path, &["commit", "-m", "Existing contribution guide"])
            .status
            .success()
    );
    assert!(f.git(&path, &["rm", "CONTRIBUTING.md"]).status.success());
    let ready = run(adoption_request(), &mut {
        let mut env = f.env();
        env.cwd = path.clone();
        env
    })
    .unwrap();
    assert!(!path.join("CONTRIBUTING.md").exists());
    assert!(
        ready
            .warnings
            .iter()
            .any(|warning| warning.contains("CONTRIBUTING.md"))
    );
    assert!(
        ready
            .next_steps
            .iter()
            .any(|step| step == "git push rad HEAD:'refs/heads/topic'")
    );
    assert!(
        ready
            .next_steps
            .iter()
            .all(|step| !step.contains("CONTRIBUTING.md"))
    );
}

#[test]
fn adopted_ready_step_shell_quotes_a_significant_branch_name() {
    let f = Fixture::new();
    let path = independent(&f, true);
    let branch = "topic;echo$HOME`id`";
    assert!(f.git(&path, &["branch", "-m", branch]).status.success());

    let ready = run(adoption_request(), &mut {
        let mut env = f.env();
        env.cwd = path;
        env
    })
    .unwrap();

    assert!(
        ready
            .next_steps
            .iter()
            .any(|step| step == "git push rad HEAD:'refs/heads/topic;echo$HOME`id`'")
    );
}

#[test]
fn ready_json_and_human_report_have_complete_v1_contract() {
    let f = Fixture::new();
    let ready = run(request(), &mut f.env()).unwrap();
    let path = f.parent.join("my-project");
    let setup = f.state();
    let steps = serde_json::json!([
        format!("cd '{}'", path.display()),
        "rad .",
        "Read CONTRIBUTING.md for the contribution workflow.",
        "Run rad inspect --identity to inspect private access.",
        "Commit your changes and run git push rad to update local Radicle storage."
    ]);
    let expected = serde_json::json!({
        "schema_version": 1, "status": "ready", "path": path,
        "rid": setup["rid"], "visibility": "private", "initial_commit": setup["initial_commit"],
        "warnings": [], "error": null, "resume": null, "next_steps": steps,
        "artifact_downloads": "ready"
    });
    let json: serde_json::Value =
        serde_json::from_str(&weforge::report::render(&ready, true)).unwrap();
    assert_eq!(json, expected);
    let text = weforge::report::render(&ready, false);
    assert_eq!(
        text,
        format!(
            "Status: ready\nPath: {}\nVisibility: Private\nRID: {}\nArtifact downloads: ready\nNext: cd '{}'\nNext: rad .\nNext: Read CONTRIBUTING.md for the contribution workflow.\nNext: Run rad inspect --identity to inspect private access.\nNext: Commit your changes and run git push rad to update local Radicle storage.\n",
            path.display(),
            setup["rid"].as_str().unwrap(),
            path.display()
        )
    );
}

#[test]
fn completed_link_with_a_new_push_override_is_not_ready() {
    let f = Fixture::new();
    run(request(), &mut f.env()).unwrap();
    let p = f.parent.join("my-project");
    assert!(
        f.git(
            &p,
            &["config", "remote.rad.push", "HEAD:refs/heads/surprise"]
        )
        .status
        .success()
    );
    let config = fs::read(p.join(".git/config")).unwrap();
    let outcome = run(request(), &mut f.env());
    assert!(
        outcome.is_err(),
        "a conflicting push refspec must not report ready"
    );
    assert_eq!(fs::read(p.join(".git/config")).unwrap(), config);
}

#[test]
fn replaced_staging_parent_is_not_published() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, setup| {
        if format!("{b:?}") == "ScratchInitialized" {
            let parent = setup.profile.as_ref().unwrap().join("storage");
            let staging = parent.join(format!(".weforge-{}", setup.id));
            let saved = parent.join("saved-staging");
            fs::rename(&staging, &saved).unwrap();
            fs::create_dir(&staging).unwrap();
            let rid = setup.rid.as_ref().unwrap().strip_prefix("rad:").unwrap();
            fs::rename(saved.join(rid), staging.join(rid)).unwrap();
        }
        Ok(())
    }));
    let outcome = run(request(), &mut env);
    assert!(
        outcome.is_err(),
        "replacement staging parent must stop publication"
    );
    assert!(!stored(&f).exists());
}

#[test]
fn native_stage_never_exposes_a_public_identity() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, setup| {
        match format!("{b:?}").as_str() {
            "DocumentRecorded" => {
                let doc: serde_json::Value = serde_json::from_str(
                    setup.prepared_identity.as_ref().unwrap().as_str().unwrap(),
                )
                .unwrap();
                assert_eq!(doc["visibility"]["type"], "private");
                assert_eq!(doc["delegates"], serde_json::json!([setup.did]));
                assert_eq!(doc["threshold"], 1);
            }
            "ScratchInitialized" | "StorageRenamed" => {
                let storage = setup.profile.as_ref().unwrap().join("storage");
                let leaf = setup.rid.as_ref().unwrap().strip_prefix("rad:").unwrap();
                let root = if format!("{b:?}") == "ScratchInitialized" {
                    storage.join(format!(".weforge-{}", setup.id)).join(leaf)
                } else {
                    storage.join(leaf)
                };
                let process = weforge::process::Processes::new(&setup.home);
                let output = process
                    .git(&root, &["show", "refs/rad/id:embeds/radicle.json"])
                    .unwrap();
                assert!(output.status.success());
                let doc: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
                assert_eq!(doc["visibility"]["type"], "private");
                assert_eq!(doc["delegates"], serde_json::json!([setup.did]));
                assert_eq!(doc["threshold"], 1);
            }
            _ => {}
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap().status, "ready");
}

#[test]
fn missing_published_storage_is_not_initialized_again() {
    let f = Fixture::new();
    let ready = run(request(), &mut f.env()).unwrap();
    let live = stored(&f);
    let preserved = f.home.join("saved-native-storage");
    fs::rename(&live, &preserved).unwrap();
    let e = run(request(), &mut f.env()).unwrap_err();
    assert_eq!(e.code, "state_conflict");
    assert!(e.message.contains("Initialization will not be repeated"));
    assert_eq!(e.report().rid, ready.rid);
    assert!(!live.exists());
    assert!(preserved.join("HEAD").is_file());
}

#[test]
fn matching_native_link_to_owned_published_storage_reconciles_without_rewriting() {
    let f = paused("StorageRenamed");
    let p = f.parent.join("my-project");
    let env = f.env();
    let setup = weforge::state::load(&f.journal()).unwrap();
    let result = env
        .processes
        .execute(
            &p,
            setup.tools["rad"].to_str().unwrap(),
            &[
                "init",
                "--existing",
                setup.rid.as_deref().unwrap(),
                "--no-confirm",
                "--set-upstream",
            ],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert!(result.status.success());
    let before = fs::read(p.join(".git/config")).unwrap();
    let ready = run(request(), &mut f.env())
        .expect("matching link to owned published storage should reconcile");
    assert_eq!(ready.rid, setup.rid);
    assert_eq!(fs::read(p.join(".git/config")).unwrap(), before);
}

#[test]
fn owned_incomplete_native_staging_rebuilds_from_saved_document() {
    let f = paused("ScratchInitialized");
    let setup = weforge::state::load(&f.journal()).unwrap();
    let prepared = staged_repository(&setup);
    let key = setup
        .did
        .as_ref()
        .unwrap()
        .strip_prefix("did:key:")
        .unwrap();
    for name in [
        format!("refs/namespaces/{key}/refs/heads/main"),
        format!("refs/namespaces/{key}/refs/rad/sigrefs"),
    ] {
        assert!(
            f.git(&prepared, &["update-ref", "-d", &name])
                .status
                .success()
        );
    }
    assert!(!stored(&f).exists());
    let resumed = run(request(), &mut f.env());
    assert!(
        resumed.is_ok(),
        "owned incomplete staging must rebuild: {}",
        resumed.unwrap_err().message
    );
    let after = weforge::state::load(&f.journal()).unwrap();
    let old = setup.native_directory.as_ref().unwrap();
    let backup = prepared
        .parent()
        .unwrap()
        .join(format!(".incomplete-{}-{}", old.device, old.inode));
    assert_eq!(&weforge::state::FileIdentity::read(&backup).unwrap(), old);
    assert_ne!(after.native_directory, setup.native_directory);
    assert_eq!(after.rid, setup.rid);
    assert_eq!(after.prepared_identity, setup.prepared_identity);
    assert_eq!(after.initial_commit, setup.initial_commit);
    let branch = format!("refs/namespaces/{key}/refs/heads/main");
    let readback = f.git(&stored(&f), &["rev-parse", &branch]);
    assert_eq!(
        String::from_utf8(readback.stdout).unwrap().trim(),
        setup.initial_commit.unwrap()
    );
}

fn staged_repository(setup: &weforge::state::Setup) -> std::path::PathBuf {
    setup
        .profile
        .as_ref()
        .unwrap()
        .join("storage")
        .join(format!(".weforge-{}", setup.id))
        .join(setup.rid.as_ref().unwrap().strip_prefix("rad:").unwrap())
}

#[test]
fn trustworthy_native_effects_retain_intent_until_readback() {
    use std::sync::{Arc, Mutex};
    let observed = Arc::new(Mutex::new(Vec::new()));
    let evidence = observed.clone();
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |b, setup| {
        let step = match format!("{b:?}").as_str() {
            "ScratchInitialized" => "native_init",
            "StorageRenamed" => "native_publish",
            "RemoteLinked" => "native_link",
            "PolicySet" => "native_seed",
            _ => return Ok(()),
        };
        let durable = weforge::state::load(&setup.journal()).unwrap();
        evidence
            .lock()
            .unwrap()
            .push((step.to_owned(), durable.transitions[step]));
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap().status, "ready");
    let intent = weforge::state::Transition::Intent;
    assert_eq!(
        *observed.lock().unwrap(),
        vec![
            ("native_init".into(), intent),
            ("native_publish".into(), intent),
            ("native_link".into(), intent),
            ("native_seed".into(), intent),
        ]
    );
    let setup = weforge::state::load(&f.journal()).unwrap();
    for step in [
        "native_init",
        "native_publish",
        "native_link",
        "native_seed",
    ] {
        assert!(setup.complete(step));
    }
}

#[test]
fn native_initialization_interruptions_rebuild_only_recorded_owned_storage() {
    for boundary in ["NativeDirectoryPrepared", "NativeIdentityInitialized"] {
        let f = paused(boundary);
        let before = weforge::state::load(&f.journal()).unwrap();
        let prepared = staged_repository(&before);
        assert_eq!(
            before.transitions["native_init"],
            weforge::state::Transition::Uncertain
        );
        assert_eq!(
            before.native_directory,
            Some(weforge::state::FileIdentity::read(&prepared).unwrap())
        );
        let ready = run(request(), &mut f.env()).unwrap();
        assert_eq!(ready.rid, before.rid);
        assert_eq!(ready.initial_commit, before.initial_commit);
        assert_eq!(
            f.state()["prepared_identity"],
            before.prepared_identity.unwrap()
        );
    }
}

#[test]
fn interrupted_native_effects_record_uncertain_and_resume_by_readback() {
    for (boundary, step) in [
        ("ScratchInitialized", "native_init"),
        ("StorageRenamed", "native_publish"),
        ("RemoteLinked", "native_link"),
        ("PolicySet", "native_seed"),
    ] {
        let f = paused(boundary);
        assert_eq!(f.state()["transitions"][step], "uncertain", "{step}");
        assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
        assert_eq!(f.state()["transitions"][step], "complete", "{step}");
    }
}

#[test]
fn unsuccessful_native_link_is_uncertain_and_requires_complete_readback() {
    use std::os::unix::fs::PermissionsExt;
    for perform_effect in [false, true] {
        let f = paused("StorageRenamed");
        let tool = f.temp.path().join("weforge-tools/rad");
        let original = tool.with_file_name("rad-original");
        fs::rename(&tool, &original).unwrap();
        fs::write(
            &tool,
            format!(
                "#!/bin/sh\nif [ \"$1\" = init ]; then\n {}\n exit 7\nfi\nexec '{}' \"$@\"\n",
                if perform_effect {
                    format!("'{}' \"$@\"", original.display())
                } else {
                    ":".into()
                },
                original.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        let mut env = f.env();
        env.fault_hook = Some(Box::new(|b, setup| {
            if format!("{b:?}") == "RemoteLinked" {
                assert_eq!(
                    weforge::state::load(&setup.journal()).unwrap().transitions["native_link"],
                    weforge::state::Transition::Uncertain
                );
            }
            Ok(())
        }));
        let outcome = run(request(), &mut env);
        fs::rename(&original, &tool).unwrap();
        if perform_effect {
            assert_eq!(outcome.unwrap().status, "ready");
            assert_eq!(f.state()["transitions"]["native_link"], "complete");
        } else {
            assert_eq!(outcome.unwrap_err().code, "state_conflict");
            assert_eq!(f.state()["transitions"]["native_link"], "uncertain");
            assert_eq!(
                run(request(), &mut f.env()).unwrap_err().code,
                "state_conflict"
            );
        }
    }
}

#[test]
fn staging_rebuild_preserves_and_rejects_unknown_replaced_or_changed_state() {
    for kind in [
        "foreign-file",
        "replaced-inode",
        "changed-commit",
        "unrecorded-owner",
    ] {
        let f = paused("NativeIdentityInitialized");
        let mut setup = weforge::state::load(&f.journal()).unwrap();
        let prepared = staged_repository(&setup);
        match kind {
            "foreign-file" => fs::write(prepared.join("precious"), "user content").unwrap(),
            "replaced-inode" => {
                fs::rename(&prepared, prepared.with_extension("saved")).unwrap();
                fs::create_dir(&prepared).unwrap();
                fs::write(prepared.join("precious"), "replacement").unwrap();
            }
            "changed-commit" => {
                let p = f.parent.join("my-project");
                assert!(
                    f.git(&p, &["commit", "--allow-empty", "-m", "later user work"])
                        .status
                        .success()
                );
                let key = setup
                    .did
                    .as_ref()
                    .unwrap()
                    .strip_prefix("did:key:")
                    .unwrap();
                let spec = format!("HEAD:refs/namespaces/{key}/refs/heads/main");
                assert!(
                    f.git(&prepared, &["fetch", p.to_str().unwrap(), &spec])
                        .status
                        .success()
                );
            }
            _ => {
                setup.native_directory = None;
                setup.save().unwrap();
            }
        }
        let before = weforge::state::FileIdentity::read(&prepared).unwrap();
        assert_eq!(
            run(request(), &mut f.env()).unwrap_err().code,
            "state_conflict",
            "{kind}"
        );
        assert_eq!(
            weforge::state::FileIdentity::read(&prepared).unwrap(),
            before
        );
        assert!(!stored(&f).exists());
        if kind == "foreign-file" {
            assert_eq!(
                fs::read_to_string(prepared.join("precious")).unwrap(),
                "user content"
            );
        }
    }
}

#[test]
fn owned_partial_native_directory_without_refs_rebuilds() {
    let f = paused("NativeDirectoryPrepared");
    let before = weforge::state::load(&f.journal()).unwrap();
    let prepared = staged_repository(&before);
    // A killed native init may have made object/refs directories before HEAD.
    fs::create_dir(prepared.join("objects")).unwrap();
    fs::create_dir(prepared.join("refs")).unwrap();
    let outcome = run(request(), &mut f.env());
    assert!(
        outcome.is_ok(),
        "owned pre-identity partial directory must rebuild: {}",
        outcome.unwrap_err().message
    );
    assert_eq!(f.state()["rid"], before.rid.unwrap());
    assert_eq!(
        f.state()["prepared_identity"],
        before.prepared_identity.unwrap()
    );
}
