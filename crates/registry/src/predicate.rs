use std::path::Path;
use std::time::Instant;

use serde_json::Value;
use weforge_seed_radicle::{CancellationToken, Error as NodeError, Profile, Rid};

use crate::{Error, Target};

pub(crate) fn visibility_from_json(document: &[u8]) -> Result<bool, Error> {
    let value: Value = serde_json::from_slice(document)
        .map_err(|_| Error::ContentUnavailable("identity document is invalid".to_owned()))?;
    let object = value.as_object().ok_or_else(|| {
        Error::ContentUnavailable("identity document is not an object".to_owned())
    })?;
    let Some(visibility) = object.get("visibility") else {
        return Ok(true);
    };
    match visibility {
        Value::String(value) if value == "public" => Ok(true),
        Value::String(value) if value == "private" => Ok(false),
        Value::Object(value)
            if value.len() == 1 && value.get("type").and_then(Value::as_str) == Some("public") =>
        {
            Ok(true)
        }
        Value::Object(value)
            if value.len() == 1 && value.get("type").and_then(Value::as_str) == Some("private") =>
        {
            Ok(false)
        }
        Value::Object(value)
            if value.len() == 2
                && value.get("type").and_then(Value::as_str) == Some("private")
                && value.get("allow").is_some_and(Value::is_array) =>
        {
            Ok(false)
        }
        _ => Err(Error::NotPublic(
            "identity has an unrecognized non-public visibility".to_owned(),
        )),
    }
}

fn checked_repository(
    profile: &Profile,
    rid: &Rid,
) -> Result<weforge_seed_radicle::Repository, Error> {
    profile
        .checked_repository(rid)
        .map_err(|error| match &error {
            NodeError::ExternalObjects(_) => Error::UnsupportedExternalObjects(error.to_string()),
            NodeError::UnsafeStorage(message) => Error::UnsafeStorage(message.clone()),
            _ => Error::ContentUnavailable(format!(
                "native repository storage is unavailable: {error}"
            )),
        })
}

fn commit_oid(repository: &git2::Repository, reference: &str) -> Result<git2::Oid, Error> {
    let oid = repository.refname_to_id(reference).map_err(|_| {
        Error::ContentUnavailable(format!("required commit ref is unavailable: {reference}"))
    })?;
    repository.find_commit(oid).map_err(|_| {
        Error::ContentUnavailable(format!("required ref is not a commit: {reference}"))
    })?;
    Ok(oid)
}

fn embedded_identity(
    repository: &git2::Repository,
    commit: git2::Oid,
) -> Result<git2::Blob<'_>, Error> {
    let commit = repository
        .find_commit(commit)
        .map_err(|_| Error::ContentUnavailable("identity commit is unavailable".to_owned()))?;
    let tree = commit
        .tree()
        .map_err(|_| Error::ContentUnavailable("identity tree is unavailable".to_owned()))?;
    let entry = tree
        .get_path(Path::new("embeds/radicle.json"))
        .map_err(|_| {
            Error::ContentUnavailable("required identity blob is unavailable".to_owned())
        })?;
    repository
        .find_blob(entry.id())
        .map_err(|_| Error::ContentUnavailable("required identity blob is unavailable".to_owned()))
}

pub(crate) fn verify(
    profile: &Profile,
    rid: &Rid,
    target: &Target,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<(), Error> {
    if cancellation.is_cancelled() {
        return Err(Error::Interrupted("operation interrupted".to_owned()));
    }
    let repository = checked_repository(profile, rid)?;
    let branch_ref = format!(
        "refs/namespaces/{}/{}",
        target.creator_nid,
        target.branch.as_str()
    );
    let root_ref = format!("refs/namespaces/{}/refs/rad/root", target.creator_nid);
    let sigrefs_ref = format!("refs/namespaces/{}/refs/rad/sigrefs", target.creator_nid);
    let branch_tip = commit_oid(&repository.backend, &branch_ref)?;
    let root = commit_oid(&repository.backend, &root_ref)?;
    let _sigrefs = commit_oid(&repository.backend, &sigrefs_ref)?;
    let identity = commit_oid(&repository.backend, "refs/rad/id")?;
    let root_blob = embedded_identity(&repository.backend, root)?;
    let rid_oid = git2::Oid::from_bytes(AsRef::<[u8]>::as_ref(&**rid))
        .map_err(|error| Error::OperationFailed(error.to_string()))?;
    if root_blob.id() != rid_oid {
        return Err(Error::IdentityMismatch(
            "identity root does not bind to the requested RID".to_owned(),
        ));
    }
    let root_is_ancestor = repository
        .backend
        .graph_descendant_of(identity, root)
        .map_err(|_| Error::GitCommandFailed("cannot check identity-root ancestry".to_owned()))?;
    if identity != root && !root_is_ancestor {
        return Err(Error::IdentityMismatch(
            "identity root is not an ancestor of native identity".to_owned(),
        ));
    }
    let identity_blob = embedded_identity(&repository.backend, identity)?;
    if !visibility_from_json(identity_blob.content())? {
        return Err(Error::NotPublic("identity is private".to_owned()));
    }
    profile.identity(rid).map_err(|error| {
        Error::IdentityInspectionFailed(format!(
            "native identity inspection did not succeed: {error}"
        ))
    })?;
    let initial = git2::Oid::from_bytes(AsRef::<[u8]>::as_ref(&target.initial_commit))
        .map_err(|error| Error::OperationFailed(error.to_string()))?;
    let initial_commit = repository
        .backend
        .find_commit(initial)
        .map_err(|_| Error::ContentUnavailable("initial commit is unavailable".to_owned()))?;
    let contained = repository
        .backend
        .graph_descendant_of(branch_tip, initial)
        .map_err(|_| Error::GitCommandFailed("cannot check target ancestry".to_owned()))?;
    if branch_tip != initial && !contained {
        return Err(Error::TargetNotInBranch(
            "initial commit is not in the recorded creator branch".to_owned(),
        ));
    }
    initial_commit
        .tree()
        .map_err(|_| Error::ContentUnavailable("cannot read initial commit tree".to_owned()))?;
    let fsck = profile
        .fsck_commit(rid, &target.initial_commit, deadline, cancellation)
        .map_err(|error| match error {
            NodeError::TimedOut => Error::Timeout("Git verification timed out".to_owned()),
            NodeError::Cancelled => Error::Interrupted("operation interrupted".to_owned()),
            other => Error::GitCommandFailed(format!("cannot run git: {other}")),
        })?;
    if !fsck.success {
        return if fsck.missing {
            Err(Error::ContentUnavailable(
                "Git content required by the initial commit is unavailable".to_owned(),
            ))
        } else {
            Err(Error::ContentInvalid(
                "Git fsck failed for the initial commit".to_owned(),
            ))
        };
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use weforge_seed_radicle::{CancellationToken, Profile};

    use super::{verify, visibility_from_json};
    use crate::fixture::{Graph, OTHER, creator_ref, document, git, git_input, hex_bytes};
    use crate::{ErrorCode, Target};

    fn verify_with(profile: &Profile, graph: &Graph, target: &Target) -> Result<(), ErrorCode> {
        verify(
            profile,
            &graph.rid,
            target,
            Instant::now() + Duration::from_secs(30),
            &CancellationToken::new(),
        )
        .map_err(|error| error.code())
    }

    fn verify_initial(graph: &Graph, initial: &str) -> Result<(), ErrorCode> {
        verify_with(&graph.profile(), graph, &graph.target(initial))
    }

    /// Replace the RID directory with the layout of a worktree that borrows
    /// every object and ref from a complete repository through `commondir`.
    fn borrow_through_commondir(graph: &Graph) {
        let external = graph.root.join("external.git");
        fs::rename(&graph.storage, &external).unwrap();
        fs::create_dir(&graph.storage).unwrap();
        for name in ["HEAD", "config"] {
            fs::copy(external.join(name), graph.storage.join(name)).unwrap();
        }
        fs::create_dir(graph.storage.join("objects")).unwrap();
        fs::write(
            graph.storage.join("commondir"),
            external.to_str().unwrap().as_bytes(),
        )
        .unwrap();
    }

    fn loose_object(storage: &Path, oid: &str) -> std::path::PathBuf {
        storage.join("objects").join(&oid[..2]).join(&oid[2..])
    }

    #[test]
    fn identity_visibility_accepts_all_known_public_and_private_shapes() {
        for document in [
            br"{}".as_slice(),
            br#"{"visibility":"public"}"#,
            br#"{"visibility":{"type":"public"}}"#,
        ] {
            assert!(visibility_from_json(document).unwrap());
        }
        for document in [
            br#"{"visibility":"private"}"#.as_slice(),
            br#"{"visibility":{"type":"private"}}"#,
            br#"{"visibility":{"type":"private","allow":[]}}"#,
        ] {
            assert!(!visibility_from_json(document).unwrap());
        }
        assert_eq!(
            visibility_from_json(br#"{"visibility":{"type":"mystery"}}"#)
                .unwrap_err()
                .code(),
            ErrorCode::NotPublic
        );
    }

    #[test]
    fn selected_non_root_commit_verifies_below_a_later_creator_tip() {
        let graph = Graph::new("selected");
        assert_ne!(graph.initial, graph.identity);
        assert_ne!(graph.initial, graph.branch_tip);

        assert_eq!(verify_initial(&graph, &graph.initial), Ok(()));
        assert_eq!(verify_initial(&graph, &graph.branch_tip), Ok(()));
    }

    #[test]
    fn annotated_tag_is_never_a_verified_initial_commit() {
        let graph = Graph::new("tag");
        graph.storage_git(&[
            "tag",
            "-a",
            "initial",
            "-m",
            "immutable tag",
            &graph.initial,
        ]);
        let tag = graph.storage_git(&["rev-parse", "refs/tags/initial"]);
        assert_ne!(tag, graph.initial);

        assert_eq!(
            verify_initial(&graph, &tag),
            Err(ErrorCode::ContentUnavailable)
        );
    }

    #[test]
    fn missing_and_dangling_initial_commits_are_distinguished() {
        let graph = Graph::new("dangling");
        let tree = graph.storage_git(&["show", "-s", "--format=%T", &graph.initial]);
        let dangling = graph.storage_git(&["commit-tree", &tree, "-m", "dangling"]);

        assert_eq!(
            verify_initial(&graph, &"f".repeat(40)),
            Err(ErrorCode::ContentUnavailable)
        );
        assert_eq!(
            verify_initial(&graph, &dangling),
            Err(ErrorCode::TargetNotInBranch)
        );
    }

    #[test]
    fn only_the_recorded_creator_branch_can_contain_the_initial_commit() {
        let graph = Graph::new("identity-only");
        graph.delete_ref(&creator_ref("refs/heads/main"));
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::ContentUnavailable)
        );
        graph.update_ref(
            &format!("refs/namespaces/{OTHER}/refs/heads/main"),
            &graph.branch_tip,
        );
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::ContentUnavailable)
        );

        let graph = Graph::new("other-branch");
        graph.update_ref(&creator_ref("refs/heads/main"), &graph.identity);
        graph.update_ref(&creator_ref("refs/heads/other"), &graph.initial);
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::TargetNotInBranch)
        );
    }

    #[test]
    fn identity_root_must_bind_the_rid_and_precede_the_canonical_identity() {
        let graph = Graph::new("wrong-root");
        let wrong_root = graph.identity_revision(
            &document("{\"type\":\"public\"}")
                .replace("\"name\":\"fixture\"", "\"name\":\"another repository\""),
        );
        graph.update_ref(&creator_ref("refs/rad/root"), &wrong_root);
        graph.update_ref("refs/rad/id", &wrong_root);
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::IdentityMismatch)
        );

        let graph = Graph::new("unrooted-identity");
        let unrelated = graph.unrelated_commit();
        graph.update_ref("refs/rad/id", &unrelated);
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::IdentityMismatch)
        );
    }

    #[test]
    fn private_canonical_identity_is_not_public() {
        let allowed = format!("{{\"type\":\"private\",\"allow\":[\"did:key:{OTHER}\"]}}");
        for visibility in ["{\"type\":\"private\"}", allowed.as_str()] {
            let graph = Graph::new("private-revision");
            let revision = graph.identity_revision(&document(visibility));
            graph.update_ref("refs/rad/id", &revision);
            assert_eq!(
                verify_initial(&graph, &graph.initial),
                Err(ErrorCode::NotPublic),
                "{visibility}"
            );
        }
        let graph = Graph::with_document("private-root", &document("{\"type\":\"private\"}"));
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::NotPublic)
        );
    }

    #[test]
    fn identity_radicle_cannot_load_fails_native_inspection() {
        let graph = Graph::with_document("unloadable", "{\"visibility\":{\"type\":\"public\"}}");
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::IdentityInspectionFailed)
        );
    }

    #[test]
    fn redirected_storage_is_unsafe() {
        let graph = Graph::new("commondir");
        borrow_through_commondir(&graph);
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::UnsafeStorage)
        );

        let graph = Graph::new("graft");
        let unrelated = graph.unrelated_commit();
        fs::create_dir_all(graph.storage.join("info")).unwrap();
        fs::write(
            graph.storage.join("info/grafts"),
            format!("{} {unrelated}\n", graph.branch_tip),
        )
        .unwrap();
        assert_eq!(
            verify_initial(&graph, &unrelated),
            Err(ErrorCode::UnsafeStorage)
        );

        let graph = Graph::new("storage-parent-link");
        let external = graph.root.join("external-storage");
        fs::rename(graph.home.join("storage"), &external).unwrap();
        symlink(&external, graph.home.join("storage")).unwrap();
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::UnsafeStorage)
        );

        let graph = Graph::new("object-link");
        let external = graph.root.join("external-objects");
        fs::create_dir(&external).unwrap();
        // A loose-object fan-out name the fixture's own objects, whose IDs
        // vary with commit times, have not already taken.
        let fan_out = (0..=u8::MAX)
            .map(|byte| graph.storage.join(format!("objects/{byte:02x}")))
            .find(|path| !path.exists())
            .unwrap();
        symlink(&external, fan_out).unwrap();
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::UnsafeStorage)
        );
    }

    #[test]
    fn storage_refusal_code_does_not_depend_on_the_profile_path() {
        let graph = Graph::new("shallow-promisor-alternates");
        borrow_through_commondir(&graph);
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::UnsafeStorage)
        );
    }

    #[test]
    fn external_object_storage_is_unsupported() {
        type Setup = fn(&Graph);
        let cases: [(&str, Setup); 5] = [
            ("shallow", |graph| {
                fs::write(graph.storage.join("shallow"), &graph.initial).unwrap();
            }),
            ("promisor-pack", |graph| {
                fs::create_dir_all(graph.storage.join("objects/pack")).unwrap();
                fs::write(graph.storage.join("objects/pack/pack-x.promisor"), b"").unwrap();
            }),
            ("alternates", |graph| {
                fs::create_dir_all(graph.storage.join("objects/info")).unwrap();
                fs::write(
                    graph.storage.join("objects/info/alternates"),
                    b"/elsewhere/objects\n",
                )
                .unwrap();
            }),
            ("fifo-alternates", |graph| {
                fs::create_dir_all(graph.storage.join("objects/info")).unwrap();
                let status = Command::new("mkfifo")
                    .arg(graph.storage.join("objects/info/alternates"))
                    .status()
                    .unwrap();
                assert!(status.success());
            }),
            ("included-partial-clone", |graph| {
                let include = graph.root.join("included.config");
                fs::write(&include, "[extensions]\n\tpartialClone = origin\n").unwrap();
                let config = fs::read_to_string(graph.storage.join("config")).unwrap();
                fs::write(
                    graph.storage.join("config"),
                    format!("{config}[include]\n\tpath = {}\n", include.display()),
                )
                .unwrap();
            }),
        ];
        for (name, setup) in cases {
            let graph = Graph::new("external-objects");
            setup(&graph);
            let started = Instant::now();
            assert_eq!(
                verify_initial(&graph, &graph.initial),
                Err(ErrorCode::UnsupportedExternalObjects),
                "{name}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{name} blocked"
            );
        }
    }

    #[test]
    fn fsck_distinguishes_missing_from_invalid_content() {
        let graph = Graph::new("missing-blob");
        let blob = graph.storage_git(&["rev-parse", &format!("{}:target", graph.initial)]);
        fs::remove_file(loose_object(&graph.storage, &blob)).unwrap();
        assert_eq!(
            verify_initial(&graph, &graph.initial),
            Err(ErrorCode::ContentUnavailable)
        );

        let graph = Graph::new("duplicate-entries");
        let blob = git_input(
            &graph.storage,
            &["hash-object", "-w", "--stdin"],
            b"entry\n",
        );
        let mut entry = b"100644 entry\0".to_vec();
        entry.extend(hex_bytes(&blob));
        let tree = git_input(
            &graph.storage,
            &["hash-object", "-t", "tree", "--literally", "-w", "--stdin"],
            &[entry.as_slice(), entry.as_slice()].concat(),
        );
        let invalid = graph.storage_git(&[
            "commit-tree",
            &tree,
            "-p",
            &graph.branch_tip,
            "-m",
            "duplicate entries",
        ]);
        graph.update_ref(&creator_ref("refs/heads/main"), &invalid);
        assert_eq!(
            verify_initial(&graph, &invalid),
            Err(ErrorCode::ContentInvalid)
        );
    }

    #[test]
    fn derived_git_caches_leave_verification_unchanged() {
        let graph = Graph::new("commit-graph");
        graph.storage_git(&["commit-graph", "write", "--reachable"]);
        assert!(graph.storage.join("objects/info/commit-graph").is_file());
        assert_eq!(verify_initial(&graph, &graph.initial), Ok(()));
        fs::remove_file(graph.storage.join("objects/info/commit-graph")).unwrap();
        graph.storage_git(&["commit-graph", "write", "--reachable", "--split"]);
        assert!(graph.storage.join("objects/info/commit-graphs").is_dir());
        assert_eq!(verify_initial(&graph, &graph.initial), Ok(()));

        let graph = Graph::new("multi-pack-index");
        graph.storage_git(&["repack", "-ad"]);
        graph.storage_git(&["multi-pack-index", "write"]);
        assert!(
            graph
                .storage
                .join("objects/pack/multi-pack-index")
                .is_file()
        );
        assert_eq!(verify_initial(&graph, &graph.initial), Ok(()));
        // Incremental multi-pack-indexes need a newer Git than some supported
        // platforms ship (Debian 12 has 2.39); where the host Git cannot write
        // one, no local writer can create that cache, so there is nothing more
        // to verify.
        if !git_writes_incremental_multi_pack_indexes() {
            return;
        }
        let extra = push_packed_commit(&graph);
        graph.storage_git(&["multi-pack-index", "write", "--incremental"]);
        assert!(
            graph
                .storage
                .join("objects/pack/multi-pack-index.d")
                .is_dir()
        );
        assert_eq!(verify_initial(&graph, &extra), Ok(()));
    }

    fn git_writes_incremental_multi_pack_indexes() -> bool {
        let usage = std::process::Command::new("git")
            .args(["multi-pack-index", "write", "-h"])
            .output()
            .expect("run git multi-pack-index usage");
        String::from_utf8_lossy(&usage.stdout).contains("--incremental")
            || String::from_utf8_lossy(&usage.stderr).contains("--incremental")
    }

    /// Rewrite the commit-graph so that `child` records `parent` as its first
    /// parent, then refresh the trailing checksum so the file stays well formed.
    fn forge_commit_graph_parent(storage: &Path, child: &str, parent: &str) {
        let cache = storage.join("objects/info/commit-graph");
        let mut data = fs::read(&cache).unwrap();
        let chunk = |id: [u8; 4]| chunk_offset(&data, 8, usize::from(data[6]), id);
        let (fanout, lookup, commits) = (chunk(*b"OIDF"), chunk(*b"OIDL"), chunk(*b"CDAT"));
        let count = usize::try_from(u32::from_be_bytes(
            data[fanout + 1020..fanout + 1024].try_into().unwrap(),
        ))
        .unwrap();
        let position = |oid: &str| {
            (0..count)
                .find(|index| data[lookup + index * 20..lookup + index * 20 + 20] == hex_bytes(oid))
                .unwrap()
        };
        let (child, parent) = (position(child), position(parent));
        let slot = commits + child * 36 + 20;
        data[slot..slot + 4].copy_from_slice(&u32::try_from(parent).unwrap().to_be_bytes());
        refresh_checksum(&mut data);
        let mut permissions = fs::metadata(&cache).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o644);
        fs::set_permissions(&cache, permissions).unwrap();
        fs::write(&cache, data).unwrap();
    }

    #[test]
    fn forged_commit_graph_parent_cannot_establish_target_ancestry() {
        let graph = Graph::new("forged-ancestry");
        let unrelated = graph.unrelated_commit();
        graph.storage_git(&["update-ref", "refs/temporary/keep", &unrelated]);
        graph.storage_git(&["commit-graph", "write", "--reachable"]);
        graph.delete_ref("refs/temporary/keep");
        forge_commit_graph_parent(&graph.storage, &graph.branch_tip, &unrelated);
        assert_eq!(
            verify_initial(&graph, &unrelated),
            Err(ErrorCode::TargetNotInBranch)
        );
    }

    /// Push a new creator tip into storage as its own pack and return it.
    fn push_packed_commit(graph: &Graph) -> String {
        graph.storage_git(&["config", "receive.unpackLimit", "0"]);
        fs::write(graph.work.join("extra"), "extra\n").unwrap();
        git(&graph.work, &["add", "extra"]);
        git(&graph.work, &["commit", "-qm", "extra"]);
        let extra = git(&graph.work, &["rev-parse", "HEAD"]);
        graph.push("HEAD:refs/temporary/extra");
        graph.update_ref(&creator_ref("refs/heads/main"), &extra);
        extra
    }

    /// Offset of chunk `id` in a Git chunk-format file whose chunk table
    /// starts at `table` and holds `count` entries.
    fn chunk_offset(data: &[u8], table: usize, count: usize, id: [u8; 4]) -> usize {
        (0..count)
            .map(|index| table + index * 12)
            .find(|entry| data[*entry..*entry + 4] == id)
            .map(|entry| {
                let offset: [u8; 8] = data[entry + 4..entry + 12].try_into().unwrap();
                usize::try_from(u64::from_be_bytes(offset)).unwrap()
            })
            .unwrap()
    }

    /// Replace the trailing SHA-1 of a Git chunk-format file.
    fn refresh_checksum(data: &mut [u8]) {
        let body = data.len() - 20;
        let mut sha1sum = Command::new("sha1sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        sha1sum
            .stdin
            .take()
            .unwrap()
            .write_all(&data[..body])
            .unwrap();
        let digest = sha1sum.wait_with_output().unwrap();
        let hex = String::from_utf8(digest.stdout).unwrap();
        data[body..].copy_from_slice(&hex_bytes(&hex[..40]));
    }

    #[test]
    fn multi_pack_index_cannot_lend_objects_from_outside_rid_storage() {
        let graph = Graph::new("external-midx");
        graph.storage_git(&["repack", "-ad"]);
        let pack_directory = graph.storage.join("objects/pack");
        let pack_base = |directory: &Path| {
            fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|extension| extension == "idx"))
                .map(|path| path.file_stem().unwrap().to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let original = pack_base(&pack_directory).remove(0);
        let extra = push_packed_commit(&graph);
        graph.storage_git(&["multi-pack-index", "write"]);
        let midx = pack_directory.join("multi-pack-index");
        let mut data = fs::read(&midx).unwrap();
        let names = chunk_offset(&data, 12, usize::from(data[6]), *b"PNAM");
        let first = data[names..]
            .split(|byte| *byte == 0)
            .next()
            .map(|name| String::from_utf8(name.to_vec()).unwrap())
            .unwrap();
        let external_base = first.trim_end_matches(".idx").to_owned();
        let initial = if external_base == original {
            graph.initial.clone()
        } else {
            extra.clone()
        };

        let outside = graph.home.join("external");
        fs::create_dir(&outside).unwrap();
        for suffix in ["idx", "pack", "rev"] {
            let source = pack_directory.join(format!("{external_base}.{suffix}"));
            if source.exists() {
                fs::rename(&source, outside.join(format!("{external_base}.{suffix}"))).unwrap();
            }
        }
        // Keep chunk offsets four-byte aligned; repeated separators still
        // resolve outside the RID directory.
        let prefix = b"../../../../external////";
        data.splice(names..names, prefix.iter().copied());
        for index in 0..=usize::from(data[6]) {
            let entry = 12 + index * 12 + 4;
            let offset = u64::from_be_bytes(data[entry..entry + 8].try_into().unwrap());
            if usize::try_from(offset).unwrap() > names {
                data[entry..entry + 8].copy_from_slice(&(offset + 24).to_be_bytes());
            }
        }
        refresh_checksum(&mut data);
        fs::write(&midx, data).unwrap();
        assert!(!pack_base(&pack_directory).contains(&external_base));
        assert_eq!(graph.storage_git(&["cat-file", "-t", &initial]), "commit");

        assert_eq!(
            verify_initial(&graph, &initial),
            Err(ErrorCode::ContentUnavailable)
        );
    }

    #[test]
    fn profile_alias_keeps_ordinary_storage_usable() {
        let graph = Graph::new("alias");
        let alias = graph.root.join("profile-alias");
        symlink(&graph.home, &alias).unwrap();
        let profile = Profile::open(&alias, "rad").unwrap();

        assert_eq!(
            verify_with(&profile, &graph, &graph.target(&graph.initial)),
            Ok(())
        );
    }

    #[test]
    fn exhausted_budget_is_a_timeout_and_cancellation_is_an_interruption() {
        let graph = Graph::new("budget");
        let target = graph.target(&graph.initial);
        let expired = verify(
            &graph.profile(),
            &graph.rid,
            &target,
            Instant::now(),
            &CancellationToken::new(),
        );
        assert_eq!(expired.unwrap_err().code(), ErrorCode::Timeout);

        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let cancelled = verify(
            &graph.profile(),
            &graph.rid,
            &target,
            Instant::now() + Duration::from_secs(30),
            &cancellation,
        );
        assert_eq!(cancelled.unwrap_err().code(), ErrorCode::Interrupted);
    }
}
