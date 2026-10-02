#![allow(clippy::unwrap_used)]

mod support;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
use support::*;
use weforge::{
    report::Error,
    scaffold,
    setup::{Boundary, run},
    state::{self, Choices, Setup},
};

fn git(f: &Fixture, p: &Path, args: &[&str]) -> String {
    let out = f.git(p, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .into()
}
fn pause(f: &Fixture) {
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::MarkerRemoved {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "interrupted");
}
fn finished(f: &Fixture) {
    assert_eq!(run(request(), &mut f.env()).unwrap().status, "ready");
}
#[test]
fn generated_tree_has_exact_content_and_relative_skill_link() {
    let f = Fixture::new();
    finished(&f);
    let p = f.parent.join("my-project");
    assert_eq!(
        git(&f, &p, &["ls-tree", "-r", "--name-only", "HEAD"]),
        ".agents/skills/weforge-radicle/SKILL.md\n.claude/skills/weforge-radicle\nAGENTS.md\nCLAUDE.md\nCONTRIBUTING.md\nREADME.md"
    );
    assert_eq!(
        fs::read_to_string(p.join("README.md")).unwrap(),
        "# my\\-project\n\nSee [CONTRIBUTING.md](CONTRIBUTING.md) for issues and contributions.\n"
    );
    assert!(
        git(
            &f,
            &p,
            &["ls-tree", "HEAD", ".claude/skills/weforge-radicle"]
        )
        .starts_with("120000 blob ")
    );
    assert_eq!(
        fs::read_link(p.join(".claude/skills/weforge-radicle")).unwrap(),
        Path::new("../../.agents/skills/weforge-radicle")
    );
    assert_eq!(
        fs::canonicalize(p.join(".claude/skills/weforge-radicle")).unwrap(),
        p.join(".agents/skills/weforge-radicle")
    );
    assert!(git(&f, &p, &["status", "--porcelain"]).is_empty());
}
#[test]
fn attribution_fields_are_reused_independently_including_includes() {
    for (name, email) in [(false, false), (true, false), (false, true), (true, true)] {
        let f = Fixture::new();
        fs::write(
            f.home.join("attribution"),
            format!(
                "[user]\n{}{}",
                if name { "name = Existing Name\n" } else { "" },
                if email {
                    "email = existing@example.test\n"
                } else {
                    ""
                }
            ),
        )
        .unwrap();
        fs::write(
            f.home.join(".gitconfig"),
            "[include]\npath = attribution\n[init]\ndefaultBranch = trunk\n",
        )
        .unwrap();
        finished(&f);
        let p = f.parent.join("my-project");
        assert_eq!(git(&f, &p, &["branch", "--show-current"]), "trunk");
        assert_eq!(
            git(&f, &p, &["show", "-s", "--format=%an"]),
            if name { "Existing Name" } else { "alice" }
        );
        let did = f.state()["did"].as_str().unwrap().to_owned();
        assert_eq!(
            git(&f, &p, &["show", "-s", "--format=%ae"]),
            if email {
                "existing@example.test".into()
            } else {
                format!(
                    "{}@users.weforge.invalid",
                    did.strip_prefix("did:key:").unwrap()
                )
            }
        );
        assert_eq!(
            f.git(&p, &["config", "--local", "--get", "user.name"])
                .status
                .success(),
            !name
        );
        assert_eq!(
            f.git(&p, &["config", "--local", "--get", "user.email"])
                .status
                .success(),
            !email
        );
    }
}
#[test]
fn setup_commit_preserves_parent_staged_unstaged_and_unrelated_deletions() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    git(&f, &p, &["config", "user.name", "User"]);
    git(&f, &p, &["config", "user.email", "user@example.test"]);
    for path in ["mixed", "deleted", "unstaged-deleted"] {
        fs::write(p.join(path), "base\n").unwrap();
    }
    git(&f, &p, &["add", "mixed", "deleted", "unstaged-deleted"]);
    git(&f, &p, &["commit", "-m", "user base"]);
    let parent = git(&f, &p, &["rev-parse", "HEAD"]);
    fs::write(p.join("mixed"), "staged\n").unwrap();
    git(&f, &p, &["add", "mixed"]);
    fs::write(p.join("mixed"), "unstaged\n").unwrap();
    git(&f, &p, &["rm", "deleted"]);
    fs::remove_file(p.join("unstaged-deleted")).unwrap();
    fs::write(p.join("untracked"), "keep").unwrap();
    let staged = git(&f, &p, &["ls-files", "--stage"]);
    finished(&f);
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD^"]), parent);
    assert_eq!(git(&f, &p, &["show", "HEAD:mixed"]), "base");
    assert_eq!(git(&f, &p, &["show", "HEAD:deleted"]), "base");
    for line in staged.lines() {
        assert!(
            git(&f, &p, &["ls-files", "--stage"])
                .lines()
                .any(|l| l == line)
        );
    }
    assert_eq!(git(&f, &p, &["show", ":mixed"]), "staged");
    assert_eq!(fs::read_to_string(p.join("mixed")).unwrap(), "unstaged\n");
    assert!(!p.join("deleted").exists());
    assert!(!p.join("unstaged-deleted").exists());
    assert_eq!(
        git(&f, &p, &["diff", "--cached", "--name-only"]),
        "deleted\nmixed"
    );
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    finished(&f);
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
}
#[test]
fn occupied_paths_and_symlink_ancestors_are_actionable_conflicts() {
    for kind in ["readme", "skill", "ancestor", "ignored"] {
        let f = Fixture::new();
        pause(&f);
        let p = f.parent.join("my-project");
        match kind {
            "readme" => fs::write(p.join("README.md"), "precious").unwrap(),
            "skill" => {
                fs::create_dir_all(p.join(".agents/skills/weforge-radicle")).unwrap();
                fs::write(p.join(".agents/skills/weforge-radicle/SKILL.md"), "custom").unwrap();
            }
            "ancestor" => symlink(&f.home, p.join(".agents")).unwrap(),
            _ => {
                fs::create_dir_all(p.join(".git/info")).unwrap();
                fs::write(p.join(".git/info/exclude"), "README.md\n").unwrap();
            }
        }
        let e = run(request(), &mut f.env()).unwrap_err();
        assert_eq!(e.code, "state_conflict", "{kind}: {e:?}");
        assert!(
            !f.git(&p, &["rev-parse", "--verify", "HEAD"])
                .status
                .success()
        );
        assert!(!f.home.join("skills").exists());
    }
}
#[test]
fn no_commit_preserves_index_and_requires_manual_initial_commit() {
    let f = Fixture::new();
    let mut r = request();
    r.no_commit = Some(true);
    assert_eq!(
        run(r.clone(), &mut f.env()).unwrap_err().code,
        "initial_commit_required"
    );
    let p = f.parent.join("my-project");
    assert!(!p.join(".git/index").exists());
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
            ".agents",
            ".claude",
        ],
    );
    git(&f, &p, &["commit", "-m", "manual"]);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    assert_eq!(run(r, &mut f.env()).unwrap().status, "ready");
    assert_eq!(f.state()["initial_commit"], head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}
#[test]
fn native_signing_failure_is_actionable_and_does_not_publish() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    git(&f, &p, &["config", "commit.gpgsign", "true"]);
    git(&f, &p, &["config", "gpg.program", "/bin/false"]);
    let e = run(request(), &mut f.env()).unwrap_err();
    assert_eq!(e.code, "credential_required", "{e:?}");
    assert!(
        !f.git(&p, &["rev-parse", "--verify", "HEAD"])
            .status
            .success()
    );
    assert!(!p.join(".git/index").exists());
}
#[test]
fn setup_bypasses_hooks_and_clean_filters_without_changing_config() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    let hook = p.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\ntouch hook-ran\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(p.join(".gitattributes"), "*.md filter=poison\n").unwrap();
    git(
        &f,
        &p,
        &["config", "filter.poison.clean", "touch filter-ran; cat"],
    );
    git(&f, &p, &["config", "filter.poison.required", "true"]);
    finished(&f);
    assert!(!p.join("hook-ran").exists());
    assert!(!p.join("filter-ran").exists());
    assert_eq!(
        git(&f, &p, &["show", "HEAD:README.md"]),
        "# my\\-project\n\nSee [CONTRIBUTING.md](CONTRIBUTING.md) for issues and contributions."
    );
}

fn interrupt_at(f: &Fixture, boundary: Boundary) {
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |b, _| {
        if b == boundary {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "interrupted");
}
#[test]
fn each_publication_boundary_recovers_or_blocks_unproven_effects() {
    for boundary in [
        Boundary::ScaffoldIntent,
        Boundary::ScaffoldWritten,
        Boundary::AttributionIntent,
        Boundary::AttributionWritten,
        Boundary::CommitIntent,
        Boundary::CommitCreated,
        Boundary::CommitPrepared,
        Boundary::RefPublished,
        Boundary::IndexPublished,
    ] {
        let f = Fixture::new();
        interrupt_at(&f, boundary);
        let id = f.state()["id"].clone();
        if matches!(
            boundary,
            Boundary::AttributionIntent | Boundary::CommitIntent | Boundary::CommitCreated
        ) {
            assert_eq!(
                run(request(), &mut f.env()).unwrap_err().code,
                "state_conflict",
                "{boundary:?}"
            );
        } else {
            finished(&f);
            assert_eq!(
                git(
                    &f,
                    &f.parent.join("my-project"),
                    &["rev-list", "--count", "HEAD"]
                ),
                "1",
                "{boundary:?}"
            );
        }
        assert_eq!(f.state()["id"], id);
    }
}
#[test]
fn completed_commit_preserves_later_history_staging_and_scaffold_edits() {
    let f = Fixture::new();
    finished(&f);
    let p = f.parent.join("my-project");
    let initial = git(&f, &p, &["rev-parse", "HEAD"]);
    fs::write(p.join("README.md"), "edited\n").unwrap();
    git(&f, &p, &["add", "README.md"]);
    git(&f, &p, &["commit", "-m", "later"]);
    fs::write(p.join("README.md"), "staged later\n").unwrap();
    git(&f, &p, &["add", "README.md"]);
    fs::write(p.join("README.md"), "unstaged later\n").unwrap();
    fs::remove_file(p.join("CLAUDE.md")).unwrap();
    let index = fs::read(p.join(".git/index")).unwrap();
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    finished(&f);
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(f.state()["initial_commit"], initial);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(p.join("README.md")).unwrap(),
        "unstaged later\n"
    );
    assert!(!p.join("CLAUDE.md").exists());
}
#[test]
fn changed_staging_after_ref_publication_is_preserved_and_requires_reconciliation() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::RefPublished);
    let p = f.parent.join("my-project");
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    fs::write(p.join("precious"), "staged").unwrap();
    git(&f, &p, &["add", "precious"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}
#[test]
fn changed_head_after_candidate_preparation_is_preserved() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::CommitPrepared);
    let p = f.parent.join("my-project");
    fs::write(p.join("precious"), "commit").unwrap();
    git(&f, &p, &["add", "precious"]);
    git(&f, &p, &["commit", "-m", "later"]);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}
#[test]
fn manual_resolution_after_unrecorded_commit_preserves_user_content() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::CommitCreated);
    let p = f.parent.join("my-project");
    fs::write(p.join("README.md"), "manual choice").unwrap();
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
            ".agents",
            ".claude",
        ],
    );
    git(&f, &p, &["commit", "-m", "manual resolution"]);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    finished(&f);
    assert_eq!(f.state()["initial_commit"], head);
    assert_eq!(
        fs::read_to_string(p.join("README.md")).unwrap(),
        "manual choice"
    );
}
#[test]
fn edited_or_staged_generated_paths_stop_before_head_changes() {
    for staged in [false, true] {
        let f = Fixture::new();
        interrupt_at(&f, Boundary::ScaffoldComplete);
        let p = f.parent.join("my-project");
        if staged {
            git(&f, &p, &["add", "README.md"]);
        } else {
            fs::write(p.join("README.md"), "user edit").unwrap();
        }
        let index = fs::read(p.join(".git/index")).ok();
        assert_eq!(
            run(request(), &mut f.env()).unwrap_err().code,
            "state_conflict"
        );
        assert_eq!(fs::read(p.join(".git/index")).ok(), index);
        assert!(
            !f.git(&p, &["rev-parse", "--verify", "HEAD"])
                .status
                .success()
        );
    }
}
#[test]
fn existing_parent_setup_content_is_never_overwritten_by_setup_commit() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    git(&f, &p, &["config", "user.name", "User"]);
    git(&f, &p, &["config", "user.email", "user@example.test"]);
    fs::write(p.join("README.md"), "history content").unwrap();
    git(&f, &p, &["add", "README.md"]);
    git(&f, &p, &["commit", "-m", "user history"]);
    git(&f, &p, &["rm", "README.md"]);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}
#[test]
fn skipped_custom_guidance_is_preserved_and_warned() {
    let f = Fixture::new();
    let mut r = request();
    r.no_update_existing = Some(true);
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::MarkerRemoved {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(run(r.clone(), &mut env).unwrap_err().code, "interrupted");
    let p = f.parent.join("my-project");
    fs::write(p.join("AGENTS.md"), "custom instructions").unwrap();
    fs::write(p.join("AGENTS.override.md"), "override").unwrap();
    fs::create_dir_all(p.join(".agents/skills/weforge-radicle")).unwrap();
    fs::write(
        p.join(".agents/skills/weforge-radicle/SKILL.md"),
        "custom skill",
    )
    .unwrap();
    let ready = run(r.clone(), &mut f.env()).unwrap();
    assert!(
        ready
            .warnings
            .iter()
            .any(|w| w.contains("Skipped occupied AGENTS.md"))
    );
    assert!(
        ready
            .warnings
            .iter()
            .any(|w| w.contains("AGENTS.override.md"))
    );
    assert_eq!(
        fs::read_to_string(p.join("AGENTS.md")).unwrap(),
        "custom instructions"
    );
    assert_eq!(
        fs::read_to_string(p.join(".agents/skills/weforge-radicle/SKILL.md")).unwrap(),
        "custom skill"
    );
    assert!(git(&f, &p, &["ls-tree", "HEAD", "AGENTS.md"]).is_empty());
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let _ = run(r, &mut f.env());
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
}
#[test]
fn conflicting_attribution_environment_is_rejected_by_cli() {
    let f = Fixture::new();
    let out = f
        .command()
        .env("GIT_AUTHOR_NAME", "Imposter")
        .args([
            "new",
            "my-project",
            "--private",
            "--alias",
            "alice",
            "--json",
        ])
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "state_conflict");
    assert!(
        !f.git(
            &f.parent.join("my-project"),
            &["rev-parse", "--verify", "HEAD"]
        )
        .status
        .success()
    );
}
#[test]
fn invalid_native_alias_is_rejected_before_git_attribution() {
    let f = Fixture::new();
    let mut r = request();
    r.alias = Some("bad<alias>".into());
    let e = run(r, &mut f.env()).unwrap_err();
    assert_eq!(e.code, "state_conflict");
    assert!(
        !f.git(
            &f.parent.join("my-project"),
            &["config", "--local", "--get", "user.name"]
        )
        .status
        .success()
    );
}
#[test]
fn index_lock_is_never_assumed_stale() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::ScaffoldComplete);
    let p = f.parent.join("my-project");
    fs::write(p.join(".git/index.lock"), "other git process").unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(
        fs::read_to_string(p.join(".git/index.lock")).unwrap(),
        "other git process"
    );
}
#[test]
fn setup_help_discloses_hooks_filters_and_signing_policy() {
    let f = Fixture::new();
    let out = f.cli(&["new", "--help"]);
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(
        help.contains("hooks") && help.contains("filters") && help.contains("signing"),
        "{help}"
    );
}
#[test]
fn markdown_name_is_escaped_in_generated_readme() {
    let f = Fixture::new();
    let mut r = request();
    r.name = Some("my_project.v1".into());
    assert_eq!(run(r, &mut f.env()).unwrap().status, "ready");
    assert_eq!(
        fs::read_to_string(f.parent.join("my_project.v1/README.md")).unwrap(),
        "# my\\_project\\.v1\n\nSee [CONTRIBUTING.md](CONTRIBUTING.md) for issues and contributions.\n"
    );
}

#[test]
fn descendants_after_ref_or_index_publication_keep_later_staging() {
    for boundary in [Boundary::RefPublished, Boundary::IndexPublished] {
        let f = Fixture::new();
        interrupt_at(&f, boundary);
        let p = f.parent.join("my-project");
        let initial = git(&f, &p, &["rev-parse", "HEAD"]);
        // User explicitly resolves the pending index by staging the setup paths.
        git(
            &f,
            &p,
            &[
                "add",
                "README.md",
                "CONTRIBUTING.md",
                "AGENTS.md",
                "CLAUDE.md",
                ".agents",
                ".claude",
            ],
        );
        fs::write(p.join("later"), "later commit").unwrap();
        git(&f, &p, &["add", "later"]);
        git(&f, &p, &["commit", "-m", "manual reconciliation"]);
        fs::write(p.join("later"), "later staging").unwrap();
        git(&f, &p, &["add", "later"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        let head = git(&f, &p, &["rev-parse", "HEAD"]);
        finished(&f);
        assert_eq!(f.state()["initial_commit"], initial);
        assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    }
}
#[test]
fn manually_committed_setup_after_candidate_preparation_can_resume() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::CommitPrepared);
    let p = f.parent.join("my-project");
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
            ".agents",
            ".claude",
        ],
    );
    git(&f, &p, &["commit", "-m", "manual candidate replacement"]);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    finished(&f);
    assert_eq!(f.state()["initial_commit"], head);
}
#[test]
fn human_report_includes_shadowed_guidance_warning() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    fs::write(p.join("AGENTS.override.md"), "custom").unwrap();
    let ready = run(request(), &mut f.env()).unwrap();
    let report = weforge::report::render(&ready, false);
    assert!(report.contains("AGENTS.override.md"), "{report}");
}
#[test]
fn split_index_retains_user_modes_flags_and_staged_symlink() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    fs::write(p.join("executable"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(p.join("executable"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("executable", p.join("link")).unwrap();
    git(&f, &p, &["add", "executable", "link"]);
    git(
        &f,
        &p,
        &["update-index", "--assume-unchanged", "executable"],
    );
    git(&f, &p, &["update-index", "--split-index"]);
    let before = git(&f, &p, &["ls-files", "--stage", "-v"]);
    finished(&f);
    let after = git(&f, &p, &["ls-files", "--stage", "-v"]);
    for line in before.lines() {
        assert!(after.lines().any(|l| l == line), "{line}\n{after}");
    }
    assert!(git(&f, &p, &["ls-tree", "HEAD", "executable", "link"]).is_empty());
}
#[test]
fn unresolved_index_entries_are_preserved_without_a_setup_commit() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    fs::write(p.join("conflict"), "blob").unwrap();
    let oid = git(&f, &p, &["hash-object", "-w", "conflict"]);
    let mut env = f.env();
    let out = env
        .processes
        .execute_with_input(
            &p,
            "git",
            &["update-index", "--index-info"],
            std::time::Duration::from_secs(10),
            format!("100644 {oid} 1\tconflict\n100644 {oid} 2\tconflict\n").as_bytes(),
        )
        .unwrap();
    assert!(out.status.success());
    let index = fs::read(p.join(".git/index")).unwrap();
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}
#[test]
fn changed_uncertain_scaffold_write_is_not_adopted() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::ScaffoldWritten);
    let p = f.parent.join("my-project");
    fs::write(p.join("README.md"), "modified before readback").unwrap();
    assert_eq!(
        run(request(), &mut f.env()).unwrap_err().code,
        "state_conflict"
    );
    assert_eq!(
        fs::read_to_string(p.join("README.md")).unwrap(),
        "modified before readback"
    );
}
#[test]
fn configured_ssh_signing_produces_a_signed_setup_commit() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    let key = f.home.join("signing");
    let env = f.env();
    let out = env
        .processes
        .execute(
            &f.home,
            "ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-f", key.to_str().unwrap()],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert!(out.status.success());
    git(&f, &p, &["config", "gpg.format", "ssh"]);
    git(
        &f,
        &p,
        &["config", "user.signingkey", key.to_str().unwrap()],
    );
    git(&f, &p, &["config", "commit.gpgsign", "true"]);
    finished(&f);
    assert!(
        git(&f, &p, &["cat-file", "commit", "HEAD"])
            .contains("gpgsig -----BEGIN SSH SIGNATURE-----")
    );
}

#[test]
fn changed_git_directory_before_commit_is_not_used_for_effects() {
    let f = Fixture::new();
    let p = f.parent.join("my-project");
    let foreign = f.temp.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    git(
        &f,
        &foreign,
        &["init", "--template=", "--initial-branch=main"],
    );
    let foreign_git = foreign.join(".git");
    let config = fs::read(foreign_git.join("config")).unwrap();
    let link = foreign_git.clone();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |b, setup| {
        if b == Boundary::ScaffoldComplete {
            fs::rename(setup.path.join(".git"), setup.path.join("saved-git")).unwrap();
            symlink(&link, setup.path.join(".git")).unwrap();
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert_eq!(fs::read(foreign_git.join("config")).unwrap(), config);
    assert!(!foreign_git.join("index").exists());
    assert!(p.join("saved-git").is_dir());
}
#[test]
fn changed_attribution_during_preparation_is_not_published() {
    let f = Fixture::new();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(|b, setup| {
        if b == Boundary::CommitIntent {
            let path = setup.path.join(".git/config");
            let data = fs::read_to_string(&path).unwrap();
            fs::write(path, data.replace("name = alice", "name = Mallory")).unwrap();
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert!(
        !f.git(
            &f.parent.join("my-project"),
            &["rev-parse", "--verify", "HEAD"]
        )
        .status
        .success()
    );
}

#[test]
fn noninteractive_signing_timeout_requires_credentials_without_publishing() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    let signer = f.home.join("waiting-signer");
    fs::write(&signer, "#!/bin/sh\nsleep 5\n").unwrap();
    fs::set_permissions(&signer, fs::Permissions::from_mode(0o700)).unwrap();
    git(&f, &p, &["config", "commit.gpgsign", "true"]);
    git(&f, &p, &["config", "gpg.program", signer.to_str().unwrap()]);
    let mut env = f.env();
    env.processes.probe_timeout = std::time::Duration::from_secs(1);
    let e = run(request(), &mut env).unwrap_err();
    assert_eq!(e.code, "credential_required", "{}", e.message);
    assert!(
        !f.git(&p, &["rev-parse", "--verify", "HEAD"])
            .status
            .success()
    );
}

#[test]
fn no_commit_rejects_partial_and_unrelated_manual_commits() {
    for path in ["README.md", "unrelated"] {
        let f = Fixture::new();
        let mut r = request();
        r.no_commit = Some(true);
        assert_eq!(
            run(r.clone(), &mut f.env()).unwrap_err().code,
            "initial_commit_required"
        );
        let p = f.parent.join("my-project");
        if path == "unrelated" {
            fs::write(p.join(path), "user work").unwrap();
        }
        git(&f, &p, &["add", path]);
        git(&f, &p, &["commit", "-m", "partial manual commit"]);
        let head = git(&f, &p, &["rev-parse", "HEAD"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        let e = run(r, &mut f.env()).unwrap_err();
        assert_eq!(e.code, "initial_commit_required", "{path}: {}", e.message);
        assert!(f.state()["initial_commit"].is_null());
        assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    }
}
#[test]
fn no_commit_rejects_wrong_scaffold_modes_and_link_targets() {
    for kind in [
        "file-link",
        "external-link",
        "executable-readme",
        "directory-readme",
    ] {
        let f = Fixture::new();
        let mut r = request();
        r.no_commit = Some(true);
        assert_eq!(
            run(r.clone(), &mut f.env()).unwrap_err().code,
            "initial_commit_required"
        );
        let p = f.parent.join("my-project");
        let link = p.join(".claude/skills/weforge-radicle");
        match kind {
            "file-link" => {
                fs::remove_file(&link).unwrap();
                fs::write(&link, "../../.agents/skills/weforge-radicle").unwrap();
            }
            "external-link" => {
                fs::remove_file(&link).unwrap();
                symlink(&f.home, &link).unwrap();
            }
            "executable-readme" => {
                fs::set_permissions(p.join("README.md"), fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            _ => {
                fs::remove_file(p.join("README.md")).unwrap();
                fs::create_dir(p.join("README.md")).unwrap();
                fs::write(p.join("README.md/child"), "user").unwrap();
            }
        }
        git(
            &f,
            &p,
            &[
                "add",
                "README.md",
                "CONTRIBUTING.md",
                "AGENTS.md",
                "CLAUDE.md",
                ".agents",
                ".claude",
            ],
        );
        git(&f, &p, &["commit", "-m", "incorrect structure"]);
        let e = run(r, &mut f.env()).unwrap_err();
        assert_eq!(e.code, "initial_commit_required", "{kind}: {}", e.message);
        assert!(f.state()["initial_commit"].is_null());
    }
}

#[test]
fn no_update_existing_skips_link_when_agents_target_escapes_project() {
    for no_commit in [false, true] {
        let f = Fixture::new();
        let mut r = request();
        r.no_update_existing = Some(true);
        r.no_commit = Some(no_commit);
        let mut env = f.env();
        env.fault_hook = Some(Box::new(|b, _| {
            if b == Boundary::MarkerRemoved {
                Err(Error::interrupted())
            } else {
                Ok(())
            }
        }));
        assert_eq!(run(r.clone(), &mut env).unwrap_err().code, "interrupted");
        let p = f.parent.join("my-project");
        let external = f.temp.path().join("external-agents");
        fs::create_dir_all(external.join("skills/weforge-radicle")).unwrap();
        fs::write(
            external.join("skills/weforge-radicle/SKILL.md"),
            "external instructions",
        )
        .unwrap();
        symlink(&external, p.join(".agents")).unwrap();
        let outcome = run(r.clone(), &mut f.env());
        let report = match &outcome {
            Ok(ready) => ready.clone(),
            Err(e) => e.report(),
        };
        let link = ".claude/skills/weforge-radicle";
        assert!(
            fs::symlink_metadata(p.join(link)).is_err(),
            "must not expose external guidance through a generated link"
        );
        assert_eq!(f.state()["scaffold"][link]["skipped"], true);
        assert!(report.warnings.iter().any(|w| w.contains(link)));
        assert_eq!(
            fs::read_to_string(external.join("skills/weforge-radicle/SKILL.md")).unwrap(),
            "external instructions"
        );
        if no_commit {
            assert_eq!(outcome.unwrap_err().code, "initial_commit_required");
            git(
                &f,
                &p,
                &[
                    "add",
                    "README.md",
                    "CONTRIBUTING.md",
                    "AGENTS.md",
                    "CLAUDE.md",
                ],
            );
            git(
                &f,
                &p,
                &["commit", "-m", "selected scaffold with explicit skips"],
            );
            assert_eq!(run(r, &mut f.env()).unwrap().status, "ready");
        } else {
            assert_eq!(outcome.unwrap().status, "ready");
        }
        assert!(git(&f, &p, &["ls-tree", "HEAD", "--", link]).is_empty());
    }
}

#[test]
fn git_replacement_before_lock_never_receives_lock_index_or_scratch() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    for replace_root in [false, true] {
        let f = Fixture::new();
        let foreign = f.temp.path().join("foreign");
        fs::create_dir(&foreign).unwrap();
        git(
            &f,
            &foreign,
            &["init", "--template=", "--initial-branch=main"],
        );
        let foreign_git = foreign.join(".git");
        let observed = Arc::new(AtomicBool::new(false));
        let watch = observed.clone();
        let target = foreign.clone();
        let inspect = foreign_git.clone();
        let mut env = f.env();
        env.fault_hook = Some(Box::new(move |b, setup| {
            if b == Boundary::BeforeIndexLock {
                if replace_root {
                    fs::rename(&setup.path, setup.parent.join("saved-root")).unwrap();
                    symlink(&target, &setup.path).unwrap();
                } else {
                    fs::rename(setup.path.join(".git"), setup.path.join("saved-git")).unwrap();
                    symlink(target.join(".git"), setup.path.join(".git")).unwrap();
                }
            }
            if b == Boundary::IndexLocked {
                watch.store(inspect.join("index.lock").exists(), Ordering::SeqCst);
            }
            Ok(())
        }));
        let e = run(request(), &mut env).unwrap_err();
        assert!(
            if replace_root {
                f.parent.join("saved-root").is_dir()
            } else {
                f.parent.join("my-project/saved-git").is_dir()
            },
            "lock boundary must be reached"
        );
        assert!(
            !observed.load(Ordering::SeqCst),
            "foreign Git received even a transient index.lock"
        );
        assert_eq!(e.code, "state_conflict");
        assert!(!foreign_git.join("index.lock").exists());
        assert!(!foreign_git.join("index").exists());
        assert!(!fs::read_dir(&foreign_git).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("weforge-commit-")
        }));
    }
}
#[test]
fn git_replacement_before_scratch_does_not_create_foreign_scratch() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let f = Fixture::new();
    let foreign = f.temp.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    git(
        &f,
        &foreign,
        &["init", "--template=", "--initial-branch=main"],
    );
    let target = foreign.join(".git");
    let inspect = target.clone();
    let observed = Arc::new(AtomicBool::new(false));
    let watch = observed.clone();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |b, setup| {
        if b == Boundary::BeforeCommitScratch {
            fs::rename(setup.path.join(".git"), setup.path.join("saved-git")).unwrap();
            symlink(&target, setup.path.join(".git")).unwrap();
        }
        if b == Boundary::CommitScratchCreated {
            watch.store(
                fs::read_dir(&inspect).unwrap().any(|e| {
                    e.unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("weforge-commit-")
                }),
                Ordering::SeqCst,
            );
        }
        Ok(())
    }));
    assert_eq!(run(request(), &mut env).unwrap_err().code, "state_conflict");
    assert!(
        f.parent.join("my-project/saved-git").is_dir(),
        "scratch boundary must be reached"
    );
    assert!(
        !observed.load(Ordering::SeqCst),
        "foreign Git received scratch directory"
    );
}
#[test]
fn git_replacement_before_index_rename_preserves_foreign_index_and_lock() {
    let f = Fixture::new();
    let foreign = f.temp.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    git(
        &f,
        &foreign,
        &["init", "--template=", "--initial-branch=main"],
    );
    let foreign_git = foreign.join(".git");
    fs::write(foreign_git.join("index"), "foreign index").unwrap();
    fs::write(foreign_git.join("index.lock"), "foreign lock").unwrap();
    let target = foreign_git.clone();
    let mut env = f.env();
    env.fault_hook = Some(Box::new(move |b, setup| {
        if b == Boundary::BeforeIndexRename {
            fs::rename(setup.path.join(".git"), setup.path.join("saved-git")).unwrap();
            symlink(&target, setup.path.join(".git")).unwrap();
        }
        Ok(())
    }));
    let error = run(request(), &mut env).unwrap_err();
    assert!(
        f.parent.join("my-project/saved-git").is_dir(),
        "rename boundary must be reached"
    );
    assert_eq!(
        fs::read(foreign_git.join("index")).unwrap(),
        b"foreign index"
    );
    assert_eq!(
        fs::read(foreign_git.join("index.lock")).unwrap(),
        b"foreign lock"
    );
    assert_eq!(
        error.code, "state_conflict",
        "replacement must block completion"
    );
    assert!(f.state()["initial_commit"].is_null());
}
#[test]
fn git_replacement_at_native_launch_never_publishes_foreign_ref() {
    let f = Fixture::new();
    pause(&f);
    let p = f.parent.join("my-project");
    let foreign = f.temp.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    git(
        &f,
        &foreign,
        &["init", "--template=", "--initial-branch=main"],
    );
    // Let the foreign repository see the candidate object; a mistaken update-ref
    // can then succeed, so this regression detects publication, not just an error.
    fs::create_dir_all(foreign.join(".git/objects/info")).unwrap();
    fs::write(
        foreign.join(".git/objects/info/alternates"),
        format!("{}\n", p.join("saved-git/objects").display()),
    )
    .unwrap();
    let mut env = git_wrapper(
        &f,
        r#"case " $* " in
  *" update-ref "*) mv "$TASK_ROOT/.git" "$TASK_ROOT/saved-git"; ln -s "$FOREIGN_GIT" "$TASK_ROOT/.git";;
esac"#,
    );
    env.processes
        .variables
        .insert("TASK_ROOT".into(), p.clone().into_os_string());
    env.processes
        .variables
        .insert("FOREIGN_GIT".into(), foreign.join(".git").into_os_string());
    let _ = run(request(), &mut env);
    assert!(
        p.join("saved-git").is_dir(),
        "native update-ref must be reached"
    );
    assert!(
        !f.git(&foreign, &["rev-parse", "--verify", "HEAD"])
            .status
            .success(),
        "native Git published the setup candidate in a foreign repository"
    );
}

#[test]
fn uncertain_scaffold_accepts_verified_manual_commit_without_overwrite() {
    let f = Fixture::new();
    interrupt_at(&f, Boundary::ScaffoldWritten);
    let p = f.parent.join("my-project");
    fs::write(p.join("README.md"), "my manually resolved guide\n").unwrap();
    git(&f, &p, &["config", "user.name", "alice"]);
    git(&f, &p, &["config", "user.email", "alice@example.test"]);
    git(&f, &p, &["add", "README.md"]);
    git(&f, &p, &["commit", "-m", "Resolve interrupted guidance"]);
    let manual = git(&f, &p, &["rev-parse", "HEAD"]);
    finished(&f);
    assert_eq!(
        fs::read_to_string(p.join("README.md")).unwrap(),
        "my manually resolved guide\n"
    );
    assert_eq!(
        git(&f, &p, &["show", "HEAD:README.md"]),
        "my manually resolved guide"
    );
    assert!(
        f.git(&p, &["merge-base", "--is-ancestor", &manual, "HEAD"])
            .status
            .success()
    );
    assert_eq!(
        f.state()["scaffold"]["README.md"]["manual_resolution"],
        manual
    );
}

fn adopted_env(f: &Fixture, root: &Path) -> weforge::setup::Environment {
    let mut env = f.env();
    root.clone_into(&mut env.cwd);
    env
}
fn adopt_pause(f: &Fixture, root: &Path, boundary: Boundary) {
    let mut env = adopted_env(f, root);
    env.fault_hook = Some(Box::new(move |b, _| {
        if b == boundary {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    let e = run(adoption_request(), &mut env).unwrap_err();
    assert_eq!(e.code, "interrupted", "{boundary:?}: {}", e.message);
}
fn adopt_ready(f: &Fixture, root: &Path) -> weforge::report::Report {
    let ready = run(adoption_request(), &mut adopted_env(f, root))
        .unwrap_or_else(|e| panic!("{}: {}", e.code, e.message));
    assert_eq!(ready.status, "ready");
    ready
}

fn default_operation(f: &Fixture, root: &Path, no_commit: bool) -> Setup {
    let mut request = adoption_request();
    request.no_update_existing = None;
    request.no_commit = no_commit.then_some(true);
    let branch = git(f, root, &["branch", "--show-current"]);
    let head = f
        .git(root, &["rev-parse", "--verify", "HEAD"])
        .status
        .success()
        .then(|| git(f, root, &["rev-parse", "HEAD"]));
    let setup = Setup::adopt(
        root,
        f.home.clone(),
        Choices::from_request(&request),
        branch,
        head,
    )
    .unwrap();
    state::private_dir(setup.journal().parent().unwrap()).unwrap();
    setup.save().unwrap();
    setup
}

fn default_scaffold(f: &Fixture, root: &Path, no_commit: bool) -> Setup {
    let mut setup = default_operation(f, root, no_commit);
    scaffold::ensure(&mut setup, &mut adopted_env(f, root)).unwrap();
    setup
}

fn append_asset(path: &str) -> &'static str {
    match path {
        "CONTRIBUTING.md" => include_str!("../assets/scaffold/append/CONTRIBUTING.md"),
        "AGENTS.md" => include_str!("../assets/scaffold/append/AGENTS.md"),
        "CLAUDE.md" => include_str!("../assets/scaffold/CLAUDE.md"),
        _ => unreachable!(),
    }
}

// Task 1 exercises the default policy below the intentionally retained CLI gate.
#[test]
fn default_scaffold_journals_and_appends_clean_and_mixed_tracked_guidance() {
    let f = Fixture::new();
    let p = independent(&f, true);
    for path in ["README.md", "CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        fs::write(p.join(path), format!("original {path}\n")).unwrap();
    }
    fs::set_permissions(p.join("AGENTS.md"), fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
        ],
    );
    git(&f, &p, &["commit", "-m", "Existing project guidance"]);
    for path in ["AGENTS.md", "CLAUDE.md"] {
        fs::write(p.join(path), format!("staged {path}\n")).unwrap();
        git(&f, &p, &["add", path]);
        fs::write(p.join(path), format!("working {path}\n")).unwrap();
    }
    let index = fs::read(p.join(".git/index")).unwrap();
    let readme = fs::read(p.join("README.md")).unwrap();

    let setup = default_scaffold(&f, &p, false);

    assert_eq!(setup.schema_version, 2);
    assert_eq!(fs::read(p.join("README.md")).unwrap(), readme);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    let state = serde_json::to_value(&setup).unwrap();
    assert_eq!(
        state,
        serde_json::from_slice::<serde_json::Value>(&fs::read(setup.journal()).unwrap()).unwrap()
    );
    assert_eq!(state["scaffold"]["README.md"]["action"], "skip");
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        let before = if path == "CONTRIBUTING.md" {
            format!("original {path}\n")
        } else {
            format!("working {path}\n")
        };
        let suffix = format!("\n\n{}", append_asset(path));
        assert_eq!(
            fs::read_to_string(p.join(path)).unwrap(),
            format!("{before}{suffix}")
        );
        assert_eq!(state["scaffold"][path]["action"], "append");
        assert_eq!(state["scaffold"][path]["append"]["working_before"], before);
        assert_eq!(state["scaffold"][path]["append"]["suffix"], suffix);
        assert_eq!(state["scaffold"][path]["append"]["index_flags"], "ordinary");
        assert_eq!(
            state["scaffold"][path]["append"]["head_mode"],
            state["scaffold"][path]["mode"]
        );
        assert_eq!(
            state["scaffold"][path]["append"]["index_mode"],
            state["scaffold"][path]["mode"]
        );
        assert!(state["scaffold"][path]["append"]["head_blob"].is_string());
        assert!(state["scaffold"][path]["append"]["index_blob"].is_string());
        assert_eq!(state["scaffold"][path]["transition"], "complete");
    }
    assert_eq!(
        state["scaffold"][".agents/skills/weforge-radicle/SKILL.md"]["action"],
        "create"
    );
    assert_eq!(
        state["scaffold"][".claude/skills/weforge-radicle"]["action"],
        "create"
    );
    assert_eq!(
        fs::metadata(p.join("AGENTS.md"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn default_adoption_commits_only_suffixes_and_preserves_separate_user_states() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let heads = [
        ("CONTRIBUTING.md", "contributing head\n"),
        ("AGENTS.md", "agents head\n"),
        ("CLAUDE.md", "claude head\n"),
    ];
    fs::write(p.join("README.md"), "readme head\n").unwrap();
    fs::write(p.join("deleted.txt"), "delete me\n").unwrap();
    fs::write(p.join("flagged.txt"), "flagged\n").unwrap();
    for (path, content) in heads {
        fs::write(p.join(path), content).unwrap();
    }
    fs::set_permissions(p.join("AGENTS.md"), fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "deleted.txt",
            "flagged.txt",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
        ],
    );
    git(&f, &p, &["commit", "-m", "Document baselines"]);
    let parent = git(&f, &p, &["rev-parse", "HEAD"]);
    git(
        &f,
        &p,
        &["update-index", "--assume-unchanged", "flagged.txt"],
    );
    git(&f, &p, &["update-index", "--split-index"]);
    let flagged = git(&f, &p, &["ls-files", "--stage", "-v", "flagged.txt"]);

    let mut index_before = std::collections::BTreeMap::new();
    let mut working_before = std::collections::BTreeMap::new();
    for (path, head_content) in heads {
        let staged = format!("{head_content}{path} staged\n");
        let working = format!("{staged}{path} unstaged\n");
        fs::write(p.join(path), &staged).unwrap();
        git(&f, &p, &["add", path]);
        fs::write(p.join(path), &working).unwrap();
        index_before.insert(path, staged.into_bytes());
        working_before.insert(path, working.into_bytes());
    }
    fs::write(p.join("README.md"), "readme staged\n").unwrap();
    git(&f, &p, &["add", "README.md"]);
    fs::write(p.join("README.md"), "readme working\n").unwrap();
    fs::write(p.join("user.txt"), "user staged\n").unwrap();
    git(&f, &p, &["add", "user.txt"]);
    fs::write(p.join("user.txt"), "user working\n").unwrap();
    git(&f, &p, &["rm", "deleted.txt"]);
    fs::write(p.join("untracked.txt"), "untracked\n").unwrap();

    let mut request = adoption_request();
    request.no_update_existing = None;
    let ready = run(request.clone(), &mut adopted_env(&f, &p))
        .unwrap_or_else(|error| panic!("{}: {}", error.code, error.message));
    let setup = git(&f, &p, &["rev-parse", "HEAD"]);

    assert_eq!(ready.initial_commit.as_deref(), Some(setup.as_str()));
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD^"]), parent);
    assert_eq!(
        git(
            &f,
            &p,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
        ),
        ".agents/skills/weforge-radicle/SKILL.md\n.claude/skills/weforge-radicle\nAGENTS.md\nCLAUDE.md\nCONTRIBUTING.md"
    );
    for (path, head_content) in heads {
        let suffix = format!("\n\n{}", append_asset(path));
        assert_eq!(
            f.git(&p, &["show", &format!("HEAD:{path}")]).stdout,
            [head_content.as_bytes(), suffix.as_bytes()].concat(),
            "setup tree for {path}"
        );
        assert_eq!(
            f.git(&p, &["show", &format!(":{path}")]).stdout,
            [index_before[path].as_slice(), suffix.as_bytes()].concat(),
            "replacement index for {path}"
        );
        assert_eq!(
            fs::read(p.join(path)).unwrap(),
            [working_before[path].as_slice(), suffix.as_bytes()].concat(),
            "working file for {path}"
        );
    }
    assert!(git(&f, &p, &["ls-tree", "HEAD", "AGENTS.md"]).starts_with("100755 blob "));
    assert!(git(&f, &p, &["ls-files", "--stage", "AGENTS.md"]).starts_with("100755 "));
    assert_eq!(git(&f, &p, &["show", "HEAD:README.md"]), "readme head");
    assert_eq!(git(&f, &p, &["show", ":README.md"]), "readme staged");
    assert_eq!(fs::read(p.join("README.md")).unwrap(), b"readme working\n");
    assert_eq!(git(&f, &p, &["show", "HEAD:user.txt"]), "original");
    assert_eq!(git(&f, &p, &["show", ":user.txt"]), "user staged");
    assert_eq!(fs::read(p.join("user.txt")).unwrap(), b"user working\n");
    assert!(!p.join("deleted.txt").exists());
    assert!(git(&f, &p, &["diff", "--cached", "--name-only"]).contains("deleted.txt"));
    assert_eq!(fs::read(p.join("untracked.txt")).unwrap(), b"untracked\n");
    assert_eq!(
        git(&f, &p, &["ls-files", "--stage", "-v", "flagged.txt"]),
        flagged
    );
    assert_eq!(f.state()["schema_version"], 2);

    let index = fs::read(p.join(".git/index")).unwrap();
    let rerun = run(request, &mut adopted_env(&f, &p.join("sub"))).unwrap();
    assert_eq!(rerun.initial_commit, ready.initial_commit);
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), setup);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}

#[test]
fn default_adoption_preserves_empty_crlf_and_missing_newline_views_exactly() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let views = [
        (
            "CONTRIBUTING.md",
            b"".as_slice(),
            b"staged without newline".as_slice(),
            b"working\r\n".as_slice(),
        ),
        (
            "AGENTS.md",
            b"head\r\n".as_slice(),
            b"staged\r\nedit\r\n".as_slice(),
            b"working without newline".as_slice(),
        ),
        (
            "CLAUDE.md",
            b"head without newline".as_slice(),
            b"".as_slice(),
            b"working\r\nwithout final newline".as_slice(),
        ),
    ];
    for (path, head, _, _) in views {
        fs::write(p.join(path), head).unwrap();
    }
    fs::set_permissions(p.join("AGENTS.md"), fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &f,
        &p,
        &["add", "CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"],
    );
    git(&f, &p, &["commit", "-m", "Document byte baselines"]);
    for (path, _, index, working) in views {
        fs::write(p.join(path), index).unwrap();
        git(&f, &p, &["add", path]);
        fs::write(p.join(path), working).unwrap();
    }

    let mut request = adoption_request();
    request.no_update_existing = None;
    run(request, &mut adopted_env(&f, &p)).unwrap();

    for (path, head, index, working) in views {
        let suffix = format!("\n\n{}", append_asset(path));
        assert_eq!(
            f.git(&p, &["show", &format!("HEAD:{path}")]).stdout,
            [head, suffix.as_bytes()].concat(),
            "setup tree for {path}"
        );
        assert_eq!(
            f.git(&p, &["show", &format!(":{path}")]).stdout,
            [index, suffix.as_bytes()].concat(),
            "replacement index for {path}"
        );
        assert_eq!(
            fs::read(p.join(path)).unwrap(),
            [working, suffix.as_bytes()].concat(),
            "working file for {path}"
        );
    }
    assert!(git(&f, &p, &["ls-tree", "HEAD", "AGENTS.md"]).starts_with("100755 blob "));
    assert!(git(&f, &p, &["ls-files", "--stage", "AGENTS.md"]).starts_with("100755 "));
}

#[test]
fn default_scaffold_skips_oversized_and_non_utf8_guidance_without_reading_or_rewriting_it() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let oversized = vec![b'x'; 1024 * 1024];
    let non_utf8 = b"owner instructions\n\xff\n";
    fs::write(p.join("CONTRIBUTING.md"), &oversized).unwrap();
    fs::write(p.join("AGENTS.md"), non_utf8).unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md", "AGENTS.md"]);
    git(&f, &p, &["commit", "-m", "Exceptional guidance"]);

    let setup = default_scaffold(&f, &p, false);

    let state = serde_json::to_value(&setup).unwrap();
    for path in ["CONTRIBUTING.md", "AGENTS.md"] {
        assert_eq!(state["scaffold"][path]["action"], "skip", "{path}");
        assert!(setup.warnings.iter().any(|warning| warning.contains(path)));
    }
    assert_eq!(fs::read(p.join("CONTRIBUTING.md")).unwrap(), oversized);
    assert_eq!(fs::read(p.join("AGENTS.md")).unwrap(), non_utf8);
}

#[test]
fn default_adoption_handles_unborn_automatic_and_manual_prerequisites() {
    for no_commit in [false, true] {
        let f = Fixture::new();
        let p = independent(&f, false);
        if no_commit {
            fs::write(p.join("CONTRIBUTING.md"), "unborn owner guide\n").unwrap();
        }
        let index = fs::read(p.join(".git/index")).unwrap();
        let mut request = adoption_request();
        request.no_update_existing = None;
        request.no_commit = no_commit.then_some(true);
        let outcome = run(request.clone(), &mut adopted_env(&f, &p));
        if no_commit {
            assert_eq!(outcome.unwrap_err().code, "initial_commit_required");
            assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
            assert!(
                fs::read_to_string(p.join("CONTRIBUTING.md"))
                    .unwrap()
                    .ends_with(append_asset("CONTRIBUTING.md"))
            );
            git(&f, &p, &["commit", "-m", "Owner initial commit"]);
            let head = git(&f, &p, &["rev-parse", "HEAD"]);
            let after_commit_index = fs::read(p.join(".git/index")).unwrap();
            let ready = run(request, &mut adopted_env(&f, &p)).unwrap();
            assert_eq!(ready.initial_commit.as_deref(), Some(head.as_str()));
            assert_eq!(fs::read(p.join(".git/index")).unwrap(), after_commit_index);
        } else {
            let ready = outcome.unwrap();
            let head = ready.initial_commit.unwrap();
            assert_ne!(
                f.git(&p, &["show", &format!("{head}:user.txt")])
                    .status
                    .code(),
                Some(0)
            );
            assert_eq!(git(&f, &p, &["show", ":user.txt"]), "original");
            assert_eq!(fs::read(p.join("user.txt")).unwrap(), b"dirty work\n");
            assert!(
                f.git(&p, &["show", &format!("{head}:CONTRIBUTING.md")])
                    .status
                    .success()
            );
            assert_eq!(f.state()["schema_version"], 2);
        }
    }
}

#[test]
fn default_manual_adoption_with_existing_head_leaves_staging_untouched() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::write(p.join("CONTRIBUTING.md"), "committed guide\n").unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md"]);
    git(&f, &p, &["commit", "-m", "Existing guide"]);
    fs::write(p.join("CONTRIBUTING.md"), "staged guide\n").unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md"]);
    fs::write(p.join("CONTRIBUTING.md"), "working guide\n").unwrap();
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    let mut request = adoption_request();
    request.no_update_existing = None;
    request.no_commit = Some(true);

    let ready = run(request, &mut adopted_env(&f, &p)).unwrap();

    assert_eq!(ready.initial_commit.as_deref(), Some(head.as_str()));
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(p.join("CONTRIBUTING.md")).unwrap(),
        format!("working guide\n\n\n{}", append_asset("CONTRIBUTING.md"))
    );
    assert!(
        ready
            .warnings
            .iter()
            .any(|warning| warning.contains("uncommitted"))
    );
}

#[test]
fn default_automatic_unborn_rejects_an_original_document_without_a_baseline() {
    let f = Fixture::new();
    let p = independent(&f, false);
    fs::write(p.join("CONTRIBUTING.md"), "unborn owner guide\n").unwrap();
    let index = fs::read(p.join(".git/index")).unwrap();
    let content = fs::read(p.join("CONTRIBUTING.md")).unwrap();
    let mut request = adoption_request();
    request.no_update_existing = None;

    let error = run(request, &mut adopted_env(&f, &p)).unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("CONTRIBUTING.md"));
    assert!(error.message.contains("manually commit"));
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(p.join("CONTRIBUTING.md")).unwrap(), content);
    assert!(
        !f.git(&p, &["rev-parse", "--verify", "HEAD"])
            .status
            .success()
    );
}

#[test]
fn default_adoption_with_only_satisfied_and_skipped_actions_selects_head() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::write(p.join("README.md"), "owner readme\n").unwrap();
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        fs::write(
            p.join(path),
            format!("owner preface\n\n{}", append_asset(path)),
        )
        .unwrap();
    }
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
        ],
    );
    git(&f, &p, &["commit", "-m", "Existing complete guidance"]);
    fs::create_dir_all(p.join(".git/info")).unwrap();
    fs::write(p.join(".git/info/exclude"), ".agents/\n.claude/\n").unwrap();
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    let mut request = adoption_request();
    request.no_update_existing = None;

    let ready = run(request, &mut adopted_env(&f, &p)).unwrap();

    assert_eq!(ready.initial_commit.as_deref(), Some(head.as_str()));
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    let state = f.state();
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        assert_eq!(state["scaffold"][path]["action"], "satisfied");
    }
    assert_eq!(state["scaffold"]["README.md"]["action"], "skip");
}

#[test]
fn default_scaffold_recognizes_complete_guidance_without_duplicate_writes() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::write(
        p.join("CONTRIBUTING.md"),
        include_str!("../assets/scaffold/append/CONTRIBUTING.md"),
    )
    .unwrap();
    fs::write(
        p.join("AGENTS.md"),
        include_str!("../assets/scaffold/AGENTS.md").replace('\n', "\r\n"),
    )
    .unwrap();
    fs::write(p.join("CLAUDE.md"), "before\n  @AGENTS.md\t\nafter\n").unwrap();
    git(
        &f,
        &p,
        &["add", "CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"],
    );
    git(&f, &p, &["commit", "-m", "Existing complete guidance"]);
    let before = snapshot(&p);

    let setup = default_scaffold(&f, &p, false);

    let state = serde_json::to_value(&setup).unwrap();
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        assert_eq!(state["scaffold"][path]["action"], "satisfied");
    }
    let after = snapshot(&p);
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        assert_eq!(after.get(Path::new(path)), before.get(Path::new(path)));
    }
}

#[test]
fn default_scaffold_keeps_imports_inside_shorter_nested_claude_fences_inactive() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let fenced = "````markdown\n```\n@AGENTS.md\n```\n````\n";
    fs::write(p.join("CLAUDE.md"), fenced).unwrap();
    git(&f, &p, &["add", "CLAUDE.md"]);
    git(&f, &p, &["commit", "-m", "Existing fenced example"]);

    let mut setup = default_operation(&f, &p, false);
    let error = scaffold::ensure(&mut setup, &mut adopted_env(&f, &p)).unwrap_err();

    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("CLAUDE.md"), "{error}");
    assert!(error.message.contains("ambiguous"), "{error}");
    assert_eq!(fs::read_to_string(p.join("CLAUDE.md")).unwrap(), fenced);
    assert!(!p.join("README.md").exists());
}

#[test]
fn default_scaffold_rejects_ambiguous_or_inconsistent_views_before_writing() {
    for kind in ["ambiguous", "inconsistent"] {
        let f = Fixture::new();
        let p = independent(&f, true);
        fs::write(p.join("CONTRIBUTING.md"), "owner instructions\n").unwrap();
        git(&f, &p, &["add", "CONTRIBUTING.md"]);
        git(&f, &p, &["commit", "-m", "Existing guide"]);
        if kind == "ambiguous" {
            fs::write(
                p.join("CONTRIBUTING.md"),
                "owner instructions\n\n## Radicle\ncustom workflow\n",
            )
            .unwrap();
            git(&f, &p, &["add", "CONTRIBUTING.md"]);
        } else {
            fs::write(
                p.join("CONTRIBUTING.md"),
                format!("owner instructions\n\n{}", append_asset("CONTRIBUTING.md")),
            )
            .unwrap();
            git(&f, &p, &["add", "CONTRIBUTING.md"]);
        }
        let before = snapshot(&p);
        let mut setup = default_operation(&f, &p, false);
        let error = scaffold::ensure(&mut setup, &mut adopted_env(&f, &p)).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{kind}: {error:?}");
        assert!(error.message.contains("CONTRIBUTING.md"));
        assert!(error.message.contains("manually commit"));
        assert!(!error.message.contains("custom workflow"));
        let after = snapshot(&p);
        for (path, value) in before.iter().filter(|(path, _)| !path.starts_with(".git")) {
            assert_eq!(after.get(path), Some(value), "{kind}: {}", path.display());
        }
        assert!(!p.join("README.md").exists(), "{kind}");
    }
}

#[test]
fn default_scaffold_rejects_untracked_and_staged_new_guidance_without_absorbing_it() {
    for kind in ["untracked", "staged-new"] {
        let f = Fixture::new();
        let p = independent(&f, true);
        fs::write(p.join("AGENTS.md"), "owner instructions\n").unwrap();
        if kind == "staged-new" {
            git(&f, &p, &["add", "AGENTS.md"]);
        }
        let index = fs::read(p.join(".git/index")).unwrap();
        let mut setup = default_operation(&f, &p, false);
        let error = scaffold::ensure(&mut setup, &mut adopted_env(&f, &p)).unwrap_err();
        assert_eq!(error.code, "state_conflict", "{kind}: {error:?}");
        assert!(error.message.contains("AGENTS.md"));
        assert!(error.message.contains("committed baseline"));
        assert!(!error.message.contains("owner instructions"));
        assert_eq!(
            fs::read_to_string(p.join("AGENTS.md")).unwrap(),
            "owner instructions\n"
        );
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    }
}

#[test]
fn default_scaffold_skips_deleted_ignored_and_unsafe_guidance_targets() {
    let f = Fixture::new();
    let p = independent(&f, true);
    for path in ["CONTRIBUTING.md", "AGENTS.md"] {
        fs::write(p.join(path), "owner instructions\n").unwrap();
    }
    git(&f, &p, &["add", "CONTRIBUTING.md", "AGENTS.md"]);
    git(&f, &p, &["commit", "-m", "Existing guides"]);
    git(&f, &p, &["rm", "CONTRIBUTING.md"]);
    fs::remove_file(p.join("AGENTS.md")).unwrap();
    fs::create_dir_all(p.join(".git/info")).unwrap();
    fs::write(p.join(".git/info/exclude"), "CLAUDE.md\n").unwrap();

    let setup = default_scaffold(&f, &p, false);

    let state = serde_json::to_value(&setup).unwrap();
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        assert_eq!(state["scaffold"][path]["action"], "skip", "{path}");
        assert!(setup.warnings.iter().any(|warning| warning.contains(path)));
        assert!(!p.join(path).exists());
    }
}

#[test]
fn default_scaffold_preserves_an_unsafe_guidance_target_and_external_content() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let external = f.temp.path().join("external-guide");
    fs::write(&external, "precious external instructions\n").unwrap();
    symlink(&external, p.join("AGENTS.md")).unwrap();

    let setup = default_scaffold(&f, &p, false);

    let state = serde_json::to_value(&setup).unwrap();
    assert_eq!(state["scaffold"]["AGENTS.md"]["action"], "skip");
    assert_eq!(
        fs::read_to_string(&external).unwrap(),
        "precious external instructions\n"
    );
    assert_eq!(fs::read_link(p.join("AGENTS.md")).unwrap(), external);
    assert!(
        setup
            .warnings
            .iter()
            .any(|warning| warning.contains("AGENTS.md") && warning.contains("manually"))
    );
}

#[test]
fn default_manual_scaffold_appends_only_working_files_and_leaves_index_untouched() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::write(p.join("CONTRIBUTING.md"), "untracked owner guide\n").unwrap();
    fs::write(p.join("AGENTS.md"), "staged-new owner guide\n").unwrap();
    git(&f, &p, &["add", "AGENTS.md"]);
    fs::write(
        p.join("CLAUDE.md"),
        "example only\n```text\n@AGENTS.md\n```\n",
    )
    .unwrap();
    let index = fs::read(p.join(".git/index")).unwrap();
    let mut setup = default_operation(&f, &p, true);
    let error = scaffold::ensure(&mut setup, &mut adopted_env(&f, &p)).unwrap_err();
    assert_eq!(error.code, "state_conflict");
    assert!(error.message.contains("CLAUDE.md"));
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(p.join("CONTRIBUTING.md")).unwrap(),
        "untracked owner guide\n"
    );

    fs::write(p.join("CLAUDE.md"), "owner Claude guide\n").unwrap();
    let setup = default_scaffold(&f, &p, true);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    let state = serde_json::to_value(&setup).unwrap();
    for path in ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"] {
        assert_eq!(state["scaffold"][path]["action"], "append");
        assert_eq!(state["scaffold"][path]["append"]["index_flags"], "manual");
    }
}

#[test]
fn default_scaffold_reuses_only_exact_committed_skill_and_link_and_warns_on_shadowing() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::create_dir_all(p.join(".agents/skills/weforge-radicle")).unwrap();
    fs::create_dir_all(p.join(".claude/skills")).unwrap();
    fs::write(
        p.join(".agents/skills/weforge-radicle/SKILL.md"),
        include_str!("../assets/scaffold/weforge-radicle/SKILL.md"),
    )
    .unwrap();
    symlink(
        "../../.agents/skills/weforge-radicle",
        p.join(".claude/skills/weforge-radicle"),
    )
    .unwrap();
    fs::create_dir_all(p.join(".agents")).unwrap();
    fs::write(p.join(".agents/AGENTS.md"), "shadow\n").unwrap();
    git(&f, &p, &["add", ".agents", ".claude"]);
    git(&f, &p, &["commit", "-m", "Existing shared integration"]);

    let setup = default_scaffold(&f, &p, false);
    let state = serde_json::to_value(&setup).unwrap();
    for path in [
        ".agents/skills/weforge-radicle/SKILL.md",
        ".claude/skills/weforge-radicle",
    ] {
        assert_eq!(state["scaffold"][path]["action"], "satisfied");
    }
    assert!(
        setup
            .warnings
            .iter()
            .any(|warning| warning.contains(".agents/AGENTS.md") && warning.contains("shadow"))
    );
}

#[test]
fn default_scaffold_creates_missing_link_for_exact_committed_skill() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::create_dir_all(p.join(".agents/skills/weforge-radicle")).unwrap();
    fs::write(
        p.join(".agents/skills/weforge-radicle/SKILL.md"),
        include_str!("../assets/scaffold/weforge-radicle/SKILL.md"),
    )
    .unwrap();
    git(&f, &p, &["add", ".agents/skills/weforge-radicle/SKILL.md"]);
    git(&f, &p, &["commit", "-m", "Existing shared skill"]);

    let setup = default_scaffold(&f, &p, false);

    let state = serde_json::to_value(&setup).unwrap();
    assert_eq!(
        state["scaffold"][".agents/skills/weforge-radicle/SKILL.md"]["action"],
        "satisfied"
    );
    assert_eq!(
        state["scaffold"][".claude/skills/weforge-radicle"]["action"],
        "create"
    );
    assert_eq!(
        fs::read_link(p.join(".claude/skills/weforge-radicle")).unwrap(),
        Path::new("../../.agents/skills/weforge-radicle")
    );
}

#[test]
fn default_manual_scaffold_skips_every_exceptional_target_index_flag() {
    for flag in ["intent-to-add", "assume-unchanged", "skip-worktree"] {
        let f = Fixture::new();
        let p = independent(&f, true);
        fs::write(p.join("AGENTS.md"), format!("owner guide for {flag}\n")).unwrap();
        match flag {
            "intent-to-add" => {
                git(&f, &p, &["add", "-N", "AGENTS.md"]);
            }
            "assume-unchanged" | "skip-worktree" => {
                git(&f, &p, &["add", "AGENTS.md"]);
                git(&f, &p, &["commit", "-m", "Existing agent guide"]);
                git(
                    &f,
                    &p,
                    &[
                        "update-index",
                        if flag == "assume-unchanged" {
                            "--assume-unchanged"
                        } else {
                            "--skip-worktree"
                        },
                        "AGENTS.md",
                    ],
                );
            }
            _ => unreachable!(),
        }
        let before = fs::read(p.join("AGENTS.md")).unwrap();
        let index = fs::read(p.join(".git/index")).unwrap();

        let setup = default_scaffold(&f, &p, true);

        assert_eq!(fs::read(p.join("AGENTS.md")).unwrap(), before, "{flag}");
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index, "{flag}");
        assert_eq!(
            serde_json::to_value(&setup).unwrap()["scaffold"]["AGENTS.md"]["action"],
            "skip",
            "{flag}"
        );
        assert!(
            setup.warnings.iter().any(|warning| {
                warning.contains("AGENTS.md") && warning.contains("index flags")
            }),
            "{flag}: {:?}",
            setup.warnings
        );
    }
}

#[test]
fn default_automatic_scaffold_handles_every_exceptional_target_index_flag() {
    for flag in ["intent-to-add", "assume-unchanged", "skip-worktree"] {
        let f = Fixture::new();
        let p = independent(&f, true);
        fs::write(p.join("AGENTS.md"), format!("owner guide for {flag}\n")).unwrap();
        match flag {
            "intent-to-add" => {
                git(&f, &p, &["add", "-N", "AGENTS.md"]);
            }
            "assume-unchanged" | "skip-worktree" => {
                git(&f, &p, &["add", "AGENTS.md"]);
                git(&f, &p, &["commit", "-m", "Existing agent guide"]);
                git(
                    &f,
                    &p,
                    &[
                        "update-index",
                        if flag == "assume-unchanged" {
                            "--assume-unchanged"
                        } else {
                            "--skip-worktree"
                        },
                        "AGENTS.md",
                    ],
                );
            }
            _ => unreachable!(),
        }
        let before = fs::read(p.join("AGENTS.md")).unwrap();
        let index = fs::read(p.join(".git/index")).unwrap();

        if flag == "intent-to-add" {
            let mut setup = default_operation(&f, &p, false);
            let error = scaffold::ensure(&mut setup, &mut adopted_env(&f, &p)).unwrap_err();
            assert_eq!(error.code, "state_conflict");
            assert!(error.message.contains("AGENTS.md"));
            assert!(error.message.contains("staged as new"));
            assert!(error.message.contains("committed baseline"));
            assert!(error.message.contains("manually commit"));
            assert!(error.message.contains("rerun weforge init"));
        } else {
            let setup = default_scaffold(&f, &p, false);
            assert_eq!(
                serde_json::to_value(&setup).unwrap()["scaffold"]["AGENTS.md"]["action"],
                "skip",
                "{flag}"
            );
            assert!(
                setup.warnings.iter().any(|warning| {
                    warning.contains("AGENTS.md") && warning.contains("index flags")
                }),
                "{flag}: {:?}",
                setup.warnings
            );
        }

        assert_eq!(fs::read(p.join("AGENTS.md")).unwrap(), before, "{flag}");
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index, "{flag}");
    }
}

#[test]
fn default_scaffold_skips_when_head_plus_suffix_exceeds_the_document_bound() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::write(p.join("CONTRIBUTING.md"), "x".repeat(1024 * 1024)).unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md"]);
    git(&f, &p, &["commit", "-m", "Near-limit HEAD guide"]);
    fs::write(p.join("CONTRIBUTING.md"), "short staged guide\n").unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md"]);
    let before = fs::read(p.join("CONTRIBUTING.md")).unwrap();
    let index = fs::read(p.join(".git/index")).unwrap();

    let setup = default_scaffold(&f, &p, false);

    assert_eq!(
        serde_json::to_value(&setup).unwrap()["scaffold"]["CONTRIBUTING.md"]["action"],
        "skip"
    );
    assert!(setup.warnings.iter().any(|warning| {
        warning.contains("CONTRIBUTING.md")
            && warning.contains("HEAD")
            && warning.contains("size bound")
    }));
    assert_eq!(fs::read(p.join("CONTRIBUTING.md")).unwrap(), before);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}

#[test]
fn default_scaffold_skips_when_index_plus_suffix_exceeds_the_document_bound() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::write(p.join("CONTRIBUTING.md"), "short HEAD guide\n").unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md"]);
    git(&f, &p, &["commit", "-m", "Existing guide"]);
    fs::write(p.join("CONTRIBUTING.md"), "x".repeat(1024 * 1024)).unwrap();
    git(&f, &p, &["add", "CONTRIBUTING.md"]);
    fs::write(p.join("CONTRIBUTING.md"), "short working guide\n").unwrap();
    let before = fs::read(p.join("CONTRIBUTING.md")).unwrap();
    let index = fs::read(p.join(".git/index")).unwrap();

    let setup = default_scaffold(&f, &p, false);

    assert_eq!(
        serde_json::to_value(&setup).unwrap()["scaffold"]["CONTRIBUTING.md"]["action"],
        "skip"
    );
    assert!(setup.warnings.iter().any(|warning| {
        warning.contains("CONTRIBUTING.md")
            && warning.contains("index")
            && warning.contains("size bound")
    }));
    assert_eq!(fs::read(p.join("CONTRIBUTING.md")).unwrap(), before);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}

// Catches automatic selection resurrecting guidance deletions or consuming user staging.
#[test]
fn adopted_setup_preserves_dirty_guidance_deletions_modes_and_staging() {
    let f = Fixture::new();
    let p = independent(&f, true);
    for path in ["AGENTS.md", "README.md", "CLAUDE.md", "executable"] {
        fs::write(p.join(path), "base\n").unwrap();
    }
    fs::set_permissions(p.join("executable"), fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &f,
        &p,
        &["add", "AGENTS.md", "README.md", "CLAUDE.md", "executable"],
    );
    git(&f, &p, &["commit", "-m", "Existing instructions"]);
    for path in ["AGENTS.md", "user.txt", "executable"] {
        fs::write(p.join(path), "staged\n").unwrap();
        git(&f, &p, &["add", path]);
        fs::write(p.join(path), "unstaged\n").unwrap();
    }
    git(&f, &p, &["rm", "README.md"]);
    fs::remove_file(p.join("CLAUDE.md")).unwrap();
    fs::write(p.join("untracked\n[abc]"), "precious\n").unwrap();
    let before = snapshot(&p);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let staged = git(&f, &p, &["diff", "--cached", "--binary"]);
    let unstaged = git(&f, &p, &["diff", "--binary"]);
    let entries = git(&f, &p, &["ls-files", "--stage", "-z"]);
    let ready = adopt_ready(&f, &p);
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD^"]), head);
    assert_eq!(
        git(
            &f,
            &p,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
        ),
        ".agents/skills/weforge-radicle/SKILL.md\n.claude/skills/weforge-radicle\nCONTRIBUTING.md"
    );
    assert_eq!(git(&f, &p, &["diff", "--cached", "--binary"]), staged);
    assert_eq!(git(&f, &p, &["diff", "--binary"]), unstaged);
    let after_entries = git(&f, &p, &["ls-files", "--stage", "-z"]);
    for entry in entries.split('\0').filter(|e| !e.is_empty()) {
        assert!(after_entries.split('\0').any(|e| e == entry));
    }
    let after = snapshot(&p);
    for (path, value) in before.iter().filter(|(p, _)| !p.starts_with(".git")) {
        assert_eq!(after.get(path), Some(value), "{}", path.display());
    }
    assert!(!p.join("README.md").exists());
    assert!(!p.join("CLAUDE.md").exists());
    for path in ["AGENTS.md", "README.md", "CLAUDE.md"] {
        assert!(ready.warnings.iter().any(|w| w.contains(path)));
    }
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    adopt_ready(&f, &p.join("sub"));
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
}

// Catches selection considering only disk occupancy, missing Git's deleted paths/ancestors/children.
#[test]
fn adopted_missing_paths_skip_git_collisions_and_ignored_paths() {
    for kind in [
        "head-leaf",
        "index-leaf",
        "intent-to-add",
        "head-ancestor",
        "index-ancestor",
        "head-child",
        "index-child",
        "ignored",
    ] {
        let f = Fixture::new();
        let p = independent(&f, true);
        let path = match kind {
            "head-ancestor" | "index-ancestor" => ".agents",
            "head-child" | "index-child" => {
                ".agents/skills/weforge-radicle/SKILL.md/child\n[literal]"
            }
            _ => ".agents/skills/weforge-radicle/SKILL.md",
        };
        if kind == "ignored" {
            fs::create_dir_all(p.join(".git/info")).unwrap();
            fs::write(p.join(".git/info/exclude"), ".agents/\n").unwrap();
        } else {
            fs::create_dir_all(p.join(path).parent().unwrap()).unwrap();
            fs::write(p.join(path), "owned\n").unwrap();
            if kind == "intent-to-add" {
                git(&f, &p, &["add", "-N", "--", path]);
            } else {
                git(&f, &p, &["add", "--", path]);
            }
            if kind.starts_with("head-") {
                git(&f, &p, &["commit", "-m", "User guidance"]);
                git(&f, &p, &["rm", "--", path]);
            } else {
                fs::remove_file(p.join(path)).unwrap();
            }
            if p.join(".agents").is_dir() {
                fs::remove_dir_all(p.join(".agents")).unwrap();
            }
        }
        let entries = git(&f, &p, &["ls-files", "--stage", "-z"]);
        let staged = git(&f, &p, &["diff", "--cached", "--binary"]);
        let unstaged = git(&f, &p, &["diff", "--binary"]);
        let ready = adopt_ready(&f, &p);
        assert!(!p.join(".agents").exists(), "{kind}");
        assert!(!p.join(".claude/skills/weforge-radicle").exists(), "{kind}");
        assert!(
            ready
                .warnings
                .iter()
                .any(|w| w.contains(".agents/skills/weforge-radicle/SKILL.md")),
            "{kind}"
        );
        let after = git(&f, &p, &["ls-files", "--stage", "-z"]);
        for entry in entries.split('\0').filter(|e| !e.is_empty()) {
            assert!(after.split('\0').any(|e| e == entry), "{kind}");
        }
        assert_eq!(
            git(&f, &p, &["diff", "--cached", "--binary"]),
            staged,
            "{kind}"
        );
        assert_eq!(git(&f, &p, &["diff", "--binary"]), unstaged, "{kind}");
    }
}

// Catches adoption inheriting the created project's all-guidance manual-commit prerequisite.
#[test]
fn adopted_no_commit_selects_existing_or_later_user_head_without_staging_guidance() {
    for committed in [true, false] {
        let f = Fixture::new();
        let p = independent(&f, committed);
        let mut request = adoption_request();
        request.no_commit = Some(true);
        let before_head = f.git(&p, &["rev-parse", "--verify", "HEAD"]).stdout;
        let index = fs::read(p.join(".git/index")).unwrap();
        let outcome = run(request.clone(), &mut adopted_env(&f, &p));
        assert_eq!(
            f.git(&p, &["rev-parse", "--verify", "HEAD"]).stdout,
            before_head
        );
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
        if committed {
            assert_eq!(outcome.unwrap().status, "ready");
        } else {
            let error = outcome.unwrap_err();
            assert_eq!(error.code, "initial_commit_required");
            assert!(f.state()["rid"].is_null());
            git(&f, &p, &["commit", "-m", "User first commit"]);
        }
        let head = git(&f, &p, &["rev-parse", "HEAD"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        let ready = run(request.clone(), &mut adopted_env(&f, &p)).unwrap();
        assert_eq!(ready.initial_commit.as_deref(), Some(head.as_str()));
        assert!(
            ready
                .warnings
                .iter()
                .any(|w| w.contains("uncommitted") && w.contains("push"))
        );
        assert!(git(&f, &p, &["ls-tree", "HEAD", "--", "AGENTS.md"]).is_empty());
        assert!(p.join("AGENTS.md").is_file());
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
        git(&f, &p, &["add", "user.txt"]);
        git(
            &f,
            &p,
            &["commit", "--allow-empty", "-m", "Later user history"],
        );
        fs::write(p.join("AGENTS.md"), "later instructions\n").unwrap();
        git(&f, &p, &["add", "AGENTS.md"]);
        let later_index = fs::read(p.join(".git/index")).unwrap();
        let later_head = git(&f, &p, &["rev-parse", "HEAD"]);
        let ready = run(request, &mut adopted_env(&f, &p)).unwrap();
        assert_eq!(ready.initial_commit.as_deref(), Some(head.as_str()));
        assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), later_head);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), later_index);
    }
}

// Catches an empty automatic setup commit when every addition must be skipped.
#[test]
fn adopted_all_skipped_selects_head_or_requires_user_initial_commit() {
    for committed in [true, false] {
        let f = Fixture::new();
        let p = independent(&f, committed);
        fs::create_dir_all(p.join(".git/info")).unwrap();
        fs::write(p.join(".git/info/exclude"), "*.md\n.agents/\n.claude/\n").unwrap();
        let head = f.git(&p, &["rev-parse", "--verify", "HEAD"]).stdout;
        let index = fs::read(p.join(".git/index")).unwrap();
        let outcome = run(adoption_request(), &mut adopted_env(&f, &p));
        if committed {
            assert_eq!(outcome.unwrap().status, "ready");
        } else {
            assert_eq!(outcome.unwrap_err().code, "initial_commit_required");
            assert!(f.state()["rid"].is_null());
        }
        assert_eq!(f.git(&p, &["rev-parse", "--verify", "HEAD"]).stdout, head);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
        assert!(!p.join("README.md").exists());
        assert!(
            f.state()["scaffold"]
                .as_object()
                .unwrap()
                .values()
                .all(|v| v["skipped"] == true)
        );
    }
}

// Catches writing an intended path that became staged and was then removed from disk.
#[test]
fn adopted_scaffold_intent_rechecks_git_before_any_write() {
    let f = Fixture::new();
    let p = independent(&f, true);
    adopt_pause(&f, &p, Boundary::ScaffoldIntent);
    fs::write(p.join("README.md"), "intervening staged instructions\n").unwrap();
    git(&f, &p, &["add", "README.md"]);
    fs::remove_file(p.join("README.md")).unwrap();
    let before = snapshot(f.temp.path());
    let e = run(adoption_request(), &mut adopted_env(&f, &p)).unwrap_err();
    assert_eq!(e.code, "state_conflict", "{}", e.message);
    assert!(
        snapshot(f.temp.path()) == before,
        "rejection changed repository or setup state"
    );
}

// Catches accepting intervening staging as a completed uncertain write in manual mode.
#[test]
fn adopted_uncertain_write_rejects_staging_without_replacing_any_state() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let mut request = adoption_request();
    request.no_commit = Some(true);
    let mut env = adopted_env(&f, &p);
    env.fault_hook = Some(Box::new(|b, _| {
        if b == Boundary::ScaffoldWritten {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }));
    assert_eq!(
        run(request.clone(), &mut env).unwrap_err().code,
        "interrupted"
    );
    git(&f, &p, &["add", "README.md"]);
    let before = snapshot(f.temp.path());
    let outcome = run(request, &mut adopted_env(&f, &p));
    assert!(
        outcome.is_err(),
        "intervening staging must require explicit reconciliation"
    );
    assert_eq!(outcome.unwrap_err().code, "state_conflict");
    assert!(
        snapshot(f.temp.path()) == before,
        "rejection must leave repository and setup state untouched"
    );
}

// Catches losing skips on resume, following unsafe paths, or linking to custom guidance.
#[test]
fn adopted_occupied_guidance_skips_persist_without_following_unsafe_paths() {
    for kind in [
        "custom-skill",
        "symlink-ancestor",
        "file-ancestor",
        "directory-leaf",
        "dangling-link",
        "fifo",
        "executable",
        "occupied-link",
    ] {
        let f = Fixture::new();
        let p = independent(&f, true);
        let external = f.temp.path().join("external");
        fs::create_dir(&external).unwrap();
        fs::write(external.join("precious"), "external\n").unwrap();
        let path = match kind {
            "custom-skill" => ".agents/skills/weforge-radicle/SKILL.md",
            "symlink-ancestor" | "file-ancestor" => ".agents",
            "occupied-link" => ".claude/skills/weforge-radicle",
            _ => "AGENTS.md",
        };
        fs::create_dir_all(p.join(path).parent().unwrap()).unwrap();
        match kind {
            "symlink-ancestor" | "occupied-link" => symlink(&external, p.join(path)).unwrap(),
            "dangling-link" => symlink("absent", p.join(path)).unwrap(),
            "directory-leaf" => fs::create_dir(p.join(path)).unwrap(),
            "fifo" => {
                let status = std::process::Command::new("mkfifo")
                    .args(["-m", "600"])
                    .arg(p.join(path))
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            _ => {
                fs::write(p.join(path), "custom\n").unwrap();
                if kind == "executable" {
                    fs::set_permissions(p.join(path), fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
        }
        let external_before = snapshot(&external);
        let occupied_before = snapshot(&p.join(path));
        adopt_pause(&f, &p, Boundary::ScaffoldComplete);
        assert_eq!(snapshot(&external), external_before, "{kind}");
        assert_eq!(snapshot(&p.join(path)), occupied_before, "{kind}");
        let skipped = if matches!(kind, "symlink-ancestor" | "file-ancestor") {
            ".agents/skills/weforge-radicle/SKILL.md"
        } else {
            path
        };
        assert_eq!(f.state()["scaffold"][skipped]["skipped"], true, "{kind}");
        if matches!(kind, "custom-skill" | "symlink-ancestor" | "file-ancestor") {
            assert!(fs::symlink_metadata(p.join(".claude/skills/weforge-radicle")).is_err());
        }
        if kind == "directory-leaf" {
            fs::remove_dir(p.join(path)).unwrap();
        } else {
            fs::remove_file(p.join(path)).unwrap();
        }
        let ready = adopt_ready(&f, &p);
        assert!(fs::symlink_metadata(p.join(path)).is_err(), "{kind}");
        assert!(
            git(&f, &p, &["ls-tree", "HEAD", "--", skipped]).is_empty(),
            "{kind}"
        );
        assert!(ready.warnings.iter().any(|w| w.contains(skipped)), "{kind}");
        assert_eq!(snapshot(&external), external_before, "{kind}");
    }
}

// Catches replaying publication over user edits/staging after interruption.
#[test]
fn adopted_publication_recovery_preserves_later_edits_and_staging() {
    for boundary in [
        Boundary::ScaffoldIntent,
        Boundary::ScaffoldWritten,
        Boundary::ScaffoldComplete,
        Boundary::CommitIntent,
        Boundary::CommitCreated,
        Boundary::CommitPrepared,
        Boundary::RefPublished,
        Boundary::BeforeIndexRename,
        Boundary::IndexPublished,
    ] {
        let f = Fixture::new();
        let p = independent(&f, true);
        adopt_pause(&f, &p, boundary);
        let id = f.state()["id"].clone();
        fs::write(p.join("user.txt"), "later staged\n").unwrap();
        git(&f, &p, &["add", "user.txt"]);
        fs::write(p.join("user.txt"), "later unstaged\n").unwrap();
        let head = git(&f, &p, &["rev-parse", "HEAD"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        let staged = git(&f, &p, &["diff", "--cached", "--binary"]);
        let before = snapshot(f.temp.path());
        let outcome = run(adoption_request(), &mut adopted_env(&f, &p));
        if matches!(
            boundary,
            Boundary::ScaffoldIntent | Boundary::ScaffoldWritten | Boundary::ScaffoldComplete
        ) {
            assert_eq!(
                outcome
                    .unwrap_or_else(|e| panic!("{boundary:?}: {}", e.message))
                    .status,
                "ready"
            );
            assert_eq!(git(&f, &p, &["diff", "--cached", "--binary"]), staged);
            assert_eq!(git(&f, &p, &["rev-list", "--count", "HEAD"]), "2");
            let after = snapshot(&p);
            adopt_ready(&f, &p.join("sub"));
            assert_eq!(snapshot(&p), after);
        } else {
            let e = outcome.unwrap_err();
            assert_eq!(e.code, "state_conflict", "{boundary:?}: {}", e.message);
            assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
            assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
            assert!(
                snapshot(f.temp.path()) == before,
                "{boundary:?}: rejection changed repository or setup state"
            );
        }
        assert_eq!(fs::read(p.join("user.txt")).unwrap(), b"later unstaged\n");
        assert_eq!(f.state()["id"], id);
    }
}

// Catches accepting edited generated content without a manual commit, and refusing verified resolutions.
#[test]
fn adopted_interrupted_scaffold_preserves_edits_until_manual_resolution() {
    for boundary in [
        Boundary::ScaffoldIntent,
        Boundary::ScaffoldWritten,
        Boundary::ScaffoldComplete,
        Boundary::CommitPrepared,
    ] {
        let f = Fixture::new();
        let p = independent(&f, true);
        adopt_pause(&f, &p, boundary);
        fs::write(p.join("README.md"), "chosen instructions\n").unwrap();
        let before = snapshot(f.temp.path());
        let error = run(adoption_request(), &mut adopted_env(&f, &p)).unwrap_err();
        assert_eq!(
            error.code, "state_conflict",
            "{boundary:?}: {}",
            error.message
        );
        assert!(
            snapshot(f.temp.path()) == before,
            "{boundary:?}: rejection changed state"
        );
        if matches!(
            boundary,
            Boundary::ScaffoldIntent | Boundary::ScaffoldWritten
        ) {
            git(&f, &p, &["add", "README.md"]);
        } else {
            git(
                &f,
                &p,
                &[
                    "add",
                    "README.md",
                    "CONTRIBUTING.md",
                    "AGENTS.md",
                    "CLAUDE.md",
                    ".agents",
                    ".claude",
                ],
            );
        }
        git(&f, &p, &["commit", "-m", "Manual resolution"]);
        let manual = git(&f, &p, &["rev-parse", "HEAD"]);
        adopt_ready(&f, &p);
        assert_eq!(
            git(&f, &p, &["show", "HEAD:README.md"]),
            "chosen instructions"
        );
        assert_eq!(
            fs::read(p.join("README.md")).unwrap(),
            b"chosen instructions\n"
        );
        assert!(
            f.git(&p, &["merge-base", "--is-ancestor", &manual, "HEAD"])
                .status
                .success()
        );
    }
}

// Catches replacing a descendant's index with the pending setup snapshot.
#[test]
fn adopted_published_commit_keeps_descendant_history_and_index() {
    for boundary in [
        Boundary::RefPublished,
        Boundary::BeforeIndexRename,
        Boundary::IndexPublished,
    ] {
        let f = Fixture::new();
        let p = independent(&f, true);
        adopt_pause(&f, &p, boundary);
        let candidate = git(&f, &p, &["rev-parse", "HEAD"]);
        git(
            &f,
            &p,
            &[
                "add",
                "README.md",
                "CONTRIBUTING.md",
                "AGENTS.md",
                "CLAUDE.md",
                ".agents",
                ".claude",
                "user.txt",
            ],
        );
        git(&f, &p, &["commit", "-m", "User descendant"]);
        fs::write(p.join("README.md"), "staged guide\n").unwrap();
        git(&f, &p, &["add", "README.md"]);
        fs::write(p.join("README.md"), "unstaged guide\n").unwrap();
        let head = git(&f, &p, &["rev-parse", "HEAD"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        adopt_ready(&f, &p);
        assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(p.join("README.md")).unwrap(), b"unstaged guide\n");
        assert_eq!(f.state()["initial_commit"], candidate);
    }
}

// Catches treating failed Git inspection as a safe missing path or a persistent skip.
#[test]
fn adopted_git_inspection_failure_preserves_intent_and_corrupt_index() {
    let f = Fixture::new();
    let p = independent(&f, true);
    adopt_pause(&f, &p, Boundary::ScaffoldIntent);
    fs::write(p.join(".git/index"), "invalid user index\n").unwrap();
    let before = snapshot(f.temp.path());
    let e = run(adoption_request(), &mut adopted_env(&f, &p)).unwrap_err();
    assert_eq!(e.code, "state_conflict");
    assert!(
        snapshot(f.temp.path()) == before,
        "Git inspection failure changed state"
    );
    assert!(!p.join("README.md").exists());
    assert_eq!(f.state()["scaffold"]["README.md"]["skipped"], false);
}

// Catches omitting the recheck between saved intent and exclusive write in the same invocation.
#[test]
fn adopted_saved_intent_rechecks_intervening_ignored_path() {
    let f = Fixture::new();
    let p = independent(&f, true);
    fs::create_dir_all(p.join(".git/info")).unwrap();
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    let mut env = adopted_env(&f, &p);
    env.fault_hook = Some(Box::new(|b, setup| {
        if b == Boundary::ScaffoldIntent {
            fs::write(setup.path.join(".git/info/exclude"), "README.md\n").unwrap();
        }
        Ok(())
    }));
    let e = run(adoption_request(), &mut env).unwrap_err();
    assert_eq!(e.code, "state_conflict");
    assert!(!p.join("README.md").exists());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
    let before = snapshot(f.temp.path());
    assert_eq!(
        run(adoption_request(), &mut adopted_env(&f, &p))
            .unwrap_err()
            .code,
        "state_conflict"
    );
    assert!(snapshot(f.temp.path()) == before, "resume changed state");
}

// Catches publishing a prepared candidate after guidance changes, or replaying a completed publication.
#[test]
fn adopted_commit_rechecks_worktree_before_publication_and_recovers_unchanged_index() {
    for boundary in [
        Boundary::CommitPrepared,
        Boundary::RefPublished,
        Boundary::BeforeIndexRename,
        Boundary::IndexPublished,
    ] {
        let f = Fixture::new();
        let p = independent(&f, true);
        let head = git(&f, &p, &["rev-parse", "HEAD"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        if boundary == Boundary::CommitPrepared {
            let mut env = adopted_env(&f, &p);
            env.fault_hook = Some(Box::new(|b, setup| {
                if b == Boundary::CommitPrepared {
                    fs::write(setup.path.join("README.md"), "late edit\n").unwrap();
                }
                Ok(())
            }));
            assert_eq!(
                run(adoption_request(), &mut env).unwrap_err().code,
                "state_conflict"
            );
            assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
            assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
            assert_eq!(fs::read(p.join("README.md")).unwrap(), b"late edit\n");
        } else {
            adopt_pause(&f, &p, boundary);
            let candidate = git(&f, &p, &["rev-parse", "HEAD"]);
            adopt_ready(&f, &p);
            assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), candidate);
            assert_eq!(git(&f, &p, &["rev-parse", "HEAD^"]), head);
            assert_eq!(f.state()["initial_commit"], candidate);
            let after = snapshot(&p);
            adopt_ready(&f, &p);
            assert_eq!(snapshot(&p), after);
        }
    }
}

// Catches resurrecting a user's deletion after an uncertain write may already have happened.
#[test]
fn adopted_interrupted_write_never_recreates_later_deleted_guidance() {
    for boundary in [Boundary::ScaffoldWritten, Boundary::ScaffoldComplete] {
        let f = Fixture::new();
        let p = independent(&f, true);
        adopt_pause(&f, &p, boundary);
        fs::remove_file(p.join("README.md")).unwrap();
        let before = snapshot(f.temp.path());
        let outcome = run(adoption_request(), &mut adopted_env(&f, &p));
        assert!(
            outcome.is_err(),
            "{boundary:?}: deleted guidance was recreated"
        );
        assert_eq!(outcome.unwrap_err().code, "state_conflict");
        assert!(
            snapshot(f.temp.path()) == before,
            "{boundary:?}: rejection changed state"
        );
    }
}

// Catches selecting manual/all-skipped HEAD before making missing attribution usable.
#[test]
fn adopted_manual_and_skipped_setup_persist_missing_attribution() {
    for committed in [false, true] {
        for no_commit in [false, true] {
            for (name, email) in [(false, false), (true, false), (false, true)] {
                let f = Fixture::new();
                let p = independent(&f, committed);
                if !name {
                    git(&f, &p, &["config", "--unset", "user.name"]);
                }
                if !email {
                    git(&f, &p, &["config", "--unset", "user.email"]);
                }
                if !no_commit {
                    fs::create_dir_all(p.join(".git/info")).unwrap();
                    fs::write(p.join(".git/info/exclude"), "*.md\n.agents/\n.claude/\n").unwrap();
                }
                let mut request = adoption_request();
                request.no_commit = Some(no_commit);
                let index = fs::read(p.join(".git/index")).unwrap();
                let head = f.git(&p, &["rev-parse", "--verify", "HEAD"]).stdout;
                let outcome = run(request.clone(), &mut adopted_env(&f, &p));
                assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
                assert_eq!(f.git(&p, &["rev-parse", "--verify", "HEAD"]).stdout, head);
                let configured_name = f.git(&p, &["config", "--local", "--get", "user.name"]);
                assert!(
                    configured_name.status.success(),
                    "missing name: committed={committed}, no_commit={no_commit}"
                );
                assert_eq!(
                    String::from_utf8(configured_name.stdout).unwrap().trim(),
                    if name { "Project Owner" } else { "alice" }
                );
                let did = f.state()["did"].as_str().unwrap().to_owned();
                let expected_email = if email {
                    "owner@example.test".to_owned()
                } else {
                    format!(
                        "{}@users.weforge.invalid",
                        did.strip_prefix("did:key:").unwrap()
                    )
                };
                assert_eq!(
                    git(&f, &p, &["config", "--local", "--get", "user.email"]),
                    expected_email
                );
                if committed {
                    assert_eq!(
                        outcome.unwrap_or_else(|e| panic!("{}", e.message)).status,
                        "ready"
                    );
                } else {
                    assert_eq!(outcome.unwrap_err().code, "initial_commit_required");
                    git(
                        &f,
                        &p,
                        &["commit", "-m", "Manual commit with setup attribution"],
                    );
                    assert_eq!(
                        git(&f, &p, &["show", "-s", "--format=%ae", "HEAD"]),
                        expected_email
                    );
                    assert_eq!(
                        run(request, &mut adopted_env(&f, &p))
                            .unwrap_or_else(|e| panic!("{}", e.message))
                            .status,
                        "ready"
                    );
                }
            }
        }
    }
}

// Catches automatic manual-resolution selection bypassing adopted attribution.
#[test]
fn adopted_automatic_manual_resolution_persists_missing_attribution() {
    let f = Fixture::new();
    let p = independent(&f, true);
    git(&f, &p, &["config", "--unset", "user.name"]);
    git(&f, &p, &["config", "--unset", "user.email"]);
    adopt_pause(&f, &p, Boundary::ScaffoldComplete);
    assert!(
        !f.git(&p, &["config", "--local", "--get", "user.name"])
            .status
            .success()
    );
    assert!(
        !f.git(&p, &["config", "--local", "--get", "user.email"])
            .status
            .success()
    );
    git(
        &f,
        &p,
        &[
            "add",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "CLAUDE.md",
            ".agents",
            ".claude",
        ],
    );
    git(
        &f,
        &p,
        &[
            "-c",
            "user.name=Manual Resolver",
            "-c",
            "user.email=resolver@example.test",
            "commit",
            "-m",
            "Manual setup resolution",
        ],
    );
    let manual = git(&f, &p, &["rev-parse", "HEAD"]);
    let index = fs::read(p.join(".git/index")).unwrap();
    let did = f.state()["did"].as_str().unwrap().to_owned();

    adopt_ready(&f, &p);

    assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), manual);
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    assert_eq!(
        git(&f, &p, &["config", "--local", "--get", "user.name"]),
        "alice"
    );
    assert_eq!(
        git(&f, &p, &["config", "--local", "--get", "user.email"]),
        format!(
            "{}@users.weforge.invalid",
            did.strip_prefix("did:key:").unwrap()
        )
    );
    assert_eq!(f.state()["initial_commit"], manual);
}

// Catches whole-repository UTF-8/capture limits in selection and automatic commit validation.
fn check_adopted_path_queries(large: bool) {
    for collision in [false, true] {
        for no_commit in [false, true] {
            let f = Fixture::new();
            let p = independent(&f, true);
            let oid = git(&f, &p, &["rev-parse", "HEAD:user.txt"]);
            let prefix = if collision {
                ".agents/skills/weforge-radicle/SKILL.md"
            } else {
                ".agents/skills/other"
            };
            let mut input = Vec::new();
            if large {
                for n in 0..8000 {
                    input.extend_from_slice(
                        format!("100644 {oid}\t{prefix}/{n:05}-{}\n", "x".repeat(150)).as_bytes(),
                    );
                }
            } else {
                input.extend_from_slice(format!("100644 {oid}\t{prefix}/").as_bytes());
                input.extend_from_slice(b"\xff\n");
            }
            let env = adopted_env(&f, &p);
            let out = env
                .processes
                .execute_with_input(
                    &p,
                    "git",
                    &["update-index", "--index-info"],
                    std::time::Duration::from_secs(20),
                    &input,
                )
                .unwrap();
            assert!(out.status.success());
            git(&f, &p, &["commit", "-m", "Existing project files"]);
            let entries = f.git(&p, &["ls-files", "--stage", "-z"]).stdout;
            let head = git(&f, &p, &["rev-parse", "HEAD"]);
            let index = fs::read(p.join(".git/index")).unwrap();
            let mut request = adoption_request();
            request.no_commit = Some(no_commit);
            let ready = run(request, &mut adopted_env(&f, &p)).unwrap_or_else(|e| {
                panic!(
                    "large={large}, collision={collision}, no_commit={no_commit}: {}",
                    e.message
                )
            });
            assert_eq!(ready.status, "ready");
            let skill = ".agents/skills/weforge-radicle/SKILL.md";
            assert_eq!(f.state()["scaffold"][skill]["skipped"], collision);
            assert_eq!(p.join(skill).exists(), !collision);
            let after_entries = f.git(&p, &["ls-files", "--stage", "-z"]).stdout;
            let after: std::collections::BTreeSet<_> = after_entries.split(|b| *b == 0).collect();
            for entry in entries.split(|b| *b == 0) {
                assert!(after.contains(entry));
            }
            if no_commit {
                assert_eq!(git(&f, &p, &["rev-parse", "HEAD"]), head);
                assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
            } else {
                assert_eq!(git(&f, &p, &["rev-parse", "HEAD^"]), head);
                let added = git(
                    &f,
                    &p,
                    &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
                );
                assert_eq!(
                    added,
                    if collision {
                        "AGENTS.md\nCLAUDE.md\nCONTRIBUTING.md\nREADME.md"
                    } else {
                        ".agents/skills/weforge-radicle/SKILL.md\n.claude/skills/weforge-radicle\nAGENTS.md\nCLAUDE.md\nCONTRIBUTING.md\nREADME.md"
                    }
                );
            }
        }
    }
}

#[test]
fn adopted_path_queries_preserve_non_utf8_index_paths() {
    check_adopted_path_queries(false);
}
#[test]
fn adopted_path_queries_preserve_large_indexes() {
    check_adopted_path_queries(true);
}

// Collision inspection must include staged gitlinks even when ordinary diffs hide them.
#[test]
fn adopted_path_queries_preserve_gitlinks_hidden_by_diff_configuration() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let head = git(&f, &p, &["rev-parse", "HEAD"]);
    git(
        &f,
        &p,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &head,
            ".agents",
        ],
    );
    git(&f, &p, &["config", "diff.ignoreSubmodules", "all"]);
    let staged = git(&f, &p, &["ls-files", "--stage", "--", ".agents"]);
    adopt_ready(&f, &p);
    assert_eq!(
        git(&f, &p, &["ls-files", "--stage", "--", ".agents"]),
        staged
    );
    assert!(!p.join(".agents").exists());
    assert_eq!(
        f.state()["scaffold"][".agents/skills/weforge-radicle/SKILL.md"]["skipped"],
        true
    );
}

// Catches using ls-tree options introduced after the accepted Git 2.34 minimum.
#[test]
fn adopted_path_queries_use_git_2_34_compatible_ls_tree_argv() {
    let f = Fixture::new();
    let p = independent(&f, true);
    let mut env = git_wrapper(
        &f,
        r#"case " $* " in
  *" ls-tree "*) printf '%s\n' "$*" >> "$HOME/ls-tree-argv";;
esac
for arg in "$@"; do
  if [ "$arg" = '--format=%(objecttype)' ]; then
    exit 129
  fi
done"#,
    );
    env.cwd = p;

    assert_eq!(
        run(adoption_request(), &mut env)
            .unwrap_or_else(|e| panic!("{}: {}", e.code, e.message))
            .status,
        "ready"
    );
    let argv = fs::read_to_string(f.home.join("ls-tree-argv")).unwrap();
    assert!(argv.contains(" ls-tree "));
    assert!(!argv.contains("--format=%(objecttype)"));
}
