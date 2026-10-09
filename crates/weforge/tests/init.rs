#![allow(clippy::unwrap_used)]

mod support;

use radicle::identity::Visibility;
use std::{
    fs,
    path::{Path, PathBuf},
};
use support::{
    Fixture, create_profile, empty_storage_directory, independent, independent_at, init_request,
    remove_identity_refs, remove_signed_refs, snapshot, stored_project,
};
use weforge::init::{Observation, Radicle};
use weforge::{cli::InitRequest, init, report::Error, setup::Environment};

fn env_in(f: &Fixture, cwd: &Path) -> Environment {
    let mut env = f.env();
    cwd.clone_into(&mut env.cwd);
    env
}

fn directory(dir: &str) -> InitRequest {
    InitRequest {
        directory: Some(dir.into()),
        ..init_request()
    }
}

fn git_layer(f: &Fixture, cwd: &Path, request: &InitRequest) -> Result<PathBuf, Error> {
    let env = env_in(f, cwd);
    init::locate(request, &env).and_then(|location| init::prepare_git(location, &env))
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

#[test]
fn a_missing_directory_is_created_and_initialized_then_waits_for_a_commit() {
    let f = Fixture::new();
    let error = git_layer(&f, &f.parent, &directory("new/project")).unwrap_err();
    assert_eq!(error.code, "initial-commit-required");
    let root = canonical(&f.parent.join("new/project"));
    assert!(root.join(".git").is_dir());
    assert!(
        error
            .message
            .contains("Initialized an empty Git repository"),
        "{}",
        error.message
    );
    let report = error.report();
    assert_eq!(report.path.as_deref(), Some(root.as_path()));
    assert_eq!(report.status, "error");
    assert!(report.resume.is_none());
}

#[test]
fn a_directory_without_git_keeps_its_files_and_waits_for_a_commit() {
    let f = Fixture::new();
    let root = f.parent.join("plain");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("notes.txt"), "mine\n").unwrap();
    let error = git_layer(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "initial-commit-required");
    assert!(root.join(".git").is_dir());
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "mine\n"
    );
    let status = f.git(&root, &["status", "--porcelain"]);
    assert_eq!(String::from_utf8(status.stdout).unwrap(), "?? notes.txt\n");
}

#[test]
fn a_repository_without_a_commit_is_left_as_it_is() {
    let f = Fixture::new();
    let root = independent(&f, false);
    let before = snapshot(&root);
    let error = git_layer(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "initial-commit-required");
    assert!(!error.message.contains("Initialized"), "{}", error.message);
    assert_eq!(snapshot(&root), before);
}

#[test]
fn an_orphan_branch_waits_for_a_commit() {
    let f = Fixture::new();
    let root = independent(&f, true);
    assert!(
        f.git(
            &root,
            &["switch", "-q", "--discard-changes", "--orphan", "fresh"]
        )
        .status
        .success()
    );
    let before = snapshot(&root);
    let error = git_layer(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "initial-commit-required");
    assert_eq!(snapshot(&root), before);
}

#[test]
fn the_root_of_a_committed_worktree_is_the_project_root() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let before = snapshot(&root);
    assert_eq!(
        git_layer(&f, &root, &init_request()).unwrap(),
        canonical(&root)
    );
    assert_eq!(
        git_layer(&f, &f.parent, &directory("my-project")).unwrap(),
        canonical(&root)
    );
    assert_eq!(snapshot(&root), before);
}

#[test]
fn a_root_name_ending_in_a_newline_is_preserved() {
    let f = Fixture::new();
    let root = independent_at(&f, "project\n", true);
    let expected = canonical(&root);
    let env = env_in(&f, &root);
    let location = init::locate(&init_request(), &env).unwrap();
    assert_eq!(location.path(), expected);
    assert_eq!(init::prepare_git(location, &env).unwrap(), expected);
}

#[test]
fn a_subdirectory_is_refused_and_names_the_root() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let before = snapshot(&root);
    let error = git_layer(&f, &root.join("sub"), &init_request()).unwrap_err();
    assert_eq!(error.code, "unsupported-repository");
    assert!(
        error.message.contains(canonical(&root).to_str().unwrap()),
        "{}",
        error.message
    );
    assert_eq!(snapshot(&root), before);
}

#[test]
fn a_nested_location_is_refused_before_it_is_created() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let before = snapshot(&root);
    let error = git_layer(&f, &root, &directory("sub/new")).unwrap_err();
    assert_eq!(error.code, "unsupported-repository");
    assert!(!root.join("sub/new").exists());
    assert_eq!(snapshot(&root), before);
}

#[test]
fn a_bare_repository_is_refused() {
    let f = Fixture::new();
    assert!(
        f.git(&f.parent, &["init", "-q", "--bare", "bare.git"])
            .status
            .success()
    );
    let bare = f.parent.join("bare.git");
    let before = snapshot(&bare);
    let error = git_layer(&f, &bare, &init_request()).unwrap_err();
    assert_eq!(error.code, "unsupported-repository");
    assert!(error.message.contains("bare"), "{}", error.message);
    assert_eq!(snapshot(&bare), before);
}

#[test]
fn a_detached_head_is_refused() {
    let f = Fixture::new();
    let root = independent(&f, true);
    assert!(
        f.git(&root, &["checkout", "-q", "--detach"])
            .status
            .success()
    );
    let before = snapshot(&root);
    let error = git_layer(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "unsupported-repository");
    assert!(error.message.contains("detached"), "{}", error.message);
    assert_eq!(snapshot(&root), before);
}

#[test]
fn linked_worktrees_git_files_and_git_symlinks_are_accepted() {
    let f = Fixture::new();
    let root = independent(&f, true);

    assert!(
        f.git(
            &root,
            &["worktree", "add", "-q", "-b", "linked", "../linked"]
        )
        .status
        .success()
    );
    let linked = f.parent.join("linked");
    assert_eq!(
        git_layer(&f, &linked, &init_request()).unwrap(),
        canonical(&linked)
    );

    let separate = f.parent.join("separate");
    fs::create_dir(&separate).unwrap();
    assert!(
        f.git(
            &separate,
            &["init", "-q", "--separate-git-dir", "../separate.git"]
        )
        .status
        .success()
    );
    assert!(
        fs::symlink_metadata(separate.join(".git"))
            .unwrap()
            .is_file()
    );
    assert!(
        f.git(
            &separate,
            &[
                "-c",
                "user.name=a",
                "-c",
                "user.email=a@example.test",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "first"
            ]
        )
        .status
        .success()
    );
    assert_eq!(
        git_layer(&f, &separate, &init_request()).unwrap(),
        canonical(&separate)
    );

    let symlinked = f.parent.join("symlinked");
    fs::create_dir(&symlinked).unwrap();
    assert!(f.git(&symlinked, &["init", "-q"]).status.success());
    fs::rename(symlinked.join(".git"), f.parent.join("symlinked.git")).unwrap();
    std::os::unix::fs::symlink(f.parent.join("symlinked.git"), symlinked.join(".git")).unwrap();
    assert!(
        f.git(
            &symlinked,
            &[
                "-c",
                "user.name=a",
                "-c",
                "user.email=a@example.test",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "first"
            ]
        )
        .status
        .success()
    );
    assert_eq!(
        git_layer(&f, &symlinked, &init_request()).unwrap(),
        canonical(&symlinked)
    );
}

#[test]
fn directory_forms_resolve_to_the_canonical_root() {
    let f = Fixture::new();
    let root = canonical(&independent(&f, true));
    let elsewhere = f.temp.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&root, f.temp.path().join("link")).unwrap();
    for (cwd, dir) in [
        (&elsewhere, "../work/my-project"),
        (&f.parent, "my-project/"),
        (&f.parent, "./my-project"),
        (&elsewhere, "../link"),
    ] {
        assert_eq!(git_layer(&f, cwd, &directory(dir)).unwrap(), root, "{dir}");
    }
    let error = git_layer(&f, &f.parent, &directory("missing/../other")).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert!(!f.parent.join("missing").exists());
}

fn observe(f: &Fixture, root: &Path, request: &InitRequest) -> Result<Observation, Error> {
    init::observe_radicle(&canonical(root), request, &env_in(f, root))
}

fn alice(f: &Fixture) -> (PathBuf, weforge::radicle::ProfileInfo) {
    let profile = f.home.join(".radicle");
    let info = create_profile(&profile, "alice", None);
    (profile, info)
}

#[test]
fn a_repository_without_a_rad_remote_is_created_under_the_directory_name() {
    let f = Fixture::new();
    let root = independent(&f, true);
    assert_eq!(
        observe(&f, &root, &init_request()).unwrap(),
        Observation {
            radicle: Radicle::Create {
                name: "my-project".into(),
                description: String::new()
            },
            delegate: true,
            delegates: vec![],
            warnings: vec![],
        }
    );
}

#[test]
fn name_and_description_are_given_to_rad_init() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let request = InitRequest {
        name: Some("orchard".into()),
        description: Some("Fruit trees".into()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &root, &request).unwrap().radicle,
        Radicle::Create {
            name: "orchard".into(),
            description: "Fruit trees".into()
        }
    );
}

#[test]
fn a_directory_name_outside_radicles_rules_asks_for_a_name() {
    let f = Fixture::new();
    let spaced = independent_at(&f, "my project", true);
    let error = observe(&f, &spaced, &init_request()).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert!(error.message.contains("--name"), "{}", error.message);
    assert!(!f.home.join(".radicle").exists());
    let named = InitRequest {
        name: Some("my-project".into()),
        ..init_request()
    };
    assert!(matches!(
        observe(&f, &spaced, &named).unwrap().radicle,
        Radicle::Create { .. }
    ));
}

#[test]
fn a_rad_remote_names_the_repository_and_its_delegates() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    assert_eq!(
        observe(&f, &root, &init_request()).unwrap(),
        Observation {
            radicle: Radicle::Present(rid),
            delegate: true,
            delegates: vec![alice.did],
            warnings: vec![],
        }
    );
}

#[test]
fn name_and_description_are_ignored_with_a_warning_when_the_document_exists() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    stored_project(&root, &profile, &profile, Visibility::Public, true);
    let request = InitRequest {
        name: Some("other".into()),
        description: Some("Text".into()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &root, &request).unwrap().warnings,
        [
            "re-init: ignored --name=other",
            "re-init: ignored --description=Text"
        ]
    );
    // Ignored means unchecked, as `git init -b 'bad name'` is in an existing
    // repository: values that would be invalid-input at creation are warnings.
    let long = "d".repeat(256);
    let invalid = InitRequest {
        name: Some("white space".into()),
        description: Some(long.clone()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &root, &invalid).unwrap().warnings,
        [
            "re-init: ignored --name=white space".to_owned(),
            format!("re-init: ignored --description={long}")
        ]
    );
}

#[test]
fn a_signed_repository_under_this_name_without_a_remote_is_state_conflict() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(error.message.contains(&rid), "{}", error.message);
    assert!(
        error.recovery.contains(&format!("--existing {rid}")),
        "{}",
        error.recovery
    );
    assert!(error.recovery.contains("--name"), "{}", error.recovery);
    // A different name is a different document, so a different repository.
    let other = InitRequest {
        name: Some("other".into()),
        ..init_request()
    };
    assert!(matches!(
        observe(&f, &root, &other).unwrap().radicle,
        Radicle::Create { .. }
    ));
}

#[test]
fn an_interrupted_rad_init_is_recognized_for_repair() {
    for (readable, remote) in [(true, false), (false, false), (true, true), (false, true)] {
        let f = Fixture::new();
        let (profile, alice) = alice(&f);
        let root = independent(&f, true);
        let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
        if readable {
            remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
        } else {
            empty_storage_directory(&profile, &rid);
        }
        if !remote {
            assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
        }
        let observation = observe(&f, &root, &init_request()).unwrap();
        assert_eq!(
            observation.radicle,
            Radicle::Recreate {
                rid: rid.clone(),
                name: "my-project".into(),
                description: String::new(),
                clean: true,
                remove_remote: remote,
            },
            "readable={readable} remote={remote}"
        );
        assert!(observation.delegate);
        assert!(
            observation.warnings.is_empty(),
            "{:?}",
            observation.warnings
        );
    }
}

#[test]
fn a_recreation_takes_the_documents_inputs_and_warns_about_differing_options() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent_at(&f, "garden", true);
    let rid = support::rad_init_with(
        &root,
        &profile,
        &profile,
        "orchard",
        "Fruit",
        Visibility::Public,
        true,
    )
    .unwrap();
    remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    // The remote names the RID; the directory's name would predict another.
    let plain = observe(&f, &root, &init_request()).unwrap();
    assert_eq!(
        plain.radicle,
        Radicle::Recreate {
            rid: rid.clone(),
            name: "orchard".into(),
            description: "Fruit".into(),
            clean: true,
            remove_remote: true,
        }
    );
    assert!(plain.warnings.is_empty(), "{:?}", plain.warnings);
    let request = InitRequest {
        name: Some("garden".into()),
        description: Some("other".into()),
        ..init_request()
    };
    let given = observe(&f, &root, &request).unwrap();
    assert_eq!(
        given.radicle, plain.radicle,
        "the document's inputs reproduce the RID; options do not"
    );
    assert_eq!(
        given.warnings,
        [
            "re-init: ignored --name=garden",
            "re-init: ignored --description=other"
        ]
    );
}

#[test]
fn another_delegates_document_at_the_predicted_rid_is_state_conflict() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let signer = f.temp.path().join("bob");
    create_profile(&signer, "bob", None);
    let root = independent(&f, true);
    let stored = stored_project(&root, &profile, &signer, Visibility::Public, true);
    let predicted = weforge::radicle::would_be_rid("my-project", "", "topic", &alice.did).unwrap();
    // Storage at the predicted RID must be inspected even when its document
    // differs from the one creation would write.
    fs::rename(
        profile
            .join("storage")
            .join(stored.trim_start_matches("rad:")),
        profile
            .join("storage")
            .join(predicted.trim_start_matches("rad:")),
    )
    .unwrap();
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    let before = snapshot(&profile.join("storage"));
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.message.contains(&format!("rad inspect {predicted}")),
        "{}",
        error.message
    );
    assert_eq!(snapshot(&profile.join("storage")), before);
}

#[test]
fn a_predicted_rid_repair_uses_the_document_and_warns_about_differing_description() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent(&f, true);
    let stored = support::rad_init_with(
        &root,
        &profile,
        &profile,
        "my-project",
        "Fruit",
        Visibility::Public,
        true,
    )
    .unwrap();
    remove_signed_refs(&profile, &stored, alice.did.trim_start_matches("did:key:"));
    let predicted =
        weforge::radicle::would_be_rid("my-project", "other", "topic", &alice.did).unwrap();
    // The current document's description differs from the predicted inputs.
    fs::rename(
        profile
            .join("storage")
            .join(stored.trim_start_matches("rad:")),
        profile
            .join("storage")
            .join(predicted.trim_start_matches("rad:")),
    )
    .unwrap();
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    let request = InitRequest {
        name: Some("my-project".into()),
        description: Some("other".into()),
        ..init_request()
    };
    let before = snapshot(&profile.join("storage"));
    let observation = observe(&f, &root, &request).unwrap();
    assert_eq!(
        observation.radicle,
        Radicle::Recreate {
            rid: predicted,
            name: "my-project".into(),
            description: "Fruit".into(),
            clean: true,
            remove_remote: false,
        }
    );
    assert!(observation.delegate);
    assert_eq!(
        observation.warnings,
        ["re-init: ignored --description=other"]
    );
    assert_eq!(snapshot(&profile.join("storage")), before);
}

#[test]
fn a_current_branch_other_than_the_documents_default_is_state_conflict_before_anything_changes() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    assert!(
        f.git(&root, &["switch", "-q", "-c", "elsewhere"])
            .status
            .success()
    );
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    let before = snapshot(&storage);
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(error.message.contains("topic"), "{}", error.message);
    assert!(error.recovery.contains("git switch"), "{}", error.recovery);
    assert_eq!(snapshot(&storage), before);
    assert!(
        f.git(&root, &["config", "--get", "remote.rad.url"])
            .status
            .success()
    );
}

#[test]
fn a_signed_repository_without_a_readable_document_is_state_conflict() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    remove_identity_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    // Through the remote.
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.message.contains(&format!("rad inspect {rid}")),
        "{}",
        error.message
    );
    // Through the predicted RID.
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.message.contains(&format!("rad inspect {rid}")),
        "{}",
        error.message
    );
}

#[test]
fn a_directory_git_cannot_open_is_state_conflict() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    fs::remove_dir_all(&storage).unwrap();
    fs::create_dir(&storage).unwrap();
    fs::write(storage.join("note"), "not a repository").unwrap();
    for with_remote in [true, false] {
        if !with_remote {
            assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
        }
        let error = observe(&f, &root, &init_request()).unwrap_err();
        assert_eq!(error.code, "state-conflict", "remote={with_remote}");
        assert!(
            error.message.contains(&format!("rad inspect {rid}")),
            "{}",
            error.message
        );
    }
    assert!(storage.join("note").exists());
}

#[test]
fn a_remote_to_absent_storage_is_an_interrupted_repair_only_at_the_predicted_rid() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    fs::remove_dir_all(profile.join("storage").join(rid.trim_start_matches("rad:"))).unwrap();
    // The state after `rad clean`, before the remote's removal.
    assert_eq!(
        observe(&f, &root, &init_request()).unwrap().radicle,
        Radicle::Recreate {
            rid: rid.clone(),
            name: "my-project".into(),
            description: String::new(),
            clean: false,
            remove_remote: true,
        }
    );
    // Any other RID that storage does not hold is an ordinary missing
    // repository, and the message says the three things that can be true.
    let request = InitRequest {
        name: Some("other".into()),
        ..init_request()
    };
    let error = observe(&f, &root, &request).unwrap_err();
    assert_eq!(error.code, "missing-prerequisite");
    for text in [
        &format!("rad seed {rid}"),
        "reported",
        "git remote remove rad",
    ] {
        assert!(error.recovery.contains(text), "{text}: {}", error.recovery);
    }
}

#[test]
fn existing_naming_this_identitys_unsigned_creation_is_state_conflict() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    assert!(
        f.git(&f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let request = InitRequest {
        existing: Some(rid.clone()),
        ..init_request()
    };
    let error = observe(&f, &f.parent.join("clone"), &request).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.recovery.contains(&format!("rad clean {rid}")),
        "{}",
        error.recovery
    );
}

#[test]
fn existing_attaches_a_plain_clone_to_a_stored_repository() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    assert!(
        f.git(&f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let request = InitRequest {
        existing: Some(rid.clone()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &f.parent.join("clone"), &request).unwrap(),
        Observation {
            radicle: Radicle::Attach(rid),
            delegate: true,
            delegates: vec![alice.did],
            warnings: vec![],
        }
    );
}

#[test]
fn existing_naming_the_rad_remotes_repository_continues() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let request = InitRequest {
        existing: Some(rid.clone()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &root, &request).unwrap().radicle,
        Radicle::Present(rid)
    );
}

#[test]
fn existing_naming_another_repository_is_invalid_input() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let other = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    let request = InitRequest {
        existing: Some(other.into()),
        ..init_request()
    };
    let error = observe(&f, &root, &request).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert!(error.message.contains(&rid), "{}", error.message);
}

#[test]
fn a_malformed_existing_rid_is_invalid_input() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let request = InitRequest {
        existing: Some("rad:nonsense".into()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &root, &request).unwrap_err().code,
        "invalid-input"
    );
}

#[test]
fn malformed_existing_is_invalid_input_before_reading_the_rad_remote() {
    let f = Fixture::new();
    let root = independent(&f, true);
    assert!(
        f.git(
            &root,
            &["remote", "add", "rad", "https://example.test/x.git"]
        )
        .status
        .success()
    );
    let request = InitRequest {
        existing: Some("rad:nonsense".into()),
        ..init_request()
    };
    assert_eq!(
        observe(&f, &root, &request).unwrap_err().code,
        "invalid-input"
    );
}

#[test]
fn existing_remote_mismatch_is_invalid_input_before_reading_the_profile() {
    let f = Fixture::new();
    let root = independent(&f, true);
    let remote = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    let existing = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
    assert!(
        f.git(
            &root,
            &[
                "remote",
                "add",
                "rad",
                "rad://z3gqcJUoA1n9HaHKufZs5FCSGazv5"
            ]
        )
        .status
        .success()
    );
    fs::create_dir(f.home.join(".radicle")).unwrap();
    let request = InitRequest {
        existing: Some(existing.into()),
        ..init_request()
    };
    let error = observe(&f, &root, &request).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert!(error.message.contains(remote), "{}", error.message);
}

#[test]
fn a_repository_missing_from_storage_needs_rad_seed() {
    let f = Fixture::new();
    alice(&f);
    let root = independent(&f, true);
    let rid = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    let request = InitRequest {
        existing: Some(rid.into()),
        ..init_request()
    };
    let error = observe(&f, &root, &request).unwrap_err();
    assert_eq!(error.code, "missing-prerequisite");
    assert!(
        error.recovery.contains(&format!("rad seed {rid}")),
        "{}",
        error.recovery
    );
    assert!(!error.message.contains("remote"), "{}", error.message);
    assert!(!error.recovery.contains("remote"), "{}", error.recovery);

    assert!(
        f.git(
            &root,
            &[
                "config",
                "remote.rad.url",
                "rad://z3gqcJUoA1n9HaHKufZs5FCSGazv5"
            ]
        )
        .status
        .success()
    );
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "missing-prerequisite");
    assert!(
        error.recovery.contains(&format!("rad seed {rid}")),
        "{}",
        error.recovery
    );
}

#[test]
fn a_private_repository_is_unsupported() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let root = independent(&f, true);
    let private = Visibility::Private {
        allow: std::collections::BTreeSet::new(),
    };
    stored_project(&root, &profile, &profile, private, true);
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "unsupported-repository");
    assert!(error.message.contains("rad publish"), "{}", error.message);
}

#[test]
fn another_identitys_repository_is_observed_without_delegation() {
    let f = Fixture::new();
    let (profile, _) = alice(&f);
    let bob_profile = f.temp.path().join("bob");
    let bob = create_profile(&bob_profile, "bob", None);
    let root = independent(&f, true);
    stored_project(&root, &profile, &bob_profile, Visibility::Public, true);
    let observation = observe(&f, &root, &init_request()).unwrap();
    assert!(!observation.delegate);
    assert_eq!(observation.delegates, vec![bob.did]);
    // Alice has not signed Bob's repository; that is not an interrupted
    // creation of hers, and nothing of Bob's is ever cleaned.
    assert!(matches!(observation.radicle, Radicle::Present(_)));
}

#[test]
fn rad_remote_urls_are_read_as_radicle_or_refused() {
    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let other = independent_at(&f, "elsewhere", true);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let nid = alice.did.trim_start_matches("did:key:");
    let namespaced = format!("rad://{}/{nid}", rid.trim_start_matches("rad:"));
    assert!(
        f.git(&root, &["config", "remote.rad.url", &namespaced])
            .status
            .success()
    );
    assert_eq!(
        observe(&f, &root, &init_request()).unwrap().radicle,
        Radicle::Present(rid)
    );

    assert!(
        f.git(
            &other,
            &["remote", "add", "rad", "https://example.test/x.git"]
        )
        .status
        .success()
    );
    let error = observe(&f, &other, &init_request()).unwrap_err();
    assert_eq!(error.code, "unsupported-repository");
    assert!(
        error.message.contains("https://example.test/x.git"),
        "{}",
        error.message
    );
}
