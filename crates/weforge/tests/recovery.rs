#![allow(clippy::unwrap_used)]

mod support;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::{Arc, Barrier},
};
use support::*;
use weforge::{
    report::Error,
    scaffold,
    setup::{Boundary, run},
    state::{self, Choices, Setup},
};

fn text(out: std::process::Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .into()
}

fn default_scaffold_operation(f: &Fixture, root: &std::path::Path) -> Setup {
    let mut request = adoption_request();
    request.no_update_existing = None;
    let branch = text(f.git(root, &["branch", "--show-current"]));
    let head = text(f.git(root, &["rev-parse", "HEAD"]));
    let setup = Setup::adopt(
        root,
        f.home.clone(),
        Choices::from_request(&request),
        branch,
        Some(head),
    )
    .unwrap();
    state::private_dir(setup.journal().parent().unwrap()).unwrap();
    setup.save().unwrap();
    setup
}

fn default_adoption_request() -> weforge::cli::SetupRequest {
    let mut request = adoption_request();
    request.no_update_existing = None;
    request
}

#[test]
fn a_record_with_retired_tool_transitions_still_resumes() {
    let f = Fixture::new();
    let mut request = request();
    request.no_startup = Some(true);
    assert_eq!(run(request.clone(), &mut f.env()).unwrap().status, "ready");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(f.journal()).unwrap()).unwrap();
    journal["transitions"]["tools_install"] = "uncertain".into();
    journal["transitions"]["system_prerequisites"] = "uncertain".into();
    state::atomic_write(&f.journal(), &serde_json::to_vec_pretty(&journal).unwrap()).unwrap();

    assert_eq!(run(request, &mut f.env()).unwrap().status, "ready");
    let after = f.state();
    assert_eq!(after["transitions"]["tools"], "complete");
    assert_eq!(
        after["transitions"]["tools_install"], "uncertain",
        "retired transitions are left exactly as recorded"
    );
}
#[test]
fn foreign_directory_file_and_symlink_are_preserved() {
    for kind in ["dir", "file", "symlink"] {
        let f = Fixture::new();
        let target = f.parent.join("my-project");
        match kind {
            "dir" => {
                fs::create_dir(&target).unwrap();
                fs::write(target.join("precious"), "keep").unwrap();
            }
            "file" => fs::write(&target, "keep").unwrap(),
            _ => symlink(&f.home, &target).unwrap(),
        }
        assert_eq!(
            run(request(), &mut f.env()).unwrap_err().code,
            "existing_path"
        );
        match kind {
            "dir" => assert_eq!(fs::read_to_string(target.join("precious")).unwrap(), "keep"),
            "file" => assert_eq!(fs::read_to_string(target).unwrap(), "keep"),
            _ => assert_eq!(fs::read_link(target).unwrap(), f.home),
        }
    }
}
#[test]
fn every_ownership_boundary_resumes_same_operation() {
    for boundary in [
        Boundary::IntentSaved,
        Boundary::DirectoryPrepared,
        Boundary::DirectoryPublished,
        Boundary::PublicationSaved,
        Boundary::GitCreated,
        Boundary::PointerInstalled,
        Boundary::MarkerRemoved,
    ] {
        let f = Fixture::new();
        let mut env = f.env();
        env.fault_hook = Some(Box::new(move |b, _| {
            if b == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(request(), &mut env).unwrap_err().code,
            "interrupted",
            "{boundary:?}"
        );
        let before = f.state();
        let omitted = weforge::cli::SetupRequest {
            name: Some("my-project".into()),
            json: true,
            ..Default::default()
        };
        assert_eq!(
            run(omitted, &mut f.env()).unwrap().status,
            "ready",
            "{boundary:?}"
        );
        let after = f.state();
        assert_eq!(before["id"], after["id"]);
        assert_eq!(after["branch"], "main");
        assert!(f.parent.join("my-project/.git").is_dir());
        assert!(!f.parent.join("my-project/.weforge-owner").exists());
        assert_eq!(
            fs::metadata(f.journal()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(f.journal().parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}
#[test]
fn branch_and_policy_are_retained_and_init_follows_pointer() {
    let f = Fixture::new();
    fs::write(
        f.home.join(".gitconfig"),
        "[init]\n defaultBranch = trunk\n",
    )
    .unwrap();
    let mut req = request();
    req.no_commit = Some(true);
    req.external_node = Some(true);
    assert_eq!(
        run(req, &mut f.env()).unwrap_err().code,
        "missing_prerequisite"
    );
    assert_eq!(f.state()["branch"], "trunk");
    assert_eq!(f.state()["policy"]["no_commit"], true);
    assert_eq!(f.state()["policy"]["no_startup"], true);
    fs::write(
        f.home.join(".gitconfig"),
        "[init]\n defaultBranch = changed\n",
    )
    .unwrap();
    let target = f.parent.join("my-project");
    fs::create_dir(target.join("sub")).unwrap();
    let out = f
        .command()
        .current_dir(target.join("sub"))
        .args(["init", "--json"])
        .output()
        .unwrap();
    json(&out, 1, "missing_prerequisite");
    assert_eq!(f.state()["branch"], "trunk");
    let mut conflict = request();
    conflict.no_commit = Some(false);
    assert_eq!(
        run(conflict, &mut f.env()).unwrap_err().code,
        "choice_conflict"
    );
    let mut conflict = request();
    conflict.alias = Some("bob".into());
    assert_eq!(
        run(conflict, &mut f.env()).unwrap_err().code,
        "choice_conflict"
    );
}
#[test]
fn malformed_or_unknown_journal_is_preserved() {
    for bytes in [b"broken".as_slice(), b"{\"schema_version\":999}"] {
        let f = Fixture::new();
        assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
        let journal = f.journal();
        fs::write(&journal, bytes).unwrap();
        assert_eq!(
            run(request(), &mut f.env()).unwrap_err().code,
            "state_conflict"
        );
        assert_eq!(fs::read(journal).unwrap(), bytes);
    }
}

#[test]
fn schema_two_actions_load_without_changing_schema_one_meaning_and_reject_tampering() {
    let created = Fixture::new();
    assert_eq!(run(request(), &mut created.env()).unwrap().status, "ready");
    let created_op = state::load(&created.journal()).unwrap();
    assert_eq!(created_op.schema_version, 1);
    assert!(
        serde_json::to_value(&created_op).unwrap()["scaffold"]["README.md"]
            .get("action")
            .is_none()
    );

    let adopted = Fixture::new();
    let root = independent(&adopted, true);
    let branch = text(adopted.git(&root, &["branch", "--show-current"]));
    let head = text(adopted.git(&root, &["rev-parse", "HEAD"]));
    let old = Setup::adopt(
        &root,
        adopted.home.clone(),
        Choices::from_request(&adoption_request()),
        branch,
        Some(head),
    )
    .unwrap();
    state::private_dir(old.journal().parent().unwrap()).unwrap();
    old.save().unwrap();
    assert_eq!(state::load(&old.journal()).unwrap().schema_version, 1);

    fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
    assert!(
        adopted
            .git(&root, &["add", "CONTRIBUTING.md"])
            .status
            .success()
    );
    assert!(
        adopted
            .git(&root, &["commit", "-m", "Existing guide"])
            .status
            .success()
    );
    let mut setup = default_scaffold_operation(&adopted, &root);
    let mut env = adopted.env();
    env.cwd = root.clone();
    scaffold::ensure(&mut setup, &mut env).unwrap();
    assert_eq!(state::load(&setup.journal()).unwrap().schema_version, 2);
    let original = fs::read(setup.journal()).unwrap();
    let original_json: serde_json::Value = serde_json::from_slice(&original).unwrap();
    for mutation in ["version", "action", "evidence"] {
        let mut value = original_json.clone();
        match mutation {
            "version" => value["schema_version"] = 99.into(),
            "action" => value["scaffold"]["CONTRIBUTING.md"]["action"] = "merge".into(),
            _ => value["scaffold"]["CONTRIBUTING.md"]["append"]["suffix_digest"] = "wrong".into(),
        }
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        fs::write(setup.journal(), &bytes).unwrap();
        let error = state::load(&setup.journal()).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{mutation}: {error:?}");
        assert!(
            error.message.contains("compatible")
                || error.message.contains("Malformed")
                || error.message.contains("unsupported"),
            "{mutation}: {}",
            error.message
        );
        assert_eq!(fs::read(setup.journal()).unwrap(), bytes);
    }
    fs::write(setup.journal(), original).unwrap();
}

#[test]
fn schema_two_uncertain_create_rejects_committed_non_guidance_without_rewriting_evidence() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let mut setup = default_scaffold_operation(&f, &root);
    let mut env = f.env();
    env.cwd = root.clone();
    let mut writes = 0;
    env.fault_hook = Some(Box::new(move |boundary, _| {
        if boundary == Boundary::ScaffoldWritten {
            writes += 1;
            if writes == 2 {
                return Err(Error::interrupted());
            }
        }
        Ok(())
    }));
    assert_eq!(
        scaffold::ensure(&mut setup, &mut env).unwrap_err().code,
        "interrupted"
    );
    let recorded = state::load(&setup.journal()).unwrap();
    let content = recorded.scaffold["CONTRIBUTING.md"].content.clone();
    let digest = recorded.scaffold["CONTRIBUTING.md"].digest.clone();

    fs::write(root.join("CONTRIBUTING.md"), "unrelated owner notes\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Invalid manual resolution"])
            .status
            .success()
    );
    let mut resumed = state::load(&setup.journal()).unwrap();
    let mut resumed_env = f.env();
    resumed_env.cwd = root.clone();

    let error = scaffold::ensure(&mut resumed, &mut resumed_env).unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("CONTRIBUTING.md"), "{error}");
    let preserved = state::load(&setup.journal()).unwrap();
    assert_eq!(preserved.scaffold["CONTRIBUTING.md"].content, content);
    assert_eq!(preserved.scaffold["CONTRIBUTING.md"].digest, digest);
    assert!(
        preserved.scaffold["CONTRIBUTING.md"]
            .manual_resolution
            .is_none()
    );
}

#[test]
fn schema_two_manual_commit_requires_document_guidance_and_the_canonical_shared_skill() {
    for path in [
        "CONTRIBUTING.md",
        "AGENTS.md",
        "CLAUDE.md",
        ".agents/skills/weforge-radicle/SKILL.md",
    ] {
        let f = Fixture::new();
        let root = independent(&f, true);
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(|boundary, _| {
            if boundary == Boundary::ScaffoldComplete {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(default_adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        fs::write(root.join(path), "unrelated owner replacement\n").unwrap();
        assert!(
            f.git(
                &root,
                &[
                    "add",
                    "README.md",
                    "CONTRIBUTING.md",
                    "AGENTS.md",
                    "CLAUDE.md",
                    ".agents",
                    ".claude",
                ],
            )
            .status
            .success()
        );
        assert!(
            f.git(&root, &["commit", "-m", "Invalid setup resolution"])
                .status
                .success()
        );

        let error = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        })
        .unwrap_err();

        assert_eq!(error.code, "state_conflict", "{path}: {error}");
        assert_eq!(
            fs::read_to_string(root.join(path)).unwrap(),
            "unrelated owner replacement\n",
            "{path}"
        );
        assert!(f.state()["initial_commit"].is_null(), "{path}");
    }
}

#[test]
fn shorter_nested_claude_fences_do_not_satisfy_manual_append_resolution() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CLAUDE.md"), "owner instructions\n").unwrap();
    assert!(f.git(&root, &["add", "CLAUDE.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing Claude guide"])
            .status
            .success()
    );
    let mut setup = default_scaffold_operation(&f, &root);
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::BeforeScaffoldAppend {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        scaffold::ensure(&mut setup, &mut env).unwrap_err().code,
        "interrupted"
    );
    let fenced = "````markdown\n```\n@AGENTS.md\n```\n````\n";
    fs::write(root.join("CLAUDE.md"), fenced).unwrap();
    assert!(f.git(&root, &["add", "CLAUDE.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Fenced import example"])
            .status
            .success()
    );
    let mut resumed = state::load(&setup.journal()).unwrap();
    let mut resumed_env = f.env();
    resumed_env.cwd = root.clone();

    let error = scaffold::ensure(&mut resumed, &mut resumed_env).unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("CLAUDE.md"), "{error}");
    assert!(error.message.contains("manually commit"), "{error}");
    assert!(resumed.scaffold["CLAUDE.md"].manual_resolution.is_none());
    assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), fenced);
}

#[test]
fn append_fault_boundaries_never_duplicate_or_replay_an_uncertain_write() {
    for boundary in [Boundary::BeforeScaffoldAppend, Boundary::ScaffoldWritten] {
        for ordinal in 1..=3 {
            let f = Fixture::new();
            let root = independent(&f, true);
            fs::write(root.join("README.md"), "owner readme\n").unwrap();
            for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
                fs::write(root.join(path), format!("owner {path}\n")).unwrap();
            }
            assert!(f.git(&root, &["add", "."]).status.success());
            assert!(
                f.git(&root, &["commit", "-m", "Existing guides"])
                    .status
                    .success()
            );
            let mut setup = default_scaffold_operation(&f, &root);
            let mut env = f.env();
            env.cwd = root.clone();
            let mut observed_appends = 0;
            env.fault_hook = Some(Box::new(move |observed, _| {
                if observed == boundary {
                    observed_appends += 1;
                    if observed_appends == ordinal {
                        return Err(Error::interrupted());
                    }
                }
                Ok(())
            }));
            assert_eq!(
                scaffold::ensure(&mut setup, &mut env).unwrap_err().code,
                "interrupted",
                "{boundary:?} append {ordinal}"
            );
            let target = ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"][ordinal - 1];
            let after_fault = fs::read_to_string(root.join(target)).unwrap();
            let mut resumed = state::load(&setup.journal()).unwrap();
            let mut resume_env = f.env();
            resume_env.cwd = root.clone();
            let result = scaffold::ensure(&mut resumed, &mut resume_env);
            if boundary == Boundary::BeforeScaffoldAppend {
                let error = result.unwrap_err();
                assert_eq!(error.code, "state_conflict");
                assert!(error.message.contains(target));
                assert!(error.message.contains("uncertain"));
                assert_eq!(after_fault, format!("owner {target}\n"));
            } else {
                result.unwrap();
                for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
                    let evidence = resumed.scaffold[path].append.as_ref().unwrap();
                    let bytes = fs::read(root.join(path)).unwrap();
                    assert_eq!(bytes, evidence.working_after.as_bytes(), "{path}");
                    assert_eq!(
                        bytes
                            .windows(evidence.suffix.len())
                            .filter(|window| *window == evidence.suffix.as_bytes())
                            .count(),
                        1,
                        "{path} after {boundary:?} append {ordinal}"
                    );
                    assert_eq!(
                        resumed.scaffold[path].transition,
                        state::Transition::Complete
                    );
                }
            }
        }
    }
}

#[test]
fn append_boundary_resumption_reuses_operation_setup_commit_and_rid() {
    for boundary in [Boundary::BeforeScaffoldAppend, Boundary::ScaffoldWritten] {
        for ordinal in 1..=3 {
            let f = Fixture::new();
            let root = independent(&f, true);
            fs::write(root.join("README.md"), "owner readme\n").unwrap();
            for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
                fs::write(root.join(path), format!("owner {path}\n")).unwrap();
            }
            assert!(f.git(&root, &["add", "."]).status.success());
            assert!(
                f.git(&root, &["commit", "-m", "Existing guides"])
                    .status
                    .success()
            );
            let starting_head = text(f.git(&root, &["rev-parse", "HEAD"]));
            let mut env = f.env();
            env.cwd = root.clone();
            let mut observed_appends = 0;
            env.fault_hook = Some(Box::new(move |observed, _| {
                if observed == boundary {
                    observed_appends += 1;
                    if observed_appends == ordinal {
                        return Err(Error::interrupted());
                    }
                }
                Ok(())
            }));

            assert_eq!(
                run(default_adoption_request(), &mut env).unwrap_err().code,
                "interrupted",
                "{boundary:?} append {ordinal}"
            );
            let interrupted = state::load(&f.journal()).unwrap();
            let operation_id = interrupted.id.clone();
            if boundary == Boundary::BeforeScaffoldAppend {
                let target = ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"][ordinal - 1];
                let error = run(default_adoption_request(), &mut {
                    let mut env = f.env();
                    env.cwd = root.clone();
                    env
                })
                .unwrap_err();
                assert_eq!(error.code, "state_conflict");
                assert!(error.message.contains(target));
                for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
                    let evidence = interrupted.scaffold[path].append.as_ref().unwrap();
                    fs::write(root.join(path), &evidence.working_after).unwrap();
                }
                assert!(
                    f.git(&root, &["add", "CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"],)
                        .status
                        .success()
                );
                assert!(
                    f.git(&root, &["commit", "-m", "Resolve append guidance"])
                        .status
                        .success()
                );
            }

            let ready = run(default_adoption_request(), &mut {
                let mut env = f.env();
                env.cwd = root.clone();
                env
            })
            .unwrap_or_else(|failure| panic!("{boundary:?} append {ordinal} resume: {failure}"));

            let completed = state::load(&f.journal()).unwrap();
            assert_eq!(completed.id, operation_id);
            assert_eq!(completed.rid, ready.rid);
            assert!(ready.rid.is_some());
            assert_eq!(completed.initial_commit, ready.initial_commit);
            assert_eq!(
                text(f.git(&root, &["rev-parse", "HEAD"])),
                ready.initial_commit.clone().unwrap()
            );
            let subjects = text(f.git(
                &root,
                &["log", "--format=%s", &format!("{starting_head}..HEAD")],
            ));
            assert_eq!(
                subjects
                    .lines()
                    .filter(|subject| *subject == "chore: initialize WeForge collaboration")
                    .count(),
                1,
                "{boundary:?} append {ordinal}: {subjects}"
            );
            for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
                let evidence = completed.scaffold[path].append.as_ref().unwrap();
                let content = fs::read_to_string(root.join(path)).unwrap();
                assert_eq!(content.matches(&evidence.suffix).count(), 1, "{path}");
            }
        }
    }
}

#[test]
fn partial_append_can_be_manually_resolved_and_later_work_is_preserved() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing guide"])
            .status
            .success()
    );
    let mut setup = default_scaffold_operation(&f, &root);
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::BeforeScaffoldAppend {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        scaffold::ensure(&mut setup, &mut env).unwrap_err().code,
        "interrupted"
    );
    let evidence = setup.scaffold["CONTRIBUTING.md"].append.clone().unwrap();
    let partial = format!(
        "{}{}",
        evidence.working_before,
        &evidence.suffix[..evidence.suffix.len() / 2]
    );
    fs::write(root.join("CONTRIBUTING.md"), &partial).unwrap();
    let mut resumed = state::load(&setup.journal()).unwrap();
    let mut resume_env = f.env();
    resume_env.cwd = root.clone();
    let error = scaffold::ensure(&mut resumed, &mut resume_env).unwrap_err();
    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("CONTRIBUTING.md"));
    assert!(error.message.contains("uncertain"));
    assert!(error.message.contains("exact recorded result"));
    assert!(error.message.contains("manually commit"));
    assert!(error.message.contains("rerun weforge init"));
    assert_eq!(
        fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap(),
        partial
    );

    fs::write(root.join("CONTRIBUTING.md"), &evidence.working_after).unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Resolve required guidance"])
            .status
            .success()
    );
    let resolution = text(f.git(&root, &["rev-parse", "HEAD"]));
    let later = format!("{}later uncommitted owner edit\n", evidence.working_after);
    fs::write(root.join("CONTRIBUTING.md"), &later).unwrap();

    let mut resolved = state::load(&setup.journal()).unwrap();
    let mut resolved_env = f.env();
    resolved_env.cwd = root.clone();
    scaffold::ensure(&mut resolved, &mut resolved_env).unwrap();

    assert_eq!(
        resolved.scaffold["CONTRIBUTING.md"]
            .manual_resolution
            .as_deref(),
        Some(resolution.as_str())
    );
    assert_eq!(
        fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap(),
        later
    );
    fs::write(root.join("later-commit.txt"), "later committed work\n").unwrap();
    assert!(f.git(&root, &["add", "later-commit.txt"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Later user history"])
            .status
            .success()
    );
    let mut descendant = state::load(&setup.journal()).unwrap();
    let mut descendant_env = f.env();
    descendant_env.cwd = root.clone();
    scaffold::ensure(&mut descendant, &mut descendant_env).unwrap();
    assert_eq!(
        descendant.scaffold["CONTRIBUTING.md"]
            .manual_resolution
            .as_deref(),
        Some(resolution.as_str())
    );
    assert_eq!(
        fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap(),
        later
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn append_write_races_preserve_bytes_and_accept_explicit_manual_resolution() {
    for kind in ["deletion", "inode", "hard-link", "unsafe-ancestor"] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let mut setup = default_scaffold_operation(&f, &root);
        let moved_root = f.parent.join("my-project-before-race");
        let foreign_root = f.parent.join("foreign-root");
        let hook_root = root.clone();
        let hook_moved_root = moved_root.clone();
        let hook_foreign_root = foreign_root.clone();
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(move |boundary, _| {
            if boundary != Boundary::BeforeScaffoldAppend {
                return Ok(());
            }
            let target = hook_root.join("CONTRIBUTING.md");
            match kind {
                "deletion" => fs::remove_file(target).unwrap(),
                "inode" => {
                    let replacement = hook_root.join("replacement-guide");
                    fs::write(&replacement, "owner guide\n").unwrap();
                    fs::rename(replacement, target).unwrap();
                }
                "hard-link" => {
                    fs::hard_link(&target, hook_root.join("linked-guide")).unwrap();
                }
                "unsafe-ancestor" => {
                    fs::rename(&hook_root, &hook_moved_root).unwrap();
                    fs::create_dir(&hook_foreign_root).unwrap();
                    fs::write(hook_foreign_root.join("CONTRIBUTING.md"), "foreign guide\n")
                        .unwrap();
                    symlink(&hook_foreign_root, &hook_root).unwrap();
                }
                _ => unreachable!(),
            }
            Ok(())
        }));

        let error = scaffold::ensure(&mut setup, &mut env).unwrap_err();

        assert_eq!(error.code, "state_conflict", "{kind}: {error}");
        assert!(error.message.contains("CONTRIBUTING.md"), "{kind}: {error}");
        let difference = match kind {
            "deletion" => "could not be reopened safely",
            "inode" | "hard-link" => "identity or mode changed",
            "unsafe-ancestor" => "ancestor",
            _ => unreachable!(),
        };
        assert!(error.message.contains(difference), "{kind}: {error}");
        assert!(error.message.contains("manually commit"), "{kind}: {error}");
        assert!(
            error.message.contains("rerun weforge init"),
            "{kind}: {error}"
        );
        match kind {
            "deletion" => assert!(!root.join("CONTRIBUTING.md").exists()),
            "inode" => assert_eq!(
                fs::read(root.join("CONTRIBUTING.md")).unwrap(),
                b"owner guide\n"
            ),
            "hard-link" => {
                assert_eq!(
                    fs::read(root.join("CONTRIBUTING.md")).unwrap(),
                    b"owner guide\n"
                );
                assert_eq!(
                    fs::read(root.join("linked-guide")).unwrap(),
                    b"owner guide\n"
                );
            }
            "unsafe-ancestor" => {
                assert_eq!(
                    fs::read(foreign_root.join("CONTRIBUTING.md")).unwrap(),
                    b"foreign guide\n"
                );
                assert_eq!(
                    fs::read(moved_root.join("CONTRIBUTING.md")).unwrap(),
                    b"owner guide\n"
                );
                fs::remove_file(&root).unwrap();
                fs::rename(&moved_root, &root).unwrap();
            }
            _ => unreachable!(),
        }

        let evidence = state::load(&setup.journal()).unwrap().scaffold["CONTRIBUTING.md"]
            .append
            .clone()
            .unwrap();
        if kind == "hard-link" {
            fs::remove_file(root.join("linked-guide")).unwrap();
        }
        fs::write(root.join("CONTRIBUTING.md"), &evidence.working_after).unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Resolve required guidance"])
                .status
                .success()
        );
        let resolution = text(f.git(&root, &["rev-parse", "HEAD"]));
        let mut resumed = state::load(&setup.journal()).unwrap();
        let mut resume_env = f.env();
        resume_env.cwd = root.clone();

        scaffold::ensure(&mut resumed, &mut resume_env).unwrap();

        assert_eq!(
            resumed.scaffold["CONTRIBUTING.md"]
                .manual_resolution
                .as_deref(),
            Some(resolution.as_str()),
            "{kind}"
        );
        assert_eq!(
            fs::read(root.join("CONTRIBUTING.md")).unwrap(),
            evidence.working_after.as_bytes(),
            "{kind}"
        );
        assert_eq!(
            evidence
                .working_after
                .matches(evidence.suffix.as_str())
                .count(),
            1,
            "{kind}"
        );
    }
}

#[test]
fn manual_append_resolution_requires_exactly_one_guidance_section_and_expected_mode() {
    for kind in ["duplicate", "wrong-mode"] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let mut setup = default_scaffold_operation(&f, &root);
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(|boundary, _| {
            if boundary == Boundary::BeforeScaffoldAppend {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            scaffold::ensure(&mut setup, &mut env).unwrap_err().code,
            "interrupted"
        );
        let evidence = setup.scaffold["CONTRIBUTING.md"].append.clone().unwrap();
        let committed = if kind == "duplicate" {
            format!("{}{}", evidence.working_after, evidence.suffix)
        } else {
            evidence.working_after
        };
        fs::write(root.join("CONTRIBUTING.md"), committed).unwrap();
        if kind == "wrong-mode" {
            fs::set_permissions(
                root.join("CONTRIBUTING.md"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Invalid manual resolution"])
                .status
                .success()
        );

        let mut resumed = state::load(&setup.journal()).unwrap();
        let mut resume_env = f.env();
        resume_env.cwd = root.clone();
        let error = scaffold::ensure(&mut resumed, &mut resume_env).unwrap_err();

        assert_eq!(error.code, "state_conflict", "{kind}: {error:?}");
        assert!(
            resumed.scaffold["CONTRIBUTING.md"]
                .manual_resolution
                .is_none(),
            "{kind}"
        );
    }
}

#[test]
fn complete_append_rejects_an_unrecorded_later_working_result() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing guide"])
            .status
            .success()
    );
    let mut setup = default_scaffold_operation(&f, &root);
    let mut env = f.env();
    env.cwd = root.clone();
    scaffold::ensure(&mut setup, &mut env).unwrap();
    fs::write(root.join("CONTRIBUTING.md"), "later replacement\n").unwrap();

    let mut resumed = state::load(&setup.journal()).unwrap();
    let mut resume_env = f.env();
    resume_env.cwd = root.clone();
    let error = scaffold::ensure(&mut resumed, &mut resume_env).unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("recorded append result"));
    assert_eq!(
        fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap(),
        "later replacement\n"
    );
}

#[test]
fn recorded_setup_candidate_defers_append_recovery_to_task_two_evidence() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing guide"])
            .status
            .success()
    );
    let parent = text(f.git(&root, &["rev-parse", "HEAD"]));
    let mut setup = default_scaffold_operation(&f, &root);
    let mut env = f.env();
    env.cwd = root.clone();
    scaffold::ensure(&mut setup, &mut env).unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Simulated setup candidate"])
            .status
            .success()
    );
    let candidate = text(f.git(&root, &["rev-parse", "HEAD"]));
    setup.commit_transaction = Some(state::CommitTransaction {
        parent: Some(parent),
        candidate,
        old_index_digest: None,
        new_index_digest: scaffold::digest(b"candidate-index"),
        new_index: b"candidate-index".to_vec(),
    });
    setup.save().unwrap();
    fs::write(root.join("CONTRIBUTING.md"), "later work after candidate\n").unwrap();

    let mut resumed = state::load(&setup.journal()).unwrap();
    let mut resume_env = f.env();
    resume_env.cwd = root.clone();
    scaffold::ensure(&mut resumed, &mut resume_env).unwrap();

    assert!(
        resumed.scaffold["CONTRIBUTING.md"]
            .manual_resolution
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap(),
        "later work after candidate\n"
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn append_candidate_and_ref_publication_resume_with_recorded_three_view_evidence() {
    for boundary in [
        Boundary::CommitPrepared,
        Boundary::RefPublished,
        Boundary::IndexPublished,
    ] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let parent = text(f.git(&root, &["rev-parse", "HEAD"]));
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(move |observed, _| {
            if observed == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));

        let error = run(default_adoption_request(), &mut env).unwrap_err();

        assert_eq!(error.code, "interrupted", "{boundary:?}");
        let interrupted = state::load(&f.journal()).unwrap();
        let operation_id = interrupted.id.clone();
        let transaction = interrupted.commit_transaction.unwrap();
        let candidate = transaction.candidate;
        let transaction_parent = transaction.parent.unwrap();
        assert_eq!(transaction_parent, parent);
        assert_eq!(
            text(f.git(&root, &["rev-parse", &format!("{candidate}^")])),
            transaction_parent
        );
        assert_eq!(
            text(f.git(
                &root,
                &[
                    "rev-list",
                    "--count",
                    &format!("{transaction_parent}..{candidate}"),
                ],
            )),
            "1"
        );
        assert_eq!(
            text(f.git(
                &root,
                &[
                    "log",
                    "--format=%H%n%s",
                    &format!("{transaction_parent}..{candidate}"),
                ],
            )),
            format!("{candidate}\nchore: initialize WeForge collaboration")
        );
        assert_eq!(
            text(f.git(&root, &["rev-parse", "HEAD"])),
            if boundary == Boundary::CommitPrepared {
                parent
            } else {
                candidate.clone()
            }
        );
        let ready = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        })
        .unwrap_or_else(|failure| panic!("{boundary:?}: {failure}"));
        assert_eq!(ready.initial_commit.as_deref(), Some(candidate.as_str()));
        assert_eq!(text(f.git(&root, &["rev-parse", "HEAD"])), candidate);
        let committed = text(f.git(&root, &["show", "HEAD:CONTRIBUTING.md"]));
        let guidance = include_str!("../assets/scaffold/append/CONTRIBUTING.md").trim_end();
        assert!(committed.ends_with(guidance));
        assert_eq!(committed.matches(guidance).count(), 1);
        let ready_rid = ready.rid.as_deref().expect("ready result has one RID");
        assert!(
            ready_rid
                .strip_prefix("rad:")
                .is_some_and(|suffix| !suffix.is_empty()),
            "{boundary:?}: ready result RID must be nonempty and start with rad:, got {ready_rid:?}"
        );
        let completed = state::load(&f.journal()).unwrap();
        assert_eq!(completed.id, operation_id);
        assert_eq!(
            completed.initial_commit.as_deref(),
            Some(candidate.as_str())
        );
        let completed_rid = completed
            .rid
            .as_deref()
            .expect("completed journal has one RID");
        assert!(
            completed_rid
                .strip_prefix("rad:")
                .is_some_and(|suffix| !suffix.is_empty()),
            "{boundary:?}: completed journal RID must be nonempty and start with rad:, got {completed_rid:?}"
        );
        assert_eq!(completed_rid, ready_rid);
    }
}

#[test]
fn append_candidate_ancestor_preserves_later_commit_index_and_worktree() {
    for boundary in [Boundary::RefPublished, Boundary::IndexPublished] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(move |observed, _| {
            if observed == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(default_adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let candidate = state::load(&f.journal())
            .unwrap()
            .commit_transaction
            .unwrap()
            .candidate;
        assert!(
            f.git(
                &root,
                &[
                    "add",
                    "README.md",
                    "CONTRIBUTING.md",
                    "AGENTS.md",
                    "CLAUDE.md",
                    ".agents",
                    ".claude",
                ],
            )
            .status
            .success()
        );
        fs::write(root.join("later.txt"), "later commit\n").unwrap();
        assert!(f.git(&root, &["add", "later.txt"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Later owner commit"])
                .status
                .success()
        );
        fs::write(root.join("later.txt"), "later staged\n").unwrap();
        assert!(f.git(&root, &["add", "later.txt"]).status.success());
        fs::write(root.join("later.txt"), "later working\n").unwrap();
        let head = text(f.git(&root, &["rev-parse", "HEAD"]));
        let index = fs::read(root.join(".git/index")).unwrap();

        let ready = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        })
        .unwrap();

        assert_eq!(ready.initial_commit.as_deref(), Some(candidate.as_str()));
        assert_eq!(text(f.git(&root, &["rev-parse", "HEAD"])), head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(
            fs::read(root.join("later.txt")).unwrap(),
            b"later working\n",
            "{boundary:?}"
        );
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn append_candidate_reports_changed_dimension_without_leaking_content() {
    for (dimension, boundary) in [
        ("staging", Boundary::CommitPrepared),
        ("content", Boundary::RefPublished),
        ("mode", Boundary::RefPublished),
        ("identity", Boundary::RefPublished),
        ("HEAD", Boundary::CommitPrepared),
    ] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(move |observed, _| {
            if observed == boundary {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(default_adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let target = root.join("CONTRIBUTING.md");
        match dimension {
            "staging" => {
                fs::write(&target, "later owner choice\n").unwrap();
                assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
            }
            "content" => fs::write(&target, "later owner choice\n").unwrap(),
            "mode" => fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap(),
            "identity" => {
                let replacement = root.join("replacement-guide");
                fs::write(&replacement, fs::read(&target).unwrap()).unwrap();
                fs::rename(replacement, &target).unwrap();
            }
            "HEAD" => {
                let operation = state::load(&f.journal()).unwrap();
                let parent = operation.commit_transaction.unwrap().parent.unwrap();
                let tree = text(f.git(&root, &["rev-parse", &format!("{parent}^{{tree}}")]));
                let moved = text(f.git(
                    &root,
                    &[
                        "commit-tree",
                        &tree,
                        "-p",
                        &parent,
                        "-m",
                        "Concurrent unrelated history",
                    ],
                ));
                assert!(
                    f.git(&root, &["update-ref", "refs/heads/topic", &moved, &parent])
                        .status
                        .success()
                );
            }
            _ => unreachable!(),
        }
        let head = text(f.git(&root, &["rev-parse", "HEAD"]));
        let index = fs::read(root.join(".git/index")).unwrap();
        let content = fs::read(&target).unwrap();

        let error = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        })
        .unwrap_err();

        assert_eq!(error.code, "state_conflict", "{dimension}: {error}");
        assert!(
            error.message.contains("CONTRIBUTING.md"),
            "{dimension}: {error}"
        );
        assert!(error.message.contains(dimension), "{dimension}: {error}");
        assert!(error.message.contains("guidance"), "{dimension}: {error}");
        assert!(
            error.message.contains("manually commit"),
            "{dimension}: {error}"
        );
        assert!(!error.message.contains("later owner choice"));
        assert_eq!(text(f.git(&root, &["rev-parse", "HEAD"])), head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(target).unwrap(), content);

        let operation = state::load(&f.journal()).unwrap();
        let evidence = operation.scaffold["CONTRIBUTING.md"]
            .append
            .as_ref()
            .unwrap();
        let mut resolved = fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap();
        if !resolved.contains(&evidence.suffix) {
            resolved.push_str(&evidence.suffix);
        }
        fs::write(root.join("CONTRIBUTING.md"), &resolved).unwrap();
        fs::set_permissions(
            root.join("CONTRIBUTING.md"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(
            f.git(
                &root,
                &[
                    "add",
                    "README.md",
                    "CONTRIBUTING.md",
                    "AGENTS.md",
                    "CLAUDE.md",
                    ".agents",
                    ".claude",
                ],
            )
            .status
            .success()
        );
        assert!(
            f.git(
                &root,
                &["commit", "--allow-empty", "-m", "Resolve append conflict",],
            )
            .status
            .success()
        );
        let resolution = text(f.git(&root, &["rev-parse", "HEAD"]));

        let ready = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        })
        .unwrap_or_else(|failure| panic!("{dimension} manual resolution: {failure}"));

        assert_eq!(text(f.git(&root, &["rev-parse", "HEAD"])), resolution);
        assert_eq!(
            fs::read_to_string(root.join("CONTRIBUTING.md"))
                .unwrap()
                .matches(&evidence.suffix)
                .count(),
            1,
            "{dimension}"
        );
        assert!(ready.rid.is_some(), "{dimension}");
    }
}

#[test]
fn branch_change_at_final_index_boundary_never_publishes_the_replacement_index() {
    for movement in ["descendant", "replacement"] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(|boundary, _| {
            if boundary == Boundary::CommitPrepared {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(default_adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let operation = state::load(&f.journal()).unwrap();
        let transaction = operation.commit_transaction.unwrap();
        let candidate = transaction.candidate;
        let parent = transaction.parent.unwrap();
        let tree_source = if movement == "descendant" {
            candidate.as_str()
        } else {
            parent.as_str()
        };
        let tree = text(f.git(&root, &["rev-parse", &format!("{tree_source}^{{tree}}")]));
        let mut commit_args = vec!["commit-tree", tree.as_str()];
        if movement == "descendant" {
            commit_args.extend(["-p", candidate.as_str()]);
        }
        commit_args.extend(["-m", "Concurrent branch movement"]);
        let moved = text(f.git(&root, &commit_args));
        let index = fs::read(root.join(".git/index")).unwrap();
        let hook_root = root.clone();
        let hook_home = f.home.clone();
        let hook_path = std::env::var_os("PATH").unwrap();
        let hook_candidate = candidate.clone();
        let hook_moved = moved.clone();
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(move |boundary, _| {
            if boundary == Boundary::BeforeIndexRename {
                let status = std::process::Command::new("git")
                    .env_clear()
                    .env("PATH", &hook_path)
                    .env("HOME", &hook_home)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .current_dir(&hook_root)
                    .args([
                        "update-ref",
                        "refs/heads/topic",
                        &hook_moved,
                        &hook_candidate,
                    ])
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            Ok(())
        }));

        let error = run(default_adoption_request(), &mut env).unwrap_err();

        assert_eq!(error.code, "state_conflict", "{movement}: {error}");
        assert_eq!(text(f.git(&root, &["rev-parse", "HEAD"])), moved);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        let resumed = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        });
        if movement == "descendant" {
            let ready = resumed.unwrap();
            assert_eq!(ready.initial_commit.as_deref(), Some(candidate.as_str()));
            assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        } else {
            assert_eq!(resumed.unwrap_err().code, "state_conflict");
            assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        }
    }
}

#[test]
fn append_publication_rejects_tampered_candidate_and_replacement_index() {
    for tamper in ["candidate", "index"] {
        let f = Fixture::new();
        let root = independent(&f, true);
        fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
        assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
        assert!(
            f.git(&root, &["commit", "-m", "Existing guide"])
                .status
                .success()
        );
        let parent = text(f.git(&root, &["rev-parse", "HEAD"]));
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(|boundary, _| {
            if boundary == Boundary::CommitPrepared {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(default_adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let mut setup = state::load(&f.journal()).unwrap();
        let transaction = setup.commit_transaction.as_mut().unwrap();
        if tamper == "candidate" {
            let tree = text(f.git(&root, &["rev-parse", &format!("{parent}^{{tree}}")]));
            let malicious = f.git(
                &root,
                &["commit-tree", &tree, "-p", &parent, "-m", "Wrong candidate"],
            );
            assert!(malicious.status.success());
            transaction.candidate = text(malicious);
        } else {
            transaction.new_index = fs::read(root.join(".git/index")).unwrap();
            transaction.new_index_digest = scaffold::digest(&transaction.new_index);
        }
        setup.save().unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();
        let worktree = fs::read(root.join("CONTRIBUTING.md")).unwrap();

        let error = run(default_adoption_request(), &mut {
            let mut env = f.env();
            env.cwd = root.clone();
            env
        })
        .unwrap_err();

        assert_eq!(error.code, "state_conflict", "{tamper}: {error}");
        assert_eq!(text(f.git(&root, &["rev-parse", "HEAD"])), parent);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(root.join("CONTRIBUTING.md")).unwrap(), worktree);
    }
}

#[test]
fn append_descriptor_rejects_growth_before_any_unbounded_read_or_write() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join("CONTRIBUTING.md"), "owner guide\n").unwrap();
    assert!(f.git(&root, &["add", "CONTRIBUTING.md"]).status.success());
    assert!(
        f.git(&root, &["commit", "-m", "Existing guide"])
            .status
            .success()
    );
    let mut setup = default_scaffold_operation(&f, &root);
    let target = root.join("CONTRIBUTING.md");
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(move |boundary, _| {
        if boundary == Boundary::BeforeScaffoldAppend {
            let file = fs::OpenOptions::new().write(true).open(&target).unwrap();
            file.set_len(1024 * 1024 + 1).unwrap();
        }
        Ok(())
    }));

    let error = scaffold::ensure(&mut setup, &mut env).unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("size bound"), "{}", error.message);
    assert_eq!(
        fs::metadata(root.join("CONTRIBUTING.md")).unwrap().len(),
        1024 * 1024 + 1
    );
}
#[test]
fn replaced_root_and_symlink_parent_are_rejected() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    let target = f.parent.join("my-project");
    fs::rename(&target, f.parent.join("original")).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "foreign").unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(fs::read_to_string(target.join("keep")).unwrap(), "foreign");
    let alias = f.temp.path().join("alias");
    symlink(&f.parent, &alias).unwrap();
    let mut env = f.env();
    env.cwd = alias;
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
}
#[test]
fn foreign_target_wins_publication_race() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, setup| {
        if b == Boundary::DirectoryPrepared {
            fs::create_dir(&setup.path).unwrap();
            fs::write(setup.path.join("keep"), "foreign").unwrap();
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "path_conflict");
    assert_eq!(
        fs::read_to_string(f.parent.join("my-project/keep")).unwrap(),
        "foreign"
    );
}
#[test]
fn simultaneous_invocation_fails_busy_without_duplicate_operation() {
    let f = Fixture::new();
    let barrier = Arc::new(Barrier::new(2));
    let b = barrier.clone();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |boundary, _| {
        if boundary == Boundary::IntentSaved {
            b.wait();
            b.wait();
        }
        Ok(())
    }));
    let (tx, rx) = std::sync::mpsc::channel();
    let hook = env.fault_hook.take().unwrap();
    let mut hook = hook;
    env.fault_hook = Some(Box::new(move |boundary, setup| {
        if boundary == Boundary::IntentSaved {
            tx.send(()).unwrap();
        }
        hook(boundary, setup)
    }));
    let worker = std::thread::spawn(move || run(request(), &mut env));
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(3)).is_ok(),
        "operation must persist intent under lock"
    );
    barrier.wait();
    let second = run(request(), &mut f.env());
    barrier.wait();
    let error = second.unwrap_err();
    assert_eq!(error.code, "busy");
    let report = serde_json::to_value(error.report()).unwrap();
    assert_eq!(report["status"], "incomplete");
    assert_eq!(report["resume"]["cwd"], f.parent.to_str().unwrap());
    assert_eq!(
        report["resume"]["argv"],
        serde_json::json!(["weforge", "new", "my-project"])
    );
    assert_eq!(worker.join().unwrap().unwrap().status, "ready");
    assert!(f.state()["id"].is_string());
}

#[test]
fn explicit_public_on_private_resume_is_a_recorded_choice_conflict() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    let before = fs::read(f.journal()).unwrap();
    let mut r = request();
    r.private = Some(false);
    let err = run(r, &mut f.env()).unwrap_err();
    assert_eq!(err.code, "choice_conflict");
    assert_eq!(err.report().status, "incomplete");
    assert_eq!(fs::read(f.journal()).unwrap(), before);
}

#[test]
fn replacing_git_directory_stops_recovery() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    let target = f.parent.join("my-project");
    fs::rename(target.join(".git"), target.join("saved-git")).unwrap();
    assert!(
        f.git(&target, &["init", "--template=", "--initial-branch=main"])
            .status
            .success()
    );
    assert!(
        f.git(
            &target,
            &[
                "config",
                "--local",
                "weforge.operation",
                f.journal().to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    let before = fs::read(target.join(".git/config")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(fs::read(target.join(".git/config")).unwrap(), before);
}

#[test]
fn insecure_state_directory_is_rejected_without_chmod_or_journal_changes() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    let journal = f.journal();
    let parent = journal.parent().unwrap();
    let before = fs::read(&journal).unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(
        fs::metadata(parent).unwrap().permissions().mode() & 0o777,
        0o777
    );
    assert_eq!(fs::read(journal).unwrap(), before);
}

#[test]
fn changed_branch_reports_state_conflict_with_resume() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    assert!(
        f.git(
            &f.parent.join("my-project"),
            &["symbolic-ref", "HEAD", "refs/heads/other"]
        )
        .status
        .success()
    );
    let error = run(request(), &mut f.env()).unwrap_err();
    assert_eq!(error.code, "state_conflict");
    assert!(error.report().resume.is_some());
}

#[test]
fn signals_stop_children_emit_one_result_and_release_locks() {
    use std::time::{Duration, Instant};
    for (signal, exit) in [
        (rustix::process::Signal::INT, 130),
        (rustix::process::Signal::TERM, 143),
    ] {
        let f = Fixture::new();
        let bin = f.temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::write(bin.join("git"),"#!/bin/sh\nprintf '%s' \"$$\" > \"$HOME/git-started\"\nprintf '\\033[31mswordfish-secret\\033[0m'\nprintf 'swordfish-secret' >&2\nexec sleep 30\n").unwrap();
        fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o700)).unwrap();
        let path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut child = f
            .command()
            .env("PATH", path)
            .args([
                "new",
                "my-project",
                "--private",
                "--alias",
                "alice",
                "--json",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f.home.join("git-started").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            f.home.join("git-started").exists(),
            "child must reach an owned native process"
        );
        let pid: i32 = fs::read_to_string(f.home.join("git-started"))
            .unwrap()
            .parse()
            .unwrap();
        rustix::process::kill_process(rustix::process::Pid::from_child(&child), signal).unwrap();
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if child.try_wait().unwrap().is_none() {
            let _ = child.kill();
            panic!("signal must stop the process promptly");
        }
        let out = child.wait_with_output().unwrap();
        let v = json(&out, exit, "interrupted");
        assert_eq!(v["status"], "incomplete");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("swordfish-secret"));
        assert!(out.stderr.is_empty());
        assert!(
            rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap())
                .is_err(),
            "owned child must be reaped"
        );
        let id = f.state()["id"].clone();
        assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
        assert_eq!(f.state()["id"], id);
    }
}

#[test]
fn native_processes_have_closed_stdin_and_bounded_runtime() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let env = f.env();
    let out = env
        .processes
        .execute(
            &f.parent,
            "sh",
            &["-c", "read answer; printf '%s' $?"],
            Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(out.stdout, "1");
    let start = Instant::now();
    let error = env
        .processes
        .execute(&f.parent, "sleep", &["30"], Duration::from_millis(50))
        .err()
        .unwrap();
    assert_eq!(error.code, "tool_failed");
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn root_replacement_after_pointer_never_removes_foreign_marker() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|boundary, setup| {
        if boundary == Boundary::PointerInstalled {
            fs::rename(&setup.path, setup.parent.join("original")).unwrap();
            fs::create_dir(&setup.path).unwrap();
            fs::write(setup.path.join(".weforge-owner"), &setup.id).unwrap();
            fs::set_permissions(
                setup.path.join(".weforge-owner"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert!(f.parent.join("my-project/.weforge-owner").exists());
}

#[test]
fn unexpected_git_before_git_intent_is_preserved() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|boundary, setup| {
        if boundary == Boundary::PublicationSaved {
            fs::create_dir(setup.path.join(".git")).unwrap();
            fs::write(setup.path.join(".git/keep"), "foreign").unwrap();
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert_eq!(
        fs::read_to_string(f.parent.join("my-project/.git/keep")).unwrap(),
        "foreign"
    );
}

#[test]
fn detached_branch_is_a_state_conflict() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    let target = f.parent.join("my-project");
    // A syntactically valid detached HEAD is sufficient: no commit mutation needed.
    fs::write(
        target.join(".git/HEAD"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
}

#[test]
fn completed_invocation_releases_locks_even_while_an_unrelated_child_runs() {
    // The explicit unlock against a forked child's duplicate descriptor is
    // pinned in state.rs's unit tests; a spawned child closes the lock on exec.
    let f = Fixture::new();
    let mut env = f.env();
    let child = Arc::new(std::sync::Mutex::new(None));
    let started = child.clone();
    env.fault_hook = Some(Box::new(move |boundary, _| {
        if boundary == Boundary::IntentSaved {
            *started.lock().unwrap() = Some(
                std::process::Command::new("sleep")
                    .arg("2")
                    .spawn()
                    .unwrap(),
            );
            return Err(Error::interrupted());
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "interrupted");
    let resumed = run(request(), &mut f.env());
    if let Some(mut child) = child.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert_eq!(resumed.unwrap().status, "ready");
}

#[test]
fn kill_releases_kernel_locks_and_resumes_published_operation() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let bin = f.temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(
        bin.join("git"),
        "#!/bin/sh\nprintf '%s' \"$$\" > \"$HOME/git-started\"\nexec sleep 30\n",
    )
    .unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut child = f
        .command()
        .env("PATH", path)
        .args([
            "new",
            "my-project",
            "--private",
            "--alias",
            "alice",
            "--json",
        ])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f.home.join("git-started").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(f.home.join("git-started").exists());
    let pid: i32 = fs::read_to_string(f.home.join("git-started"))
        .unwrap()
        .parse()
        .unwrap();
    let id = f.state()["id"].clone();
    child.kill().unwrap();
    child.wait().unwrap();
    // SIGKILL cannot run cleanup. Stop the intentionally parked test tool ourselves.
    let _ = rustix::process::kill_process_group(
        rustix::process::Pid::from_raw(pid).unwrap(),
        rustix::process::Signal::KILL,
    );
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    assert_eq!(f.state()["id"], id);
}

#[test]
fn recovery_preserves_user_content_without_duplicating_commit_or_scaffold() {
    let f = Fixture::new();
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
    let target = f.parent.join("my-project");
    fs::write(target.join("precious"), "user work").unwrap();
    assert!(f.git(&target, &["add", "precious"]).status.success());
    let index = fs::read(target.join(".git/index")).unwrap();
    let readme = fs::read(target.join("README.md")).unwrap();
    let head = f.git(&target, &["rev-parse", "HEAD"]).stdout;
    let mut setup = weforge::state::load(&f.journal()).unwrap();
    assert_eq!(
        weforge::setup::reconcile(&mut setup, &mut f.env())
            .unwrap()
            .status,
        "ready"
    );
    assert_eq!(
        fs::read_to_string(target.join("precious")).unwrap(),
        "user work"
    );
    assert_eq!(fs::read(target.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(target.join("README.md")).unwrap(), readme);
    assert_eq!(f.git(&target, &["rev-parse", "HEAD"]).stdout, head);
}

#[test]
fn git_created_gap_rejects_replaced_git_directory() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::GitCreated {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "interrupted");
    let target = f.parent.join("my-project");
    fs::rename(target.join(".git"), target.join("original-git")).unwrap();
    assert!(
        f.git(&target, &["init", "--template=", "--initial-branch=main"])
            .status
            .success()
    );
    let before = fs::read(target.join(".git/config")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(fs::read(target.join(".git/config")).unwrap(), before);
}

#[test]
fn git_intent_without_durable_readback_stops_before_pointer_write() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::GitCreated {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "interrupted");
    let mut journal = f.state();
    journal["git_directory"] = serde_json::Value::Null;
    journal["transitions"]["git"] = serde_json::json!("intent");
    fs::write(f.journal(), serde_json::to_vec(&journal).unwrap()).unwrap();
    let config = f.parent.join("my-project/.git/config");
    let before = fs::read(&config).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(fs::read(config).unwrap(), before);
}

#[test]
fn uncertain_git_stays_blocked_but_absent_pointer_can_resume() {
    for (stage, condition) in [
        ("git", "[ \"$1\" = init ]"),
        (
            "pointer",
            "[ \"$1\" = config ] && [ \"$3\" = weforge.operation ]",
        ),
    ] {
        for ending in ["exit 9", "exec sleep 30"] {
            let f = Fixture::new();
            let body = format!(
                "if {condition}; then\n printf x >> \"$HOME/mutation-attempts\"\n printf partial > partial-native-effect\n {ending}\nfi"
            );
            let mut env = git_wrapper(&f, &body);
            env.processes.probe_timeout = std::time::Duration::from_millis(200);
            assert_eq!(run(request(), &mut env).unwrap_err().code, "tool_failed");
            if stage == "pointer" {
                assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
                assert_eq!(fs::read(f.home.join("mutation-attempts")).unwrap(), b"x");
                continue;
            }
            let resumed = run(request(), &mut env).unwrap_err();
            assert_eq!(
                fs::read(f.home.join("mutation-attempts")).unwrap(),
                b"x",
                "uncertain {stage} mutation must not run twice ({ending})"
            );
            assert_eq!(resumed.code, "state_conflict");
            assert_eq!(f.state()["transitions"][stage], "uncertain");
            assert_eq!(
                fs::read(f.parent.join("my-project/partial-native-effect")).unwrap(),
                b"partial"
            );
        }
    }
}

#[test]
fn native_output_is_captured_through_pipes_not_files() {
    let f = Fixture::new();
    let out = f.env().processes.execute(&f.parent, "sh", &["-c",
        "if [ -p /dev/fd/1 ] && [ -p /dev/fd/2 ]; then printf memory-only; else printf filesystem-backed; fi; printf swordfish-secret >&2"],
        std::time::Duration::from_secs(2)).unwrap();
    assert_eq!(out.stdout, "memory-only");
}

#[test]
fn native_output_overflow_is_drained_but_never_accepted_as_complete() {
    let f = Fixture::new();
    let result = f.env().processes.execute(
        &f.parent,
        "sh",
        &[
            "-c",
            "head -c 4194304 /dev/zero & head -c 4194304 /dev/zero >&2 & wait",
        ],
        std::time::Duration::from_secs(3),
    );
    assert!(
        result.is_err(),
        "truncated output must not be mistaken for complete native readback"
    );
    assert_eq!(result.err().unwrap().code, "tool_failed");
}

#[test]
fn descendant_held_output_obeys_deadline_and_group_cleanup() {
    let f = Fixture::new();
    let start = std::time::Instant::now();
    let result = f.env().processes.execute(
        &f.parent,
        "sh",
        &["-c", "sleep 30 & printf '%s' $! > \"$HOME/descendant-pid\""],
        std::time::Duration::from_millis(100),
    );
    assert_eq!(result.err().unwrap().code, "tool_failed");
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    #[cfg(target_os = "linux")]
    {
        let pid = fs::read_to_string(f.home.join("descendant-pid")).unwrap();
        // An orphan may await PID 1 reaping; a zombie is already stopped.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Ok(process_status)
                    if process_status.split_once(") ").unwrap().1.starts_with('Z') =>
                {
                    break;
                }
                _ if std::time::Instant::now() >= deadline => {
                    panic!("descendant still running after cleanup")
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    }
}

#[test]
fn uncertain_git_and_pointer_adopt_matching_durable_readback() {
    let f = Fixture::new();
    let ready = run(request(), &mut f.env()).unwrap();
    let mut setup = weforge::state::load(&f.journal()).unwrap();
    setup
        .transition("git", weforge::state::Transition::Uncertain)
        .unwrap();
    setup
        .transition("pointer", weforge::state::Transition::Uncertain)
        .unwrap();
    let head = f.git(&setup.path, &["rev-parse", "HEAD"]).stdout;
    assert_eq!(run(request(), &mut f.env()).unwrap().rid, ready.rid);
    let recovered = weforge::state::load(&f.journal()).unwrap();
    assert!(recovered.complete("git") && recovered.complete("pointer"));
    assert_eq!(f.git(&setup.path, &["rev-parse", "HEAD"]).stdout, head);
}

#[test]
fn adoption_ownership_resumes_from_subdirectory_preserving_user_history() {
    for boundary in [
        Boundary::AdoptionIntentSaved,
        Boundary::AdoptionPointerWritten,
        Boundary::PointerInstalled,
    ] {
        for committed in [false, true] {
            let mut f = Fixture::new();
            let parent = f.temp.path().join("work with spaces & 'literal'");
            fs::rename(&f.parent, &parent).unwrap();
            f.parent = parent;
            let root = independent(&f, committed);
            let initial = f.git(&root, &["rev-parse", "--verify", "HEAD"]);
            let initial = initial
                .status
                .success()
                .then(|| String::from_utf8(initial.stdout).unwrap().trim().to_owned());
            let mut env = f.env();
            env.cwd = if committed {
                root.clone()
            } else {
                root.join("sub")
            };
            env.fault_hook = Some(Box::new(move |b, _| {
                if b == boundary {
                    Err(Error::interrupted())
                } else {
                    Ok(())
                }
            }));
            let before = snapshot(&root);
            let error = run(adoption_request(), &mut env).unwrap_err();
            assert_eq!(error.code, "interrupted", "{boundary:?}: {error}");
            let report = error.report();
            assert_eq!(report.resume.as_ref().unwrap().cwd, root);
            assert_eq!(report.resume.unwrap().argv, ["weforge", "init"]);
            let setup = f.state();
            assert_eq!(setup["origin"], "adopted");
            assert_eq!(
                setup["starting_head"],
                serde_json::to_value(&initial).unwrap()
            );
            assert_eq!(setup["branch"], "topic");
            assert!(!root.join(".weforge-owner").exists());
            assert!(!f.home.join(".radicle").exists());
            if boundary == Boundary::AdoptionIntentSaved {
                assert_eq!(snapshot(&root), before);
            }
            assert!(f.git(&root, &["add", "user.txt"]).status.success());
            assert!(
                f.git(&root, &["commit", "-m", "User advancement"])
                    .status
                    .success()
            );
            fs::write(root.join("later"), "later user work").unwrap();
            let head = f.git(&root, &["rev-parse", "HEAD"]).stdout;
            let index = fs::read(root.join(".git/index")).unwrap();
            env.cwd = root.join("sub");
            env.fault_hook = Some(Box::new(|b, _| {
                if b == Boundary::PointerInstalled {
                    Err(Error::interrupted())
                } else {
                    Ok(())
                }
            }));
            assert_eq!(
                run(weforge::cli::SetupRequest::default(), &mut env)
                    .unwrap_err()
                    .code,
                "interrupted"
            );
            assert_eq!(f.state()["id"], setup["id"]);
            assert_eq!(f.state()["starting_head"], setup["starting_head"]);
            assert_eq!(f.git(&root, &["rev-parse", "HEAD"]).stdout, head);
            assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
            assert_eq!(
                fs::read_to_string(root.join("later")).unwrap(),
                "later user work"
            );
            assert_eq!(
                fs::read_to_string(root.join("user.txt")).unwrap(),
                "dirty work\n"
            );
        }
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn adoption_rejects_changed_ownership_without_effects() {
    for change in [
        "root",
        "git",
        "branch",
        "history",
        "missing_pointer",
        "foreign_pointer",
        "multiple_pointer",
        "new",
        "native",
    ] {
        let f = Fixture::new();
        let root = independent(&f, true);
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(|b, _| {
            if b == Boundary::PointerInstalled {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        match change {
            "root" => {
                fs::rename(&root, f.parent.join("saved")).unwrap();
                fs::create_dir(&root).unwrap();
                fs::rename(f.parent.join("saved/.git"), root.join(".git")).unwrap();
            }
            "git" => {
                fs::rename(root.join(".git"), root.join("saved-git")).unwrap();
                assert!(
                    f.git(&root, &["init", "--template=", "--initial-branch=topic"])
                        .status
                        .success()
                );
            }
            "branch" => {
                assert!(f.git(&root, &["checkout", "-b", "other"]).status.success());
            }
            "history" => {
                assert!(
                    f.git(&root, &["checkout", "--orphan", "replacement"])
                        .status
                        .success()
                );
                assert!(
                    f.git(&root, &["commit", "-m", "Replacement history"])
                        .status
                        .success()
                );
                assert!(f.git(&root, &["branch", "-M", "topic"]).status.success());
            }
            "missing_pointer" => {
                assert!(
                    f.git(&root, &["config", "--unset-all", "weforge.operation"])
                        .status
                        .success()
                );
            }
            "foreign_pointer" => {
                assert!(
                    f.git(&root, &["config", "weforge.operation", "/foreign"])
                        .status
                        .success()
                );
            }
            "multiple_pointer" => {
                assert!(
                    f.git(
                        &root,
                        &[
                            "config",
                            "--add",
                            "weforge.operation",
                            f.journal().to_str().unwrap()
                        ]
                    )
                    .status
                    .success()
                );
            }
            "native" => {
                assert!(
                    f.git(&root, &["config", "remote.other.pushurl", "rad:foreign"])
                        .status
                        .success()
                );
            }
            _ => {}
        }
        let before = snapshot(f.temp.path());
        let req = if change == "new" {
            env.cwd = f.parent.clone();
            request()
        } else {
            weforge::cli::SetupRequest {
                no_startup: Some(true),
                ..Default::default()
            }
        };
        let err = run(req, &mut env).unwrap_err();
        assert_eq!(err.code, "state_conflict", "{change}: {err}");
        if change == "new" {
            assert_eq!(err.report().resume.unwrap().argv, ["weforge", "init"]);
        }
        assert!(
            snapshot(f.temp.path()) == before,
            "{change}: rejection changed repository or setup state"
        );
    }
}

#[test]
fn created_journal_without_origin_fields_still_resumes_new() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::IntentSaved {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    let error = run(request(), &mut env).unwrap_err();
    assert_eq!(
        error.report().resume.unwrap().argv,
        ["weforge", "new", "my-project"]
    );
    let mut journal = f.state();
    journal.as_object_mut().unwrap().remove("origin");
    journal.as_object_mut().unwrap().remove("starting_head");
    fs::write(f.journal(), serde_json::to_vec(&journal).unwrap()).unwrap();
    let ready = run(request(), &mut f.env()).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(f.state()["id"], journal["id"]);
}

#[test]
fn adoption_enters_shared_pipeline_without_touching_user_owner_marker() {
    let f = Fixture::new();
    let root = independent(&f, true);
    fs::write(root.join(".weforge-owner"), "user content").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::ScaffoldIntent {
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
    assert!(setup.complete("pointer"));
    assert!(setup.did.is_some());
    assert!(!setup.tools.is_empty());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(root.join(".weforge-owner")).unwrap(),
        "user content"
    );
    assert_eq!(
        fs::read_to_string(root.join("user.txt")).unwrap(),
        "dirty work\n"
    );
    assert!(setup.rid.is_none());
}

#[test]
fn adoption_checks_history_again_before_commit_selection() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::PointerInstalled {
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
    assert!(
        f.git(&root, &["checkout", "--orphan", "replacement"])
            .status
            .success()
    );
    assert!(
        f.git(&root, &["commit", "-m", "Unrelated history"])
            .status
            .success()
    );
    assert!(f.git(&root, &["branch", "-M", "topic"]).status.success());
    let before = snapshot(f.temp.path());
    assert_eq!(
        weforge::git::ensure_commit(&mut setup, &mut env)
            .unwrap_err()
            .code,
        "state_conflict"
    );
    assert_eq!(snapshot(f.temp.path()), before);
    assert!(setup.initial_commit.is_none());
}

#[test]
fn adoption_pre_pointer_resume_rejects_intervening_native_setup() {
    let f = Fixture::new();
    let root = independent(&f, false);
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::AdoptionIntentSaved {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(adoption_request(), &mut env).unwrap_err().code,
        "interrupted"
    );
    assert!(
        f.git(&root, &["config", "remote.rad.url", "rad:foreign"])
            .status
            .success()
    );
    let before = snapshot(f.temp.path());
    assert_eq!(
        run(weforge::cli::SetupRequest::default(), &mut env)
            .unwrap_err()
            .code,
        "state_conflict"
    );
    assert_eq!(snapshot(f.temp.path()), before);
}

#[test]
fn adoption_rejects_malformed_recorded_paths_without_effects() {
    for field in [
        "parent",
        "temporary",
        "home",
        "directory",
        "git_directory",
        "branch",
        "origin",
    ] {
        let f = Fixture::new();
        let root = independent(&f, false);
        let mut env = f.env();
        env.cwd = root.clone();
        env.fault_hook = Some(Box::new(|b, _| {
            if b == Boundary::AdoptionIntentSaved {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(
            run(adoption_request(), &mut env).unwrap_err().code,
            "interrupted"
        );
        let mut journal = f.state();
        journal[field] = if ["directory", "git_directory", "branch"].contains(&field) {
            serde_json::Value::Null
        } else {
            serde_json::json!("/foreign")
        };
        fs::write(f.journal(), serde_json::to_vec(&journal).unwrap()).unwrap();
        let before = snapshot(f.temp.path());
        assert_eq!(
            run(weforge::cli::SetupRequest::default(), &mut env)
                .unwrap_err()
                .code,
            "state_conflict",
            "{field}"
        );
        assert!(snapshot(f.temp.path()) == before, "{field}");
    }
}

#[test]
fn adoption_named_branch_is_unambiguous_when_a_tag_has_the_same_name() {
    let f = Fixture::new();
    let root = independent(&f, true);
    assert!(f.git(&root, &["tag", "topic"]).status.success());
    let mut env = f.env();
    env.cwd = root;
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::PointerInstalled {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    let error = run(adoption_request(), &mut env).unwrap_err();
    assert_eq!(error.code, "interrupted", "{error}");
    assert_eq!(f.state()["branch"], "topic");
}

#[test]
fn adoption_validation_preserves_git_tool_failures() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let mut env = f.env();
    env.cwd = root.clone();
    env.fault_hook = Some(Box::new(|boundary, _| {
        if boundary == Boundary::PointerInstalled {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(adoption_request(), &mut env).unwrap_err().code,
        "interrupted"
    );
    let mut env = git_wrapper(
        &f,
        r#"if [ "$1" = rev-parse ] && [ "$2" = --is-bare-repository ]; then
  count=0
  if [ -f "$HOME/bare-probes" ]; then count=$(wc -l < "$HOME/bare-probes"); fi
  printf 'probe\n' >> "$HOME/bare-probes"
  if [ "$count" -eq 1 ]; then exit 9; fi
fi"#,
    );
    env.cwd = root;

    let error = run(weforge::cli::SetupRequest::default(), &mut env).unwrap_err();
    assert_eq!(error.code, "tool_failed", "{error}");
}
