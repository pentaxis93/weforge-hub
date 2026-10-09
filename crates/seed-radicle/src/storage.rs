use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use radicle::storage::git::Repository;

use crate::{Error, Rid};

fn read_error(context: &'static str, error: impl std::fmt::Display) -> Error {
    Error::Read {
        context,
        detail: error.to_string(),
    }
}

fn repository_path(home: &Path, rid: &Rid) -> PathBuf {
    home.join("storage").join(rid.canonical())
}

fn reject_symlinks(repository: &Path) -> Result<(), Error> {
    let mut pending = vec![repository.to_owned()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| read_error("repository metadata", error))?;
        if metadata.file_type().is_symlink() {
            return Err(Error::UnsafeStorage(format!(
                "repository contains symlink {}",
                path.display()
            )));
        }
        if metadata.is_dir() {
            for entry in
                fs::read_dir(&path).map_err(|error| read_error("repository directory", error))?
            {
                pending.push(
                    entry
                        .map_err(|error| read_error("repository directory entry", error))?
                        .path(),
                );
            }
        }
    }
    Ok(())
}

fn exists_without_following(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(read_error("repository metadata", error)),
    }
}

fn reject_incomplete_storage(repository: &Path) -> Result<(), Error> {
    for marker in ["commondir", "info/grafts"] {
        if exists_without_following(&repository.join(marker))? {
            return Err(Error::UnsafeStorage(format!(
                "repository contains unsupported {marker}"
            )));
        }
    }
    if exists_without_following(&repository.join("shallow"))? {
        return Err(Error::ExternalObjects("repository is shallow".to_owned()));
    }

    let alternates = repository.join("objects/info/alternates");
    if exists_without_following(&alternates)? {
        let metadata = fs::metadata(&alternates)
            .map_err(|error| read_error("object alternates metadata", error))?;
        if !metadata.is_file() {
            return Err(Error::ExternalObjects(
                "repository has non-regular object alternates metadata".to_owned(),
            ));
        }
        let contents = fs::read(&alternates)
            .map_err(|error| read_error("object alternates metadata", error))?;
        if contents.iter().any(|byte| !byte.is_ascii_whitespace()) {
            return Err(Error::ExternalObjects(
                "repository uses object alternates".to_owned(),
            ));
        }
    }

    let pack = repository.join("objects/pack");
    if let Ok(entries) = fs::read_dir(pack) {
        for entry in entries {
            let path = entry
                .map_err(|error| read_error("object pack directory", error))?
                .path();
            if path
                .extension()
                .is_some_and(|extension| extension == "promisor")
            {
                return Err(Error::ExternalObjects(
                    "repository contains promisor object storage".to_owned(),
                ));
            }
        }
    }

    let config_path = repository.join("config");
    let config = git2::Config::open(&config_path)
        .map_err(|error| read_error("repository configuration", error))?;
    let mut entries = config
        .entries(None)
        .map_err(|error| read_error("repository configuration", error))?;
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(|error| read_error("repository configuration", error))?;
        let name = entry
            .name()
            .map_err(|error| read_error("repository configuration name", error))?
            .to_ascii_lowercase();
        if name == "extensions.partialclone" || name.ends_with(".promisor") {
            return Err(Error::ExternalObjects(
                "repository has promisor configuration".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn checked_repository(home: &Path, rid: &Rid) -> Result<Repository, Error> {
    let storage_parent = home.join("storage");
    let parent_metadata = fs::symlink_metadata(&storage_parent)
        .map_err(|error| read_error("storage parent", error))?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(Error::UnsafeStorage(
            "storage parent is redirected or is not a directory".to_owned(),
        ));
    }

    let repository = repository_path(home, rid);
    reject_symlinks(&repository)?;
    let objects = repository.join("objects");
    if !fs::metadata(&objects).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(Error::Read {
            context: "repository objects",
            detail: "object directory is unavailable".to_owned(),
        });
    }
    reject_incomplete_storage(&repository)?;

    let resolved =
        fs::canonicalize(&repository).map_err(|error| read_error("repository path", error))?;
    let expected = fs::canonicalize(&storage_parent)
        .map_err(|error| read_error("storage parent", error))?
        .join(rid.canonical());
    if resolved != expected {
        return Err(Error::UnsafeStorage(
            "repository resolves outside RID-local storage".to_owned(),
        ));
    }

    let opened = Repository::open(&repository, *rid)
        .map_err(|error| read_error("Radicle repository", error))?;
    let git_dir = fs::canonicalize(opened.backend.path())
        .map_err(|error| read_error("repository Git directory", error))?;
    let common_dir = fs::canonicalize(opened.backend.commondir())
        .map_err(|error| read_error("repository common directory", error))?;
    if git_dir != resolved || common_dir != resolved || opened.backend.workdir().is_some() {
        return Err(Error::UnsafeStorage(
            "Git repository paths resolve outside RID-local storage".to_owned(),
        ));
    }
    Ok(opened)
}

pub(crate) fn delete_storage(home: &Path, rid: &Rid) -> Result<bool, Error> {
    delete_storage_with(home, rid, |path| fs::remove_dir_all(path))
}

fn delete_storage_with(
    home: &Path,
    rid: &Rid,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<bool, Error> {
    let storage_parent = home.join("storage");
    let parent_before = fs::symlink_metadata(&storage_parent)
        .map_err(|error| read_error("storage parent", error))?;
    if parent_before.file_type().is_symlink() || !parent_before.is_dir() {
        return Err(Error::UnsafeStorage(
            "storage parent is redirected or is not a directory".to_owned(),
        ));
    }

    let repository = repository_path(home, rid);
    match fs::symlink_metadata(&repository) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(Error::UnsafeStorage(
                "RID storage is redirected or is not a directory".to_owned(),
            ));
        }
        Ok(_) => remove(&repository).map_err(|error| read_error("RID storage deletion", error))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(read_error("RID storage", error)),
    }

    let parent_after = fs::symlink_metadata(&storage_parent)
        .map_err(|error| read_error("storage parent after deletion", error))?;
    if parent_after.file_type().is_symlink()
        || !parent_after.is_dir()
        || (parent_before.dev(), parent_before.ino()) != (parent_after.dev(), parent_after.ino())
    {
        return Err(Error::UnsafeStorage(
            "storage parent changed during deletion".to_owned(),
        ));
    }
    Ok(!exists_without_following(&repository)?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    use test_fixture::{TempDir, git, identity_storage};

    use crate::{Error, Rid};

    use super::{checked_repository, delete_storage, delete_storage_with};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";

    fn layout(name: &str) -> (PathBuf, Rid, PathBuf) {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!(
            "seed-storage-{name}-{}-{serial}",
            std::process::id()
        ));
        let rid = Rid::from_str(RID).unwrap();
        let repository = home.join("storage").join(rid.canonical());
        fs::create_dir_all(&repository).unwrap();
        (home, rid, repository)
    }

    fn bare(repository: &Path) {
        fs::remove_dir(repository).unwrap();
        git2::Repository::init_bare(repository).unwrap();
    }

    fn unsafe_error(result: Result<radicle::storage::git::Repository, Error>) -> Error {
        match result {
            Ok(_) => panic!("unsafe repository was accepted"),
            Err(error) => error,
        }
    }

    #[test]
    fn checked_repository_accepts_rid_local_bare_storage() {
        let (home, rid, repository) = layout("valid");
        bare(&repository);

        let opened = checked_repository(&home, &rid).unwrap();

        assert_eq!(opened.id, rid);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_rejects_every_redirect_and_incomplete_marker() {
        for marker in [
            "commondir",
            "info/grafts",
            "shallow",
            "objects/info/alternates",
            "objects/pack/repository.promisor",
        ] {
            let (home, rid, repository) = layout("marker");
            bare(&repository);
            let path = repository.join(marker);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"outside\n").unwrap();

            let error = unsafe_error(checked_repository(&home, &rid));

            if matches!(marker, "commondir" | "info/grafts") {
                assert!(
                    matches!(error, Error::UnsafeStorage(_)),
                    "marker {marker} produced {error:?}"
                );
            } else {
                assert!(
                    matches!(error, Error::ExternalObjects(_)),
                    "marker {marker} produced {error:?}"
                );
            }
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn checked_repository_rejects_nested_symlink_before_opening() {
        let (home, rid, repository) = layout("symlink");
        bare(&repository);
        let outside = home.join("outside");
        fs::write(&outside, b"external").unwrap();
        symlink(&outside, repository.join("objects").join("redirect")).unwrap();

        let error = unsafe_error(checked_repository(&home, &rid));

        assert!(matches!(error, Error::UnsafeStorage(_)));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_rejects_promisor_configuration() {
        let (home, rid, repository) = layout("promisor-config");
        bare(&repository);
        fs::write(
            repository.join("config"),
            "[core]\n\tbare = true\n[remote \"origin\"]\n\tpromisor = true\n",
        )
        .unwrap();

        let error = unsafe_error(checked_repository(&home, &rid));

        assert!(matches!(error, Error::ExternalObjects(_)), "{error:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_rejects_included_promisor_configuration() {
        let (home, rid, repository) = layout("promisor-include");
        bare(&repository);
        let included = home.join("included.config");
        fs::write(&included, "[remote \"origin\"]\n\tpromisor = true\n").unwrap();
        fs::write(
            repository.join("config"),
            format!(
                "[core]\n\tbare = true\n[include]\n\tpath = {}\n",
                included.display()
            ),
        )
        .unwrap();

        let error = unsafe_error(checked_repository(&home, &rid));

        assert!(matches!(error, Error::ExternalObjects(_)), "{error:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_rejects_partial_clone_configuration() {
        let (home, rid, repository) = layout("partial-clone");
        bare(&repository);
        fs::write(
            repository.join("config"),
            "[core]\n\tbare = true\n[extensions]\n\tpartialClone = origin\n",
        )
        .unwrap();

        let error = unsafe_error(checked_repository(&home, &rid));

        assert!(matches!(error, Error::ExternalObjects(_)), "{error:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_rejects_alternates_that_are_not_a_regular_file() {
        let (home, rid, repository) = layout("fifo-alternates");
        bare(&repository);
        fs::create_dir_all(repository.join("objects/info")).unwrap();
        let made = Command::new("mkfifo")
            .arg(repository.join("objects/info/alternates"))
            .status()
            .unwrap();
        assert!(made.success());

        let error = unsafe_error(checked_repository(&home, &rid));

        assert!(matches!(error, Error::ExternalObjects(_)), "{error:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_rejects_a_redirected_storage_parent() {
        let (home, rid, repository) = layout("parent-link");
        bare(&repository);
        let external = home.join("external-storage");
        fs::rename(home.join("storage"), &external).unwrap();
        symlink(&external, home.join("storage")).unwrap();

        let error = unsafe_error(checked_repository(&home, &rid));

        assert!(matches!(error, Error::UnsafeStorage(_)), "{error:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn checked_repository_accepts_a_profile_reached_through_a_symlink() {
        let (home, rid, repository) = layout("alias");
        bare(&repository);
        let alias = home.with_extension("alias");
        symlink(&home, &alias).unwrap();

        checked_repository(&alias, &rid).unwrap();

        fs::remove_file(alias).unwrap();
        fs::remove_dir_all(home).unwrap();
    }

    /// Git's own maintenance writes these caches into storage. They are not
    /// redirects, so they must leave the repository usable.
    #[test]
    fn checked_repository_accepts_commit_graphs_and_multi_pack_indexes() {
        let root = TempDir::new();
        let home = root.0.join("home");
        fs::create_dir_all(home.join("storage")).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        identity_storage(&root.0, &home, RID, &[NID]);
        let repository = home.join("storage").join(rid.canonical());

        git(&repository, &["commit-graph", "write", "--reachable"]);
        assert!(repository.join("objects/info/commit-graph").is_file());
        checked_repository(&home, &rid).unwrap();

        fs::remove_file(repository.join("objects/info/commit-graph")).unwrap();
        git(
            &repository,
            &["commit-graph", "write", "--reachable", "--split"],
        );
        assert!(repository.join("objects/info/commit-graphs").is_dir());
        checked_repository(&home, &rid).unwrap();

        git(&repository, &["repack", "-ad"]);
        git(&repository, &["multi-pack-index", "write"]);
        assert!(repository.join("objects/pack/multi-pack-index").is_file());
        checked_repository(&home, &rid).unwrap();
    }

    #[test]
    fn delete_storage_refuses_redirects_and_non_directories() {
        let (home, rid, repository) = layout("delete");
        fs::remove_dir(&repository).unwrap();
        fs::write(&repository, b"not a directory").unwrap();
        assert!(matches!(
            delete_storage(&home, &rid),
            Err(Error::UnsafeStorage(_))
        ));
        fs::remove_file(&repository).unwrap();
        let outside = home.join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &repository).unwrap();
        assert!(matches!(
            delete_storage(&home, &rid),
            Err(Error::UnsafeStorage(_))
        ));
        assert!(outside.is_dir());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn delete_storage_refuses_a_storage_parent_replaced_during_deletion() {
        let (home, rid, repository) = layout("delete-replaced");
        fs::write(repository.join("content"), b"content").unwrap();
        let storage = home.join("storage");

        let result = delete_storage_with(&home, &rid, |path| {
            fs::remove_dir_all(path)?;
            fs::rename(&storage, home.join("old-storage"))?;
            fs::create_dir(&storage)
        });

        assert!(matches!(result, Err(Error::UnsafeStorage(_))), "{result:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn delete_storage_removes_only_the_literal_rid_child() {
        let (home, rid, repository) = layout("delete-success");
        fs::write(repository.join("content"), b"content").unwrap();
        let sibling = home.join("storage").join("keep");
        fs::create_dir(&sibling).unwrap();

        assert!(delete_storage(&home, &rid).unwrap());
        assert!(!repository.exists());
        assert!(sibling.is_dir());
        fs::remove_dir_all(home).unwrap();
    }
}
