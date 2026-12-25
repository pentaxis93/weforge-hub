#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

mod support;

use radicle::identity::Visibility;
use support::{
    Fixture, create_profile, empty_storage_directory, independent, remove_identity_refs,
    remove_signed_refs, stored_project,
};
use weforge::process::Processes;
use weforge::radicle::{self as adapter, StorageState, StoredRepository};

const ABSENT: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";

fn present(state: StorageState) -> StoredRepository {
    match state {
        StorageState::Present(stored) => stored,
        other => panic!("expected a stored repository, got {other:?}"),
    }
}

#[test]
fn profile_did_reads_the_key_without_unlocking_it() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    assert_eq!(adapter::profile_did(&profile).unwrap(), None);
    let alice = create_profile(&profile, "alice", Some("disposable-passphrase"));
    assert_eq!(adapter::profile_did(&profile).unwrap(), Some(alice.did));
}

#[test]
fn a_repository_absent_from_storage_reads_as_absent() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    assert_eq!(
        adapter::stored_repository(&profile, ABSENT).unwrap(),
        StorageState::Absent
    );
    create_profile(&profile, "alice", None);
    assert_eq!(
        adapter::stored_repository(&profile, ABSENT).unwrap(),
        StorageState::Absent
    );
}

#[test]
fn a_stored_repository_reads_its_visibility_delegates_and_signature() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    assert_eq!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Present(StoredRepository {
            name: "my-project".into(),
            description: String::new(),
            default_branch: "topic".into(),
            public: true,
            delegates: vec![alice.did],
            signed: true,
            others: false,
        })
    );
}

#[test]
fn a_repository_without_this_identitys_signed_refs_reads_as_unsigned() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    let stored = present(adapter::stored_repository(&profile, &rid).unwrap());
    assert!(!stored.signed);
    assert!(!stored.others);
    assert_eq!(stored.delegates, vec![alice.did]);
}

#[test]
fn another_identitys_refs_are_read_independently_of_the_identity_document() {
    for readable in [true, false] {
        let f = Fixture::new();
        let profile = f.home.join(".radicle");
        let alice = create_profile(&profile, "alice", None);
        let bob = create_profile(&f.temp.path().join("bob"), "bob", None);
        let root = independent(&f, true);
        let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
        if readable {
            remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
        } else {
            empty_storage_directory(&profile, &rid);
        }
        support::add_namespace(&profile, &rid, bob.did.trim_start_matches("did:key:"));
        let state = adapter::stored_repository(&profile, &rid).unwrap();
        if readable {
            assert!(
                matches!(state, StorageState::Present(ref stored) if !stored.signed && stored.others),
                "{state:?}"
            );
        } else {
            assert!(
                matches!(
                    state,
                    StorageState::Unreadable {
                        signed: false,
                        others: true,
                        ..
                    }
                ),
                "{state:?}"
            );
        }
    }
}

#[test]
fn malformed_signed_refs_are_a_storage_conflict() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    let sigrefs = storage
        .join("refs/namespaces")
        .join(alice.did.trim_start_matches("did:key:"))
        .join("refs/rad/sigrefs");
    std::fs::write(&sigrefs, "this is not an object id\n").unwrap();

    let error = adapter::stored_repository(&profile, &rid).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.message.contains(&format!("rad inspect {rid}")),
        "{}",
        error.message
    );
}

#[test]
fn a_storage_directory_without_an_identity_document_reads_as_unreadable() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    empty_storage_directory(&profile, &rid);
    assert!(matches!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Unreadable {
            signed: false,
            others: false,
            ..
        }
    ));
}

#[test]
fn a_signed_repository_without_a_readable_document_reads_as_unreadable_and_signed() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    remove_identity_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    assert!(matches!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Unreadable {
            signed: true,
            others: false,
            ..
        }
    ));
}

#[test]
fn a_directory_that_is_not_a_git_repository_reads_as_unopenable() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    std::fs::remove_dir_all(&storage).unwrap();
    std::fs::create_dir(&storage).unwrap();
    std::fs::write(storage.join("note"), "not a repository").unwrap();
    assert!(matches!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Unopenable(_)
    ));
}

#[test]
fn would_be_rid_is_the_rid_rad_init_creates() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let branch = String::from_utf8(f.git(&root, &["symbolic-ref", "--short", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let predicted = adapter::would_be_rid("my-project", "", &branch, &alice.did).unwrap();
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    assert_eq!(predicted, rid);
    assert_ne!(
        adapter::would_be_rid("other", "", &branch, &alice.did).unwrap(),
        rid
    );
    assert_ne!(
        adapter::would_be_rid("my-project", "text", &branch, &alice.did).unwrap(),
        rid
    );
    assert_eq!(
        adapter::would_be_rid("white space", "", &branch, &alice.did)
            .unwrap_err()
            .code,
        "invalid-input"
    );
}

#[test]
fn a_private_repository_reads_as_not_public() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let private = Visibility::Private {
        allow: std::collections::BTreeSet::new(),
    };
    let rid = stored_project(&root, &profile, &profile, private, true);
    assert!(!present(adapter::stored_repository(&profile, &rid).unwrap()).public);
}

#[test]
fn another_identitys_repository_lists_only_that_delegate_and_is_unsigned_by_this_one() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let bob_profile = f.temp.path().join("bob");
    let bob = create_profile(&bob_profile, "bob", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &bob_profile, Visibility::Public, true);
    let stored = present(adapter::stored_repository(&profile, &rid).unwrap());
    assert_eq!(stored.delegates, vec![bob.did]);
    assert!(!stored.signed, "Bob signed it; Alice did not");
}

#[test]
fn ensure_seeded_seeds_only_an_unseeded_repository() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, false);
    assert!(adapter::ensure_seeded(&profile, &rid).unwrap());
    assert!(!adapter::ensure_seeded(&profile, &rid).unwrap());
    let home = radicle::profile::Home::load(&profile).unwrap();
    let policy = home
        .policies_mut()
        .unwrap()
        .seed_policy(&rid.parse().unwrap())
        .unwrap()
        .unwrap()
        .policy;
    assert_eq!(
        policy,
        radicle::node::policy::SeedingPolicy::Allow {
            scope: radicle::node::policy::Scope::All
        }
    );
}

#[test]
fn a_seeded_repository_keeps_its_scope() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, false);
    let home = radicle::profile::Home::load(&profile).unwrap();
    home.policies_mut()
        .unwrap()
        .seed(
            &rid.parse().unwrap(),
            radicle::node::policy::Scope::Followed,
        )
        .unwrap();
    assert!(!adapter::ensure_seeded(&profile, &rid).unwrap());
    assert_eq!(
        home.policies_mut()
            .unwrap()
            .seed_policy(&rid.parse().unwrap())
            .unwrap()
            .unwrap()
            .policy,
        radicle::node::policy::SeedingPolicy::Allow {
            scope: radicle::node::policy::Scope::Followed
        }
    );
}

#[test]
fn a_blocking_policy_is_left_for_its_owner() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, false);
    let home = radicle::profile::Home::load(&profile).unwrap();
    home.policies_mut()
        .unwrap()
        .set_seed_policy(&rid.parse().unwrap(), radicle::node::policy::Policy::Block)
        .unwrap();
    let error = adapter::ensure_seeded(&profile, &rid).unwrap_err();
    assert_eq!(error.code, "state-conflict");
    assert!(
        error.message.contains(&format!("rad seed {rid}")),
        "{}",
        error.message
    );
    assert_eq!(
        home.policies_mut()
            .unwrap()
            .seed_policy(&rid.parse().unwrap())
            .unwrap()
            .unwrap()
            .policy,
        radicle::node::policy::SeedingPolicy::Block
    );
}

#[test]
fn names_and_descriptions_follow_radicles_project_rules() {
    assert!(adapter::validate_name("my-project").is_ok());
    assert!(adapter::validate_description("").is_ok());
    assert!(adapter::validate_description(&"d".repeat(255)).is_ok());
    for name in ["", "white space", "a/b", &"x".repeat(256)] {
        assert_eq!(
            adapter::validate_name(name).unwrap_err().code,
            "invalid-input",
            "{name:?}"
        );
    }
    assert_eq!(
        adapter::validate_description(&"d".repeat(256))
            .unwrap_err()
            .code,
        "invalid-input"
    );
}

#[test]
fn a_repository_id_that_is_not_canonical_is_invalid_input() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    for rid in ["z3gqcJUoA1n9HaHKufZs5FCSGazv5", "rad:nonsense"] {
        assert_eq!(
            adapter::stored_repository(&profile, rid).unwrap_err().code,
            "invalid-input",
            "{rid}"
        );
    }
}

fn rad(f: &Fixture) -> PathBuf {
    f.temp.path().join("weforge-tools/rad")
}

fn processes(f: &Fixture) -> Processes {
    f.env().processes
}

fn args(profile: &Path) -> Vec<String> {
    std::fs::read_to_string(profile.join(".test-rad-init-args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn remote(f: &Fixture, root: &Path) -> String {
    String::from_utf8(f.git(root, &["config", "--get", "remote.rad.url"]).stdout)
        .unwrap()
        .trim()
        .to_owned()
}

#[test]
fn rad_init_creates_a_public_unseeded_repository_named_as_given() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    adapter::rad_init(
        &processes(&f),
        &rad(&f),
        &root,
        "orchard",
        "Fruit trees",
        None,
    )
    .unwrap();
    assert_eq!(
        args(&profile),
        [
            "init",
            "--public",
            "--no-seed",
            "--name",
            "orchard",
            "--description",
            "Fruit trees",
            "--no-confirm"
        ]
    );
    let rid = format!("rad:{}", remote(&f, &root).trim_start_matches("rad://"));
    assert_eq!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Present(StoredRepository {
            name: "orchard".into(),
            description: "Fruit trees".into(),
            default_branch: "topic".into(),
            public: true,
            delegates: vec![alice.did],
            signed: true,
            others: false,
        })
    );
    assert!(adapter::ensure_seeded(&profile, &rid).unwrap());
}

#[test]
fn rad_init_failure_reports_rad_inits_own_message() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    adapter::rad_init(&processes(&f), &rad(&f), &root, "orchard", "", None).unwrap();
    let error =
        adapter::rad_init(&processes(&f), &rad(&f), &root, "orchard", "", None).unwrap_err();
    assert_eq!(error.code, "tool-failed");
    assert!(
        error
            .message
            .contains("repository is already initialized with remote rad://"),
        "{}",
        error.message
    );
    assert!(!error.message.contains('\u{1b}'));
}

#[test]
fn an_identical_identity_document_fails_as_rad_init_does() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    adapter::rad_init(&processes(&f), &rad(&f), &root, "orchard", "", None).unwrap();
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    let error =
        adapter::rad_init(&processes(&f), &rad(&f), &root, "orchard", "", None).unwrap_err();
    assert_eq!(error.code, "tool-failed");
    assert!(
        error.message.contains("attempt to reinitialize"),
        "{}",
        error.message
    );
}

#[test]
fn rad_init_existing_attaches_a_clone_to_the_stored_repository() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    let clone = f.parent.join("clone");
    assert!(
        f.git(&f.parent, &["clone", "-q", root.to_str().unwrap(), "clone"])
            .status
            .success()
    );
    adapter::rad_init_existing(&processes(&f), &rad(&f), &clone, &rid, None).unwrap();
    assert_eq!(
        args(&profile),
        ["init", "--existing", rid.as_str(), "--no-confirm"]
    );
    assert_eq!(
        remote(&f, &clone),
        format!("rad://{}", rid.trim_start_matches("rad:"))
    );
}

#[test]
fn rad_init_existing_with_an_rid_not_in_storage_fails_with_its_message() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let error =
        adapter::rad_init_existing(&processes(&f), &rad(&f), &root, ABSENT, None).unwrap_err();
    assert_eq!(error.code, "tool-failed");
    assert!(
        error.message.contains("not found in storage"),
        "{}",
        error.message
    );
}

#[test]
fn rad_clean_removes_an_unsigned_repository_and_keeps_a_signed_one() {
    let f = Fixture::new();
    let profile = f.home.join(".radicle");
    let alice = create_profile(&profile, "alice", None);
    let root = independent(&f, true);
    let rid = stored_project(&root, &profile, &profile, Visibility::Public, true);
    adapter::rad_clean(&processes(&f), &rad(&f), &root, &rid).unwrap();
    assert!(matches!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Present(_)
    ));
    remove_signed_refs(&profile, &rid, alice.did.trim_start_matches("did:key:"));
    adapter::rad_clean(&processes(&f), &rad(&f), &root, &rid).unwrap();
    assert_eq!(
        adapter::stored_repository(&profile, &rid).unwrap(),
        StorageState::Absent
    );
    // `rad init` after the clean creates the same RID again.
    assert!(f.git(&root, &["remote", "remove", "rad"]).status.success());
    adapter::rad_init(&processes(&f), &rad(&f), &root, "my-project", "", None).unwrap();
    assert_eq!(
        format!("rad:{}", remote(&f, &root).trim_start_matches("rad://")),
        rid
    );
}

#[test]
fn rad_init_failure_sanitizes_and_bounds_the_native_diagnostic() {
    let cases = [
        (
            "printf '\\033[31mbad\\033[0m\\001\\r\\tline\\nnext\\n' >&2; exit 1".to_owned(),
            "rad init failed: [31mbad[0m\tline\nnext".to_owned(),
        ),
        (
            format!("printf '%s' '{}' >&2; exit 1", "λ".repeat(600)),
            format!("rad init failed: {}", "λ".repeat(500)),
        ),
        (
            "exit 7".to_owned(),
            "rad init failed (exit status: 7).".to_owned(),
        ),
        (
            "printf ' \\t\\n' >&2; printf 'fallback\\001\\r\\n'; exit 1".to_owned(),
            "rad init failed: fallback".to_owned(),
        ),
    ];
    for (body, expected) in cases {
        let f = Fixture::new();
        let root = independent(&f, true);
        support::script(&rad(&f), &body);
        let error =
            adapter::rad_init(&processes(&f), &rad(&f), &root, "orchard", "", None).unwrap_err();
        assert_eq!(error.code, "tool-failed");
        assert_eq!(error.message, expected);
    }
}
