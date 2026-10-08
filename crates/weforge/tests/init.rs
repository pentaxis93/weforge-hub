#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};
use support::{Fixture, independent, independent_at, init_request, snapshot};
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
