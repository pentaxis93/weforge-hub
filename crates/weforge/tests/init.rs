#![allow(clippy::unwrap_used)]

mod support;

use radicle::identity::Visibility;
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use support::{
    Fixture, create_profile, empty_storage_directory, independent, independent_at, init_request,
    remove_identity_refs, remove_signed_refs, snapshot, stored_project,
};
use support::{
    registry::{self, Script},
    seed::{self, NativeControl, Seed},
};
use weforge::init::{Observation, Radicle};
use weforge::radicle::{StorageState, StoredRepository};
use weforge::report::{ErrorCode, Outcome, render};
use weforge::{cli::InitRequest, init, report::Error, setup::Environment};

// Bounds a hang; it is not a measurement.
const HANG_TIMEOUT: Duration = Duration::from_secs(60);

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
fn a_directory_below_a_file_is_invalid_input() {
    let f = Fixture::new();
    let file = f.parent.join("file");
    fs::write(&file, "keep me").unwrap();
    let error = git_layer(&f, &f.parent, &directory("file/missing/project")).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert_eq!(
        error.message,
        format!("{} is not a directory.", file.display())
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "keep me");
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
fn a_signed_repository_with_co_delegates_under_this_name_names_existing_or_name() {
    use radicle::{
        cob::identity::Identity,
        crypto::{SigningKey, ssh::Keystore},
        profile::Home,
        storage::{ReadRepository, WriteRepository, git::Repository},
    };

    let f = Fixture::new();
    let (profile, alice) = alice(&f);
    let bob = create_profile(&f.temp.path().join("bob"), "bob", None);
    let root = independent(&f, true);
    let rid = support::rad_init_with(
        &root,
        &profile,
        &profile,
        "my-project",
        "",
        Visibility::Public,
        true,
    )
    .unwrap();
    let home = Home::load(&profile).unwrap();
    let signer = SigningKey::load(&Keystore::new(&home.keys()), None).unwrap();
    let repo = Repository::open(
        profile.join("storage").join(rid.trim_start_matches("rad:")),
        rid.parse().unwrap(),
    )
    .unwrap();
    let doc = repo
        .identity_doc()
        .unwrap()
        .doc
        .with_edits(|doc| {
            doc.delegate(bob.did.parse().unwrap());
        })
        .unwrap();
    let revision = Identity::load_mut(&repo, &signer)
        .unwrap()
        .update("Add delegate".parse().unwrap(), "", &doc)
        .unwrap();
    repo.set_identity_head_to(revision).unwrap();
    let stored = weforge::radicle::stored_repository(&profile, &rid).unwrap();
    assert!(matches!(stored, StorageState::Present(ref s)
        if s.signed && s.delegates == [alice.did, bob.did]));
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    let before = snapshot(&profile.join("storage"));
    let error = observe(&f, &root, &init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(error.message.contains(&rid), "{}", error.message);
    assert!(
        error.recovery.contains(&format!("--existing {rid}")),
        "{}",
        error.recovery
    );
    assert!(error.recovery.contains("--name"), "{}", error.recovery);
    assert_eq!(snapshot(&profile.join("storage")), before);
}

#[test]
fn an_own_repository_beside_another_identity_is_never_repaired() {
    for (remote, attach) in [(false, false), (true, false), (false, true)] {
        let f = Fixture::new();
        let (profile, alice) = alice(&f);
        let bob = create_profile(&f.temp.path().join("bob"), "bob", None);
        let root = independent(&f, true);
        let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
        remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
        support::add_namespace(&profile, &rid, bob.did.trim_start_matches("did:key:"));
        if !remote {
            assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
        }
        let before = snapshot(&profile.join("storage"));
        let request = InitRequest {
            existing: attach.then(|| rid.clone()),
            ..init_request()
        };
        let result = observe(&f, &root, &request);
        if remote || attach {
            let observation = result.unwrap();
            assert_eq!(
                observation.radicle,
                if attach {
                    Radicle::Attach(rid.clone())
                } else {
                    Radicle::Present(rid.clone())
                }
            );
            assert!(observation.delegate);
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, "state-conflict");
            assert!(
                error.recovery.contains(&format!("--existing {rid}")),
                "{error:?}"
            );
            assert!(error.recovery.contains("--name"), "{error:?}");
        }
        assert_eq!(snapshot(&profile.join("storage")), before);
    }
}

#[test]
fn unreadable_storage_beside_another_identity_is_never_repaired() {
    for remote in [false, true] {
        let f = Fixture::new();
        let (profile, _) = alice(&f);
        let bob = create_profile(&f.temp.path().join("bob"), "bob", None);
        let root = independent(&f, true);
        let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
        empty_storage_directory(&profile, &rid);
        support::add_namespace(&profile, &rid, bob.did.trim_start_matches("did:key:"));
        if !remote {
            assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
        }
        let before = snapshot(&profile.join("storage"));
        let error = observe(&f, &root, &init_request()).unwrap_err();
        assert_eq!(error.code, "state-conflict");
        assert!(
            error.message.contains(&format!("rad inspect {rid}")),
            "{error:?}"
        );
        assert_eq!(snapshot(&profile.join("storage")), before);
    }
}

#[test]
fn init_keeps_an_own_repository_beside_another_identity_without_cleaning() {
    for (readable, remote, attach, registered) in [
        (true, false, false, true),
        (true, true, false, true),
        (true, false, true, true),
        (true, true, false, false),
        (true, false, true, false),
        (false, false, false, true),
        (false, true, false, true),
    ] {
        let site = Site::new();
        let rid = stored_project(
            &site.root,
            &site.profile,
            &site.profile,
            Visibility::Public,
            true,
        );
        let bob = create_profile(&site.f.temp.path().join("bob"), "bob", None);
        if readable {
            remove_signed_refs(&site.profile, &rid, site.nid());
        } else {
            empty_storage_directory(&site.profile, &rid);
        }
        support::add_namespace(&site.profile, &rid, bob.did.trim_start_matches("did:key:"));
        if !remote {
            assert!(
                site.f
                    .git(&site.root, &["remote", "remove", "rad"])
                    .status
                    .success()
            );
        }
        let before = snapshot(&site.profile.join("storage"));
        // Record clean calls at the native boundary without changing the fake's behavior.
        let script = support::rad_fixture_script().replace(
            "if [ \"$1\" = clean ]; then",
            "if [ \"$1\" = clean ]; then\n  printf '%s\\n' \"$@\" >> \"$RAD_HOME/.test-clean-calls\"",
        );
        assert_ne!(script, support::rad_fixture_script());
        support::script(&site.f.temp.path().join("weforge-tools/rad"), &script);
        if registered {
            site.seed.script(seed::registered());
        } else {
            site.seed.script(seed::registering(site.nid()));
        }
        site.f.use_registry(&site.seed.config());
        let mut command = site.f.command();
        command
            .current_dir(&site.root)
            .args(["init", "--json", "--no-startup"]);
        if attach {
            command.args(["--existing", &rid]);
        }
        let output = command.output().unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        if readable && (remote || attach) {
            assert!(output.status.success(), "{output:?}");
            assert_eq!(report["status"], "ready");
            assert_eq!(report["rid"], rid);
        } else {
            assert!(!output.status.success());
            assert_eq!(report["error"]["code"], "state-conflict");
        }
        assert_eq!(site.seed.stub.count("PUT"), usize::from(!registered));
        assert!(!site.profile.join(".test-clean-calls").exists());
        assert_eq!(snapshot(&site.profile.join("storage")), before);
    }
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

/// Paths under a project with each one's mode and contents.
type Files = std::collections::BTreeMap<PathBuf, (u32, Vec<u8>)>;

/// A committed project, Alice's profile with a running node, a scripted
/// seed and a fake node control socket.
struct Site {
    f: Fixture,
    root: PathBuf,
    profile: PathBuf,
    alice: weforge::radicle::ProfileInfo,
    seed: Seed,
    native: NativeControl,
}

impl Site {
    fn new() -> Self {
        let f = Fixture::new();
        let profile = f.home.join(".radicle");
        let alice = create_profile(&profile, "alice", None);
        let root = canonical(&independent(&f, true));
        let seed = Seed::start();
        let native = NativeControl::start(&profile, alice.did.trim_start_matches("did:key:"));
        Self {
            f,
            root,
            profile,
            alice,
            seed,
            native,
        }
    }

    fn nid(&self) -> &str {
        self.alice.did.trim_start_matches("did:key:")
    }

    fn env(&self, cwd: &Path) -> Environment {
        let mut env = env_in(&self.f, cwd);
        env.registry = Some(self.seed.config());
        env
    }

    fn run(&self, request: InitRequest) -> Result<weforge::report::Report, Error> {
        init::run(request, &mut self.env(&self.root))
    }

    fn remote_rid(&self, root: &Path) -> String {
        let url = self.f.git(root, &["config", "--get", "remote.rad.url"]);
        format!(
            "rad:{}",
            String::from_utf8(url.stdout)
                .unwrap()
                .trim()
                .trim_start_matches("rad://")
        )
    }

    /// The project's files and Git state outside `.git`.
    fn worktree(&self) -> Files {
        let mut files = snapshot(&self.root);
        files.retain(|path, _| !path.starts_with(".git"));
        files
    }

    /// The worktree with `.weforge/config.toml` and its directory set aside,
    /// and that file's text, when it is there.
    fn worktree_and_declaration(&self) -> (Files, Option<String>) {
        let mut files = self.worktree();
        let declaration = files
            .remove(Path::new(".weforge/config.toml"))
            .map(|(_, bytes)| String::from_utf8(bytes).unwrap());
        files.remove(Path::new(".weforge"));
        (files, declaration)
    }

    fn host(&self) -> String {
        self.seed.config().host().to_owned()
    }

    fn template(&self) -> String {
        format!("[forge]\nseed = \"{}\"\n", self.host())
    }

    fn wrote(&self) -> String {
        format!("Wrote .weforge/config.toml (seed: {}).", self.host())
    }

    fn write_declaration(&self, text: &str) {
        fs::create_dir_all(self.root.join(".weforge")).unwrap();
        fs::write(self.root.join(".weforge/config.toml"), text).unwrap();
    }
}

fn present(state: StorageState) -> StoredRepository {
    match state {
        StorageState::Present(stored) => stored,
        other => panic!("expected a stored repository, got {other:?}"),
    }
}

#[test]
fn a_new_radicle_repository_is_created_registered_and_initialized() {
    let site = Site::new();
    site.seed.script(seed::registering(site.nid()));
    let before = site.worktree();
    let report = site.run(init_request()).unwrap();
    let rid = site.remote_rid(&site.root);
    assert_eq!(report.status, "ready");
    assert_eq!(report.outcome, Some(Outcome::Initialized));
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(report.path.as_deref(), Some(site.root.as_path()));
    assert_eq!(
        report.next_steps,
        [format!("View it at {}.", seed::URL), site.wrote()]
    );
    let stored = present(weforge::radicle::stored_repository(&site.profile, &rid).unwrap());
    assert!(stored.public);
    assert_eq!(stored.delegates, std::slice::from_ref(&site.alice.did));
    assert_eq!(site.seed.stub.count("PUT"), 1);
    assert_eq!(site.native.rids().first(), Some(&rid));
    assert_eq!(
        site.worktree_and_declaration(),
        (before, Some(site.template()))
    );
    let text = render(&report, false);
    assert!(
        text.contains(&format!(
            "Initialized WeForge project in {} ({rid})",
            site.root.display()
        )),
        "{text}"
    );
    assert!(!text.contains("Status:"), "{text}");
}

#[test]
fn a_registered_repository_is_reinitialized_without_an_add() {
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    site.seed.script(seed::registered());
    let report = site.run(init_request()).unwrap();
    assert_eq!(report.outcome, Some(Outcome::Reinitialized));
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(
        (site.seed.stub.count("POST"), site.seed.stub.count("PUT")),
        (0, 0)
    );
    assert!(render(&report, false).contains(&format!(
        "Reinitialized existing WeForge project in {} ({rid})",
        site.root.display()
    )));
}

#[test]
fn a_delegate_registers_an_existing_radicle_repository_and_adds_only_its_declaration() {
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    let before = site.worktree();
    let config = fs::read(site.root.join(".git/config")).unwrap();
    site.seed.script(seed::registering(site.nid()));
    let report = site.run(init_request()).unwrap();
    assert_eq!(report.outcome, Some(Outcome::Initialized));
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(
        site.worktree_and_declaration(),
        (before, Some(site.template()))
    );
    assert_eq!(fs::read(site.root.join(".git/config")).unwrap(), config);
}

#[test]
fn a_registered_delegates_rerun_keeps_a_matching_declaration() {
    let site = Site::new();
    stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    let text = format!(
        "# ours\n[forge]\nseed = \"{}.\"\n[x]\ny = 1\n",
        site.host().to_uppercase()
    );
    site.write_declaration(&text);
    let before = site.worktree();
    site.seed.script(seed::registered());
    let report = site.run(init_request()).unwrap();
    assert_eq!(report.outcome, Some(Outcome::Reinitialized));
    assert_eq!(report.next_steps, [format!("View it at {}.", seed::URL)]);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(site.worktree(), before);
}

#[test]
fn a_registered_delegates_rerun_writes_a_missing_declaration() {
    let site = Site::new();
    stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    let before = site.worktree();
    site.seed.script(seed::registered());
    let report = site.run(init_request()).unwrap();
    assert_eq!(report.outcome, Some(Outcome::Reinitialized));
    assert_eq!(
        report.next_steps,
        [format!("View it at {}.", seed::URL), site.wrote()]
    );
    assert_eq!(
        site.worktree_and_declaration(),
        (before, Some(site.template()))
    );
}

#[test]
fn a_conflicting_declaration_is_kept_with_a_warning() {
    let site = Site::new();
    stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    site.write_declaration("[forge]\nseed = \"seed.other\"\n");
    let before = site.worktree();
    site.seed.script(seed::registered());
    let report = site.run(init_request()).unwrap();
    let warning = ".weforge/config.toml: names seed seed.other; left unchanged";
    assert_eq!(report.status, "ready");
    assert!(
        report.warnings.iter().any(|w| w == warning),
        "{:?}",
        report.warnings
    );
    assert_eq!(report.next_steps, [format!("View it at {}.", seed::URL)]);
    assert_eq!(site.worktree(), before);
    let text = render(&report, false);
    assert!(text.contains(&format!("warning: {warning}")), "{text}");
}

#[test]
fn a_non_delegate_of_a_registered_repository_is_reinitialized_without_an_add() {
    let site = Site::new();
    let bob = site.f.temp.path().join("bob");
    create_profile(&bob, "bob", None);
    let rid = stored_project(&site.root, &site.profile, &bob, Visibility::Public, true);
    let node_config = fs::read(site.profile.join("config.json")).unwrap();
    let before = site.worktree();
    site.seed.script(seed::registered());
    let report = site.run(init_request()).unwrap();
    assert_eq!(report.outcome, Some(Outcome::Reinitialized));
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(site.worktree(), before);
    assert!(!site.root.join(".weforge").exists());
    // The local layers are completed; the WeForge layer is not touched.
    assert_eq!(
        (site.seed.stub.count("POST"), site.seed.stub.count("PUT")),
        (0, 0)
    );
    assert_eq!(
        fs::read(site.profile.join("config.json")).unwrap(),
        node_config
    );
}

#[test]
fn a_non_delegate_of_an_unregistered_repository_is_permission_denied() {
    let site = Site::new();
    let bob_profile = site.f.temp.path().join("bob");
    let bob = create_profile(&bob_profile, "bob", None);
    stored_project(
        &site.root,
        &site.profile,
        &bob_profile,
        Visibility::Public,
        true,
    );
    let node_config = fs::read(site.profile.join("config.json")).unwrap();
    site.seed.script(|request| match request.method.as_str() {
        "GET" => seed::plain(false, None),
        other => panic!("unexpected registry request {other}"),
    });
    let error = site.run(init_request()).unwrap_err();
    assert_eq!(error.code, "permission-denied");
    assert_eq!(error.exit(), conventions::Exit::Failed);
    assert!(error.message.contains(&bob.did), "{}", error.message);
    assert_eq!(error.report().status, "error");
    assert_eq!(
        fs::read(site.profile.join("config.json")).unwrap(),
        node_config
    );
}

#[test]
fn existing_attaches_a_plain_clone_and_registers_it() {
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    assert!(
        site.f
            .git(&site.f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let clone = canonical(&site.f.parent.join("clone"));
    site.seed.script(seed::registering(site.nid()));
    let request = InitRequest {
        existing: Some(rid.clone()),
        ..init_request()
    };
    let report = init::run(request, &mut site.env(&clone)).unwrap();
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(site.remote_rid(&clone), rid);
}

#[test]
fn a_plain_clone_without_existing_gets_a_new_rid() {
    let site = Site::new();
    let original = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    assert!(
        site.f
            .git(&site.f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let clone = canonical(&site.f.parent.join("clone"));
    site.seed.script(seed::registering(site.nid()));
    let report = init::run(init_request(), &mut site.env(&clone)).unwrap();
    assert_ne!(report.rid.as_deref(), Some(original.as_str()));
    assert_eq!(report.outcome, Some(Outcome::Initialized));
}

#[test]
fn a_clone_initialized_under_the_originals_identity_is_state_conflict_naming_existing() {
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    assert!(
        site.f
            .git(&site.f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let clone = canonical(&site.f.parent.join("clone"));
    // The original was made on branch `topic`; the clone checks out the
    // same, so the identity document, and the RID, would be identical.
    // `init` sees that before running `rad init`, which would refuse with
    // `attempt to reinitialize`.
    let request = InitRequest {
        name: Some("my-project".into()),
        ..init_request()
    };
    let error = init::run(request, &mut site.env(&clone)).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(error.message.contains(&rid), "{}", error.message);
    assert!(
        error.recovery.contains(&format!("--existing {rid}")),
        "{}",
        error.recovery
    );
    assert!(
        !site
            .f
            .git(&clone, &["config", "--get", "remote.rad.url"])
            .status
            .success()
    );
}

#[test]
fn a_repository_created_without_seeding_is_seeded_after_add_is_accepted() {
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        false,
    );
    let profile = site.profile.clone();
    let native_log = site.native.log();
    let state_at_put = std::sync::Arc::new(std::sync::Mutex::new(None));
    let observed = state_at_put.clone();
    let mut inner = seed::registering(site.nid());
    let policy_rid = rid.clone();
    site.seed.script(move |request| {
        if request.method == "PUT" {
            let home = radicle::profile::Home::load(&profile).unwrap();
            let policy = home
                .policies_mut()
                .unwrap()
                .seed_policy(&policy_rid.parse().unwrap())
                .unwrap();
            *observed.lock().unwrap() = Some((
                policy.is_some(),
                seed::command_names(&native_log).is_empty(),
            ));
        }
        inner(request)
    });
    site.run(init_request()).unwrap();
    assert_eq!(*state_at_put.lock().unwrap(), Some((false, true)));
    let home = radicle::profile::Home::load(&site.profile).unwrap();
    assert!(
        home.policies_mut()
            .unwrap()
            .seed_policy(&rid.parse().unwrap())
            .unwrap()
            .is_some()
    );
    assert_eq!(seed::command_names(&site.native.log()), seed::ANNOUNCE);
}

#[test]
fn options_whose_layer_exists_are_ignored_with_a_warning_each() {
    let site = Site::new();
    stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    site.seed.script(seed::registered());
    let request = InitRequest {
        name: Some("other".into()),
        description: Some("Text".into()),
        alias: Some("bob".into()),
        protect_key: true,
        ..init_request()
    };
    let report = site.run(request).unwrap();
    assert_eq!(
        report.warnings[..4],
        [
            "re-init: ignored --name=other",
            "re-init: ignored --description=Text",
            "re-init: ignored --alias=bob",
            "re-init: ignored --protect-key",
        ]
    );
    let text = render(&report, false);
    let warning = text.find("warning: re-init: ignored --alias=bob").unwrap();
    let outcome = text.find("Reinitialized existing WeForge project").unwrap();
    assert!(warning < outcome, "{text}");
}

#[test]
fn a_registration_still_pending_at_the_timeout_is_incomplete_and_a_rerun_completes() {
    let site = Site::new();
    stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    let signer = site.nid().to_owned();
    let mut added = false;
    site.seed
        .script(move |request| match request.method.as_str() {
            "GET" if !added => seed::plain(false, None),
            "GET" => seed::plain(false, Some(true)),
            "POST" => seed::respond(201, support::registry::challenge_body(1)),
            "PUT" => {
                added = true;
                let rid = request.path().rsplit('/').next().unwrap().to_owned();
                seed::respond(200, support::registry::added_body(&rid, &signer, true))
            }
            other => panic!("unexpected registry request {other}"),
        });
    let request = InitRequest {
        name: Some("ignored".into()),
        alias: Some("bob".into()),
        protect_key: true,
        json: false,
        timeout: Some("2s".into()),
        ..init_request()
    };
    let error = site.run(request).unwrap_err();
    assert_eq!(error.code, "tool-failed");
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    assert_eq!(
        report.warnings[..3],
        [
            "re-init: ignored --name=ignored",
            "re-init: ignored --alias=bob",
            "re-init: ignored --protect-key",
        ]
    );
    let resume = report.resume.unwrap();
    assert_eq!(resume.cwd, site.root);
    assert_eq!(
        resume.argv,
        [
            "weforge",
            "init",
            "--name=ignored",
            "--alias=bob",
            "--protect-key",
            "--timeout=2s"
        ]
    );
    let rid = site.remote_rid(&site.root);
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));

    site.seed.script(seed::registered());
    let ready = site.run(init_request()).unwrap();
    assert_eq!(ready.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(ready.outcome, Some(Outcome::Reinitialized));
    assert_eq!(site.seed.stub.count("PUT"), 1);
}

#[test]
fn a_registry_unreachable_until_the_timeout_is_incomplete() {
    let site = Site::new();
    site.seed.script(|_| Script::Close);
    let request = InitRequest {
        timeout: Some("2s".into()),
        ..init_request()
    };
    let error = site.run(request).unwrap_err();
    assert_eq!(error.code, "tool-failed");
    let report = error.report();
    assert_eq!(
        report.status, "incomplete",
        "the seed may hold an add the client never saw acknowledged"
    );
    assert!(report.resume.is_some());
}

#[test]
fn an_interrupted_run_is_incomplete_and_rerunning_resumes_it() {
    let site = Site::new();
    let mut env = site.env(&site.root);
    let stop = env.processes.stop.clone();
    site.seed.script(move |_| {
        stop.request();
        Script::Hang(Duration::from_secs(5))
    });
    let error = init::run(init_request(), &mut env).unwrap_err();
    assert_eq!(error.code, "interrupted");
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    let resume = report.resume.unwrap();
    assert_eq!(resume.cwd, site.root);
    assert_eq!(resume.argv, ["weforge", "init", "--json"]);
    let rid = site.remote_rid(&site.root);

    site.seed.script(seed::registering(site.nid()));
    let ready = site.run(init_request()).unwrap();
    assert_eq!(ready.rid.as_deref(), Some(rid.as_str()));
}

#[test]
fn a_second_init_in_the_same_project_is_busy() {
    let site = Site::new();
    let (entered, wait) = std::sync::mpsc::channel();
    let release = std::sync::Arc::new(std::sync::Barrier::new(2));
    let hold = release.clone();
    let mut entered = Some(entered);
    site.seed.script(move |_| {
        if let Some(entered) = entered.take() {
            entered.send(()).unwrap();
            hold.wait();
        }
        seed::plain(true, None)
    });
    thread::scope(|scope| {
        let first = scope.spawn(|| site.run(init_request()));
        wait.recv().unwrap();
        assert_eq!(site.run(init_request()).unwrap_err().code, "busy");
        release.wait();
        assert!(first.join().unwrap().is_ok());
    });
}

#[test]
fn a_locked_key_is_refused_before_rad_init() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", Some("disposable-passphrase"));
    fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    let root = canonical(&independent(&f, true));
    let request = InitRequest {
        no_startup: true,
        ..init_request()
    };
    let error = init::run(request, &mut env_in(&f, &root)).unwrap_err();
    assert_eq!(error.code, "credential-required");
    assert!(
        !f.git(&root, &["config", "--get", "remote.rad.url"])
            .status
            .success()
    );
    assert!(
        fs::read_dir(profile.join("storage")).map_or(true, |mut entries| entries.next().is_none())
    );
}

#[test]
fn a_registered_delegate_with_a_locked_key_is_ready_without_a_signature() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    fs::write(profile.join(".weforge-test-node-running"), "").unwrap();
    let root = canonical(&independent(&f, true));
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    // Sign the fixture repository before locking the same identity's key.
    let protected = std::process::Command::new("ssh-keygen")
        .args(["-q", "-p", "-P", "", "-N", "disposable-passphrase", "-f"])
        .arg(profile.join("keys/radicle"))
        .output()
        .unwrap();
    assert!(protected.status.success(), "{protected:?}");
    assert_eq!(
        weforge::radicle::inspect_profile(&profile, None)
            .unwrap()
            .ready()
            .unwrap()
            .signer,
        weforge::radicle::SignerState::Locked
    );
    let seed = Seed::start();
    seed.script(seed::registered());
    let _native = NativeControl::start(&profile, alice.did.trim_start_matches("did:key:"));
    let mut env = env_in(&f, &root);
    env.registry = Some(seed.config());
    let request = InitRequest {
        no_startup: true,
        ..init_request()
    };
    let report = init::run(request, &mut env).unwrap();
    assert_eq!(report.status, "ready");
    assert_eq!(report.outcome, Some(Outcome::Reinitialized));
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!((seed.stub.count("POST"), seed.stub.count("PUT")), (0, 0));
}

#[test]
fn a_non_delegate_with_existing_and_a_registered_rid_is_attached_and_a_plain_rerun_finds_it() {
    let site = Site::new();
    let bob = site.f.temp.path().join("bob");
    create_profile(&bob, "bob", None);
    let rid = stored_project(&site.root, &site.profile, &bob, Visibility::Public, true);
    assert!(
        site.f
            .git(&site.f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let clone = canonical(&site.f.parent.join("clone"));
    site.seed.script(seed::registered());
    let request = InitRequest {
        existing: Some(rid.clone()),
        ..init_request()
    };
    let report = init::run(request, &mut site.env(&clone)).unwrap();
    assert_eq!(report.status, "ready");
    assert_eq!(report.outcome, Some(Outcome::Reinitialized));
    assert_eq!(site.remote_rid(&clone), rid, "attaching needs no authority");
    assert_eq!(site.seed.stub.count("PUT"), 0);
    // The attachment is what a plain rerun finds: no second repository.
    let again = init::run(init_request(), &mut site.env(&clone)).unwrap();
    assert_eq!(again.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(again.outcome, Some(Outcome::Reinitialized));
}

#[test]
fn a_non_delegate_with_existing_and_an_unregistered_rid_is_permission_denied_with_no_remote() {
    let site = Site::new();
    let bob = site.f.temp.path().join("bob");
    create_profile(&bob, "bob", None);
    let rid = stored_project(&site.root, &site.profile, &bob, Visibility::Public, true);
    assert!(
        site.f
            .git(&site.f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let clone = canonical(&site.f.parent.join("clone"));
    site.seed.script(|request| match request.method.as_str() {
        "GET" => seed::plain(false, None),
        other => panic!("unexpected registry request {other}"),
    });
    let request = InitRequest {
        existing: Some(rid),
        ..init_request()
    };
    let error = init::run(request, &mut site.env(&clone)).unwrap_err();
    assert_eq!(error.code, "permission-denied");
    assert!(
        !site
            .f
            .git(&clone, &["config", "--get", "remote.rad.url"])
            .status
            .success()
    );
}

#[test]
fn invalid_creation_options_for_existing_layers_are_warnings() {
    let site = Site::new();
    stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    site.seed.script(seed::registered());
    let long = "d".repeat(256);
    let request = InitRequest {
        name: Some("white space".into()),
        description: Some(long.clone()),
        alias: Some("white space".into()),
        protect_key: true,
        ..init_request()
    };
    let report = site.run(request).unwrap();
    assert_eq!(report.status, "ready");
    assert_eq!(
        report.warnings[..4],
        [
            "re-init: ignored --name=white space".to_owned(),
            format!("re-init: ignored --description={long}"),
            "re-init: ignored --alias=white space".to_owned(),
            "re-init: ignored --protect-key".to_owned(),
        ]
    );
}

#[test]
fn an_interrupted_rad_init_is_repaired_with_the_same_rid() {
    for (readable, remote) in [(true, false), (false, false), (true, true), (false, true)] {
        let site = Site::new();
        let rid = stored_project(
            &site.root,
            &site.profile,
            &site.profile,
            Visibility::Public,
            true,
        );
        if readable {
            remove_signed_refs(&site.profile, &rid, site.nid());
        } else {
            empty_storage_directory(&site.profile, &rid);
        }
        if !remote {
            assert!(
                site.f
                    .git(&site.root, &["remote", "remove", "rad"])
                    .status
                    .success()
            );
        }
        site.seed.script(seed::registering(site.nid()));
        let report = site.run(init_request()).unwrap();
        assert_eq!(
            report.status, "ready",
            "readable={readable} remote={remote}"
        );
        assert_eq!(report.outcome, Some(Outcome::Initialized));
        assert_eq!(
            report.rid.as_deref(),
            Some(rid.as_str()),
            "the repaired repository keeps its RID"
        );
        assert_eq!(site.remote_rid(&site.root), rid);
        let stored = weforge::radicle::stored_repository(&site.profile, &rid).unwrap();
        assert!(
            matches!(stored, weforge::radicle::StorageState::Present(ref s) if s.signed),
            "{stored:?}"
        );
        assert_eq!(site.seed.stub.count("PUT"), 1);
    }
}

#[test]
fn the_resume_command_is_the_invocation_and_finishes_it() {
    // Interrupted inside `rad init --existing`, before the remote is set.
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    assert!(
        site.f
            .git(&site.f.parent, &["clone", "-q", "my-project", "clone"])
            .status
            .success()
    );
    let clone = canonical(&site.f.parent.join("clone"));
    fs::write(site.profile.join(".weforge-test-node-running"), "").unwrap();
    let request = InitRequest {
        directory: Some("clone".into()),
        existing: Some(rid.clone()),
        no_startup: true,
        json: false,
        ..init_request()
    };
    site.f.hang_rad("init");
    let mut env = site.env(&site.f.parent);
    let stop = env.processes.stop.clone();
    let started = site.f.rad_started("init");
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            while !started.exists() {
                thread::sleep(Duration::from_millis(20));
            }
            stop.request();
        });
        init::run(request.clone(), &mut env).unwrap_err()
    });
    assert_eq!(error.code, "interrupted");
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    let resume = report.resume.unwrap();
    assert_eq!(resume.cwd, site.f.parent);
    let existing = format!("--existing={rid}");
    assert_eq!(
        resume.argv,
        [
            "weforge",
            "init",
            existing.as_str(),
            "--no-startup",
            "clone"
        ]
    );
    assert!(
        !site
            .f
            .git(&clone, &["config", "--get", "remote.rad.url"])
            .status
            .success()
    );

    // The reported command, run in the reported directory, attaches the
    // same repository rather than creating a new one.
    site.f.release_rad("init");
    site.seed.script(seed::registering(site.nid()));
    let ready = init::run(request, &mut site.env(&site.f.parent)).unwrap();
    assert_eq!(ready.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(site.remote_rid(&clone), rid);
}

#[test]
fn an_interruption_during_identity_creation_resumes_with_the_same_options() {
    let f = Fixture::new();
    let root = canonical(&independent(&f, true));
    let request = InitRequest {
        alias: Some("bob".into()),
        timeout: Some("1s".into()),
        no_startup: true,
        ..init_request()
    };
    f.hang_rad("auth");
    let mut env = env_in(&f, &root);
    let stop = env.processes.stop.clone();
    let started = f.rad_started("auth");
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            while !started.exists() {
                thread::sleep(Duration::from_millis(20));
            }
            stop.request();
        });
        init::run(request.clone(), &mut env).unwrap_err()
    });
    assert_eq!(error.code, "interrupted");
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    assert_eq!(
        report.resume.unwrap().argv,
        [
            "weforge",
            "init",
            "--alias=bob",
            "--timeout=1s",
            "--json",
            "--no-startup"
        ]
    );
    f.release_rad("auth");
    let again = init::run(request, &mut env_in(&f, &root)).unwrap_err();
    assert_eq!(again.code, "tool-failed");
    let profile = weforge::radicle::inspect_profile(&f.home.join(".radicle"), None)
        .unwrap()
        .ready()
        .unwrap();
    assert_eq!(profile.alias, "bob", "the resume command carried --alias");
}

#[test]
fn an_interrupted_repair_resumes_at_each_boundary() {
    // Interrupt inside `rad clean` (after the branch and inputs are settled,
    // before storage changes) and inside the repair's `rad init` (after the
    // clean and the remote's removal). Each time the reported command, run
    // in the reported directory, finishes with the RID the interrupted
    // creation had.
    for hang in ["clean", "init"] {
        let site = Site::new();
        let rid = stored_project(
            &site.root,
            &site.profile,
            &site.profile,
            Visibility::Public,
            true,
        );
        remove_signed_refs(&site.profile, &rid, site.nid());
        fs::write(site.profile.join(".weforge-test-node-running"), "").unwrap();
        let request = InitRequest {
            no_startup: true,
            ..init_request()
        };
        site.f.hang_rad(hang);
        let mut env = site.env(&site.root);
        let stop = env.processes.stop.clone();
        let started = site.f.rad_started(hang);
        let error = thread::scope(|scope| {
            scope.spawn(|| {
                while !started.exists() {
                    thread::sleep(Duration::from_millis(20));
                }
                stop.request();
            });
            init::run(request.clone(), &mut env).unwrap_err()
        });
        assert_eq!(error.code, "interrupted", "{hang}");
        let report = error.report();
        assert_eq!(report.status, "incomplete");
        let resume = report.resume.unwrap();
        // A repairing run reports the document's inputs, here equal to the
        // directory's name and an empty description.
        assert_eq!(
            resume.argv,
            [
                "weforge",
                "init",
                "--name=my-project",
                "--description=",
                "--json",
                "--no-startup"
            ]
        );
        let storage = site
            .profile
            .join("storage")
            .join(rid.trim_start_matches("rad:"));
        let remote = site
            .f
            .git(&site.root, &["config", "--get", "remote.rad.url"])
            .status
            .success();
        match hang {
            // Nothing removed yet: the remote and the half-made storage stay.
            "clean" => assert!(storage.exists() && remote, "{hang}"),
            // Cleaned and the remote removed: a plain creation remains.
            _ => assert!(!storage.exists() && !remote, "{hang}"),
        }
        site.f.release_rad(hang);
        site.seed.script(seed::registering(site.nid()));
        let reported = InitRequest {
            name: Some("my-project".into()),
            description: Some(String::new()),
            ..request
        };
        let ready = init::run(reported, &mut site.env(&resume.cwd)).unwrap();
        assert_eq!(ready.status, "ready", "{hang}");
        assert_eq!(
            ready.rid.as_deref(),
            Some(rid.as_str()),
            "{hang}: the RID is kept"
        );
        let stored = weforge::radicle::stored_repository(&site.profile, &rid).unwrap();
        assert!(
            matches!(stored, weforge::radicle::StorageState::Present(ref s) if s.signed),
            "{stored:?}"
        );
    }
}

#[test]
fn an_interrupted_repair_with_the_documents_own_inputs_resumes_by_the_reported_command() {
    // The document's name and description differ from the directory's name
    // and from anything given; the repair removes the document; the
    // reported command must still recreate the same RID from each
    // destructive boundary: after `rad clean` (remote still set) and after
    // the remote's removal (inside the repair's `rad init`). Invoked plainly
    // and with `--existing` naming the remote's RID.
    for (hang, with_existing) in [
        ("clean-after", false),
        ("init", false),
        ("clean-after", true),
        ("init", true),
    ] {
        let site = Site::new();
        let garden = canonical(&independent_at(&site.f, "garden", true));
        let rid = support::rad_init_with(
            &garden,
            &site.profile,
            &site.profile,
            "orchard",
            "Fruit",
            Visibility::Public,
            true,
        )
        .unwrap();
        remove_signed_refs(&site.profile, &rid, site.nid());
        fs::write(site.profile.join(".weforge-test-node-running"), "").unwrap();
        let request = InitRequest {
            existing: with_existing.then(|| rid.clone()),
            no_startup: true,
            ..init_request()
        };
        site.f.hang_rad(hang);
        let mut env = site.env(&garden);
        let stop = env.processes.stop.clone();
        let started = site.f.rad_started(hang);
        let error = thread::scope(|scope| {
            scope.spawn(|| {
                while !started.exists() {
                    thread::sleep(Duration::from_millis(20));
                }
                stop.request();
            });
            init::run(request, &mut env).unwrap_err()
        });
        assert_eq!(error.code, "interrupted", "{hang} existing={with_existing}");
        let report = error.report();
        assert_eq!(report.status, "incomplete");
        let resume = report.resume.unwrap();
        assert_eq!(
            resume.argv,
            [
                "weforge",
                "init",
                "--name=orchard",
                "--description=Fruit",
                "--json",
                "--no-startup"
            ],
            "{hang} existing={with_existing}: the document's inputs, and no --existing"
        );
        assert_eq!(resume.cwd, garden);
        let storage = site
            .profile
            .join("storage")
            .join(rid.trim_start_matches("rad:"));
        assert!(!storage.exists(), "{hang}: rad clean has run");
        let remote = site
            .f
            .git(&garden, &["config", "--get", "remote.rad.url"])
            .status
            .success();
        assert_eq!(remote, hang == "clean-after", "{hang}");

        // A plain rerun would predict `garden`'s RID; the reported command
        // predicts and recreates `orchard`'s.
        site.f.release_rad(hang);
        let reported = InitRequest {
            name: Some("orchard".into()),
            description: Some("Fruit".into()),
            no_startup: true,
            ..init_request()
        };
        site.seed.script(seed::registering(site.nid()));
        let ready = init::run(reported, &mut site.env(&resume.cwd)).unwrap();
        assert_eq!(
            ready.rid.as_deref(),
            Some(rid.as_str()),
            "{hang} existing={with_existing}"
        );
        let stored = weforge::radicle::stored_repository(&site.profile, &rid).unwrap();
        assert!(
            matches!(stored, weforge::radicle::StorageState::Present(ref s) if s.signed && s.name == "orchard" && s.description == "Fruit"),
            "{stored:?}"
        );
    }
}

#[test]
fn a_signed_repository_without_a_readable_document_is_left_alone() {
    let site = Site::new();
    let rid = stored_project(
        &site.root,
        &site.profile,
        &site.profile,
        Visibility::Public,
        true,
    );
    remove_identity_refs(&site.profile, &rid, site.nid());
    let storage = site
        .profile
        .join("storage")
        .join(rid.trim_start_matches("rad:"));
    let before = (
        snapshot(&storage),
        fs::read(site.root.join(".git/config")).unwrap(),
    );
    let error = site.run(init_request()).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.message.contains(&format!("rad inspect {rid}")),
        "{}",
        error.message
    );
    assert_eq!(
        (
            snapshot(&storage),
            fs::read(site.root.join(".git/config")).unwrap()
        ),
        before
    );
}

#[test]
fn a_recreation_through_the_remote_keeps_the_documents_name() {
    let site = Site::new();
    let garden = canonical(&independent_at(&site.f, "garden", true));
    let rid = support::rad_init_with(
        &garden,
        &site.profile,
        &site.profile,
        "orchard",
        "Fruit",
        Visibility::Public,
        true,
    )
    .unwrap();
    remove_signed_refs(&site.profile, &rid, site.nid());
    site.seed.script(seed::registering(site.nid()));
    let report = init::run(init_request(), &mut site.env(&garden)).unwrap();
    assert_eq!(
        report.rid.as_deref(),
        Some(rid.as_str()),
        "not the RID the directory's name would predict"
    );
    let stored = weforge::radicle::stored_repository(&site.profile, &rid).unwrap();
    assert!(
        matches!(stored, weforge::radicle::StorageState::Present(ref s) if s.signed && s.name == "orchard"),
        "{stored:?}"
    );
}

#[test]
fn a_non_delegates_unanswered_status_read_is_incomplete() {
    let site = Site::new();
    let bob = site.f.temp.path().join("bob");
    create_profile(&bob, "bob", None);
    stored_project(&site.root, &site.profile, &bob, Visibility::Public, true);
    site.seed.script(|_| Script::Close);
    let request = InitRequest {
        timeout: Some("2s".into()),
        ..init_request()
    };
    let error = site.run(request).unwrap_err();
    assert_eq!(error.code, "tool-failed");
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    assert_eq!(
        report.resume.unwrap().argv,
        ["weforge", "init", "--timeout=2s", "--json"]
    );
}

#[test]
fn a_stop_before_the_project_root_is_known_is_an_error_without_a_resume_command() {
    let site = Site::new();
    let mut env = site.env(&site.root);
    env.processes.stop.request();
    let error = init::run(init_request(), &mut env).unwrap_err();
    assert_eq!(error.code, "interrupted");
    assert_eq!(error.message, "The command was interrupted.");
    let report = error.report();
    assert_eq!(report.status, "error");
    assert!(report.resume.is_none());
}

#[test]
fn an_interruption_inside_the_git_layer_is_incomplete_with_the_resume_command() {
    // The project root is known once `locate` has run, so an interruption
    // inside `git init` is resumable by the same invocation. The wrapper
    // hangs the first `git init` and lets the real one through afterwards.
    let f = Fixture::new();
    let started = f.home.join("git-init-started");
    let mut env = support::git_wrapper(
        &f,
        &format!(
            "if [ \"$1\" = init ] && [ ! -f {started} ]; then : > {started}; sleep 30; fi",
            started = started.display()
        ),
    );
    let stop = env.processes.stop.clone();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            while !started.exists() {
                thread::sleep(Duration::from_millis(20));
            }
            stop.request();
        });
        init::run(directory("fresh"), &mut env).unwrap_err()
    });
    assert_eq!(error.code, "interrupted");
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    let resume = report.resume.unwrap();
    assert_eq!(resume.cwd, f.parent);
    assert_eq!(resume.argv, ["weforge", "init", "--json", "fresh"]);
    // The reported command, run in the reported directory, finishes the Git
    // layer and waits for the first commit, as a first run would.
    let again = init::run(directory("fresh"), &mut env_in(&f, &resume.cwd)).unwrap_err();
    assert_eq!(again.code, "initial-commit-required");
    assert!(f.parent.join("fresh/.git").is_dir());
}

fn init_with_parked_git(f: &Fixture) -> (std::process::Child, i32) {
    use std::time::Instant;
    let env = support::git_wrapper(
        f,
        r#"if [ "$1" = symbolic-ref ]; then printf '%s' "$$" > "$HOME/git-started.tmp" && mv "$HOME/git-started.tmp" "$HOME/git-started"; printf '\033[31mswordfish-secret\033[0m'; printf swordfish-secret >&2; exec sleep 30; fi"#,
    );
    let wrapper = f.temp.path().join("bin/git");
    let real_git = env
        .processes
        .variables
        .get(std::ffi::OsStr::new("REAL_GIT"))
        .unwrap();
    let script = fs::read_to_string(&wrapper).unwrap().replace(
        "\"$REAL_GIT\"",
        &weforge::report::shell_quote(real_git.to_str().unwrap()),
    );
    test_fixture::write_executable(&wrapper, &script);
    let mut child = f
        .command()
        .envs(&env.processes.variables)
        .args(["init", "my-project", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + HANG_TIMEOUT;
    while !f.home.join("git-started").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !f.home.join("git-started").exists() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("initialization must reach an owned Git process within 60 seconds");
    }
    let pid: i32 = fs::read_to_string(f.home.join("git-started"))
        .unwrap()
        .parse()
        .unwrap();
    (child, pid)
}

#[test]
fn signals_stop_children_emit_one_result_and_release_locks() {
    use std::time::{Duration, Instant};
    for signal in test_fixture::conformance::SIGNALS {
        let site = Site::new();
        let (mut child, pid) = init_with_parked_git(&site.f);
        let deadline = Instant::now() + HANG_TIMEOUT;
        rustix::process::kill_process(rustix::process::Pid::from_child(&child), signal).unwrap();
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if child.try_wait().unwrap().is_none() {
            let _ = child.kill();
            panic!("signal must stop the process promptly");
        }
        let out = child.wait_with_output().unwrap();
        let v = support::interrupted_json(&out, signal);
        assert_eq!(v["status"], "incomplete");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("swordfish-secret"));
        assert!(out.stderr.is_empty());
        assert!(
            rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap())
                .is_err(),
            "owned child must be reaped"
        );
        site.seed.script(seed::registering(site.nid()));
        assert_eq!(site.run(init_request()).unwrap().status, "ready");
    }
}

#[test]
fn kill_releases_kernel_locks_and_allows_init_to_resume() {
    let site = Site::new();
    let (mut child, pid) = init_with_parked_git(&site.f);
    child.kill().unwrap();
    child.wait().unwrap();
    // SIGKILL cannot run cleanup. Stop the intentionally parked test tool ourselves.
    let _ = rustix::process::kill_process_group(
        rustix::process::Pid::from_raw(pid).unwrap(),
        rustix::process::Signal::KILL,
    );
    site.seed.script(seed::registering(site.nid()));
    assert_eq!(site.run(init_request()).unwrap().status, "ready");
}

#[test]
fn completed_invocation_releases_locks_even_while_an_unrelated_child_runs() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    struct UnrelatedChild(std::process::Child);

    impl Drop for UnrelatedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct RunFinished<'a>(&'a AtomicBool);

    impl Drop for RunFinished<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    // The explicit unlock against a forked child's duplicate descriptor is
    // pinned in state.rs's unit tests; a spawned child closes the lock on exec.
    let site = Site::new();
    site.f.hang_rad("init");
    let mut env = site.env(&site.root);
    let stop = env.processes.stop.clone();
    let started = site.f.rad_started("init");
    let mut child = UnrelatedChild(
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap(),
    );
    let finished = AtomicBool::new(false);
    let error = thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let deadline = Instant::now() + HANG_TIMEOUT;
            while !started.exists() {
                if finished.load(Ordering::Acquire) {
                    return false;
                }
                if Instant::now() >= deadline {
                    stop.request();
                    return false;
                }
                thread::sleep(Duration::from_millis(20));
            }
            stop.request();
            true
        });
        let result = {
            // Notify the watcher on both return and panic before the scope joins it.
            let _finished = RunFinished(&finished);
            init::run(init_request(), &mut env)
        };
        assert!(
            watcher.join().unwrap(),
            "initialization must reach the rad init marker within 60 seconds before finishing"
        );
        result.unwrap_err()
    });
    assert_eq!(error.code, "interrupted");
    assert!(child.0.try_wait().unwrap().is_none());
    site.f.release_rad("init");
    site.seed.script(seed::registering(site.nid()));
    let resumed = site.run(init_request());
    assert_eq!(resumed.unwrap().status, "ready");
}

#[test]
fn a_non_delegate_is_told_what_registration_work_is_pending() {
    for (registered, unverified, pending, recovery) in [
        (false, true, "an add pending", "once the add completes"),
        (false, false, "a removal pending", "Ask a delegate"),
        (
            true,
            false,
            "a restore pending",
            "once the restore completes",
        ),
    ] {
        let site = Site::new();
        let bob_profile = site.f.temp.path().join("bob");
        let bob = create_profile(&bob_profile, "bob", None);
        let rid = stored_project(
            &site.root,
            &site.profile,
            &bob_profile,
            Visibility::Public,
            true,
        );
        let config = fs::read(site.root.join(".git/config")).unwrap();
        let node_config = fs::read(site.profile.join("config.json")).unwrap();
        site.seed
            .script(move |request| match request.method.as_str() {
                "GET" => seed::plain(registered, Some(unverified)),
                other => panic!("unexpected registry request {other}"),
            });
        let error = site.run(init_request()).unwrap_err();
        assert_eq!(error.code, "permission-denied");
        assert_eq!(error.exit(), conventions::Exit::Failed);
        assert_eq!(error.report().rid.as_deref(), Some(rid.as_str()));
        assert!(error.message.contains(pending), "{}", error.message);
        assert!(error.recovery.contains(recovery), "{}", error.recovery);
        assert!(error.message.contains(&bob.did), "{}", error.message);
        assert_eq!(fs::read(site.root.join(".git/config")).unwrap(), config);
        assert_eq!(
            fs::read(site.profile.join("config.json")).unwrap(),
            node_config
        );
        assert_eq!(site.seed.methods(), ["GET"]);
    }
}

#[test]
fn an_init_stopped_by_an_incompatible_seed_completes_once_the_seed_serves_its_contract() {
    let site = Site::new();
    site.seed.script(seed::registering(site.nid()));
    site.seed.stub.script_discovery(|_| Script::Respond {
        status: 200,
        body: registry::discovery_body(&["weforge-registry-v2"]),
    });
    let error = site.run(init_request()).unwrap_err();
    assert_eq!(error.code, ErrorCode::IncompatibleSeed);
    let report = error.report();
    assert_eq!(report.status, "error");
    assert!(report.resume.is_none());
    assert_eq!(error.exit(), conventions::Exit::Failed);
    assert_eq!(site.seed.stub.count("PUT"), 0);
    let rid = site.remote_rid(&site.root);
    assert!(
        rid.starts_with("rad:z"),
        "the local layers were made: {rid}"
    );

    site.seed.stub.serve_discovery();
    let report = site.run(init_request()).unwrap();
    assert_eq!(report.status, "ready");
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(site.seed.stub.count("PUT"), 1);
}

#[test]
fn an_uninvited_init_is_refused_before_seeding_or_announcing() {
    for refuse_at in ["POST", "PUT"] {
        let site = Site::new();
        let node_config = fs::read(site.profile.join("config.json")).unwrap();
        site.seed
            .script(move |request| match request.method.as_str() {
                "GET" => seed::plain(false, None),
                "POST" if refuse_at == "POST" => {
                    seed::respond(403, registry::error_body("not-admitted", false))
                }
                "POST" => seed::respond(201, registry::challenge_body(1)),
                "PUT" => seed::respond(403, registry::error_body("not-admitted", false)),
                other => panic!("unexpected registry request {other}"),
            });
        let error = site.run(init_request()).unwrap_err();
        assert_eq!(error.code, ErrorCode::PublicUnavailable, "{refuse_at}");
        assert_eq!(error.exit(), conventions::Exit::Failed);
        let report = error.report();
        assert_eq!(report.status, "error");
        assert!(report.resume.is_none());
        let rid = report.rid.as_deref().unwrap();
        assert_eq!(site.remote_rid(&site.root), rid);
        assert!(
            error.message.contains("invited"),
            "{refuse_at}: {}",
            error.message
        );
        assert!(
            error.recovery.contains("This run did not seed or announce")
                && error.recovery.contains("contents")
                && error.recovery.contains("machine"),
            "{refuse_at}: {}",
            error.recovery
        );
        assert!(
            seed::command_names(&site.native.log()).is_empty(),
            "{refuse_at}: nothing may be announced to the node"
        );
        let home = radicle::profile::Home::load(&site.profile).unwrap();
        assert_eq!(
            home.policies_mut()
                .unwrap()
                .seed_policy(&rid.parse().unwrap())
                .unwrap(),
            None,
            "{refuse_at}: repository must remain unseeded"
        );
        assert_eq!(
            fs::read(site.profile.join("config.json")).unwrap(),
            node_config,
            "{refuse_at}: node config must not add the refusing seed"
        );
        assert!(!site.root.join(".weforge").exists());
    }
}

#[test]
fn an_init_cut_off_between_add_and_announcement_resumes_to_ready() {
    let site = Site::new();
    let mut env = site.env(&site.root);
    let stop = env.processes.stop.clone();
    let signer = site.nid().to_owned();
    let native_log = site.native.log();
    let mut added = false;
    site.seed
        .script(move |request| match request.method.as_str() {
            "GET" if !added => seed::plain(false, None),
            "GET" => {
                let announced = seed::command_names(&native_log)
                    .iter()
                    .any(|command| command == "announceRefsFor");
                if announced {
                    seed::plain(true, None)
                } else {
                    seed::plain(false, Some(true))
                }
            }
            "POST" => seed::respond(201, registry::challenge_body(1)),
            "PUT" => {
                added = true;
                stop.request();
                let rid = request.path().rsplit('/').next().unwrap().to_owned();
                seed::respond(200, registry::added_body(&rid, &signer, true))
            }
            other => panic!("unexpected registry request {other}"),
        });
    let error = init::run(init_request(), &mut env).unwrap_err();
    assert_eq!(error.code, ErrorCode::Interrupted);
    let report = error.report();
    assert_eq!(report.status, "incomplete");
    assert!(report.resume.is_some());
    let rid = site.remote_rid(&site.root);
    assert_eq!(report.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(site.seed.stub.count("PUT"), 1);
    assert!(
        seed::command_names(&site.native.log()).is_empty(),
        "cut off before announcing"
    );
    let home = radicle::profile::Home::load(&site.profile).unwrap();
    assert_eq!(
        home.policies_mut()
            .unwrap()
            .seed_policy(&rid.parse().unwrap())
            .unwrap(),
        None,
        "cut off before seeding"
    );

    let ready = site.run(init_request()).unwrap();
    assert_eq!(ready.status, "ready");
    assert_eq!(ready.rid.as_deref(), Some(rid.as_str()));
    assert_eq!(site.seed.stub.count("PUT"), 1);
    assert_eq!(seed::command_names(&site.native.log()), seed::ANNOUNCE);
    assert!(
        home.policies_mut()
            .unwrap()
            .seed_policy(&rid.parse().unwrap())
            .unwrap()
            .is_some(),
        "seeded once resumed"
    );
    assert!(site.root.join(".weforge/config.toml").is_file());
}
