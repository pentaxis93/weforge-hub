//! One repository in a profile's storage, read through the questions the
//! registry's status predicate asks. The Git handle stays private, so a
//! caller depends on neither `git2` nor the layout of Radicle's storage.

use std::path::Path;

use radicle::storage::ReadRepository as _;
use thiserror::Error;

use crate::{CanonicalIdentity, Oid};

/// Why a read of a [`Repository`] failed.
#[derive(Debug, Error)]
pub enum ReadError {
    /// A ref, commit, tree or blob the read needs is not in the repository.
    #[error("{0} is unavailable")]
    Missing(String),
    /// Git could not answer the question.
    #[error("Git could not answer: {0}")]
    Git(String),
    /// The identity document is present but Radicle cannot load it.
    #[error("cannot read the identity document: {0}")]
    Identity(String),
}

/// A repository whose storage layout was checked when it was opened; see
/// [`Profile::repository`](crate::Profile::repository).
pub struct Repository(radicle::storage::git::Repository);

impl Repository {
    pub(crate) fn new(checked: radicle::storage::git::Repository) -> Self {
        Self(checked)
    }

    /// The commit `reference` names directly. A ref that names an annotated
    /// tag is not peeled to the commit the tag points at.
    ///
    /// # Errors
    ///
    /// Returns [`ReadError::Missing`] when the ref is absent or names
    /// anything but a commit.
    pub fn commit(&self, reference: &str) -> Result<Oid, ReadError> {
        let missing = || ReadError::Missing(format!("a commit at {reference}"));
        let oid = self
            .0
            .backend
            .refname_to_id(reference)
            .map_err(|_| missing())?;
        self.0.backend.find_commit(oid).map_err(|_| missing())?;
        Ok(oid.into())
    }

    /// Whether `oid` is a commit whose tree can be read.
    #[must_use]
    pub fn has_commit(&self, oid: Oid) -> bool {
        self.0
            .backend
            .find_commit(oid.into())
            .is_ok_and(|commit| commit.tree().is_ok())
    }

    /// Whether `commit` is `tip` or an ancestor of it.
    ///
    /// # Errors
    ///
    /// Returns [`ReadError::Git`] when Git cannot walk the history between
    /// them.
    pub fn contains(&self, tip: Oid, commit: Oid) -> Result<bool, ReadError> {
        if tip == commit {
            return Ok(true);
        }
        self.0
            .backend
            .graph_descendant_of(tip.into(), commit.into())
            .map_err(|error| ReadError::Git(error.message().to_owned()))
    }

    /// The object ID of the identity document, `embeds/radicle.json`, that
    /// `commit` records.
    ///
    /// # Errors
    ///
    /// Returns [`ReadError::Missing`] when the commit, its tree or the
    /// document is absent, or the path is not a blob.
    pub fn identity_blob(&self, commit: Oid) -> Result<Oid, ReadError> {
        let missing = |what: &str| ReadError::Missing(format!("{what} of commit {commit}"));
        let tree = self
            .0
            .backend
            .find_commit(commit.into())
            .map_err(|_| missing("the identity commit"))?
            .tree()
            .map_err(|_| missing("the identity tree"))?;
        let entry = tree
            .get_path(Path::new("embeds/radicle.json"))
            .map_err(|_| missing("the identity document"))?;
        let blob = self
            .0
            .backend
            .find_blob(entry.id())
            .map_err(|_| missing("the identity document"))?;
        Ok(blob.id().into())
    }

    /// The identity that `commit` records, as Radicle loads it.
    ///
    /// # Errors
    ///
    /// Returns [`ReadError::Missing`] when the commit holds no identity
    /// document, and [`ReadError::Identity`] when Radicle cannot load the one
    /// it holds.
    pub fn identity(&self, commit: Oid) -> Result<CanonicalIdentity, ReadError> {
        self.identity_blob(commit)?;
        let document = self
            .0
            .identity_doc_at(commit)
            .map_err(|error| ReadError::Identity(error.to_string()))?;
        Ok(CanonicalIdentity::of(&document))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;

    use test_fixture::{TempDir, git, identity_storage};

    use super::{ReadError, Repository};
    use crate::{Nid, Oid, Profile, Rid, Visibility};

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const DELEGATE: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";

    /// A profile holding one repository: an identity commit at `refs/rad/id`
    /// and a later commit at `refs/heads/next`.
    struct Site {
        _root: TempDir,
        storage: PathBuf,
        identity: Oid,
        next: Oid,
        repository: Repository,
    }

    impl Site {
        fn new() -> Self {
            let root = TempDir::new();
            let home = root.0.join("home");
            fs::create_dir_all(home.join("storage")).unwrap();
            let identity = identity_storage(&root.0, &home, RID, &[DELEGATE]);
            let storage = home.join("storage").join(RID.trim_start_matches("rad:"));
            let next = git(
                &storage,
                &[
                    "commit-tree",
                    &format!("{identity}^{{tree}}"),
                    "-p",
                    &identity,
                    "-m",
                    "next",
                ],
            );
            git(&storage, &["update-ref", "refs/heads/next", &next]);
            let repository = Profile::open(&home, "/dev/null")
                .unwrap()
                .repository(&Rid::from_str(RID).unwrap())
                .unwrap();
            Self {
                _root: root,
                storage,
                identity: Oid::from_str(&identity).unwrap(),
                next: Oid::from_str(&next).unwrap(),
                repository,
            }
        }

        /// Write `contents` as an object of `kind` and return its ID.
        fn object(&self, kind: &str, contents: &str) -> Oid {
            let file = self.storage.join("object-input");
            fs::write(&file, contents).unwrap();
            let oid = git(
                &self.storage,
                &["hash-object", "-w", "-t", kind, file.to_str().unwrap()],
            );
            Oid::from_str(&oid).unwrap()
        }

        /// A commit whose tree holds `document` at `embeds/radicle.json`.
        fn identity_commit(&self, document: &str) -> Oid {
            let blob = self.object("blob", document);
            let embeds = git_input(
                &self.storage,
                &format!("100644 blob {blob}\tradicle.json\n"),
            );
            let tree = git_input(&self.storage, &format!("040000 tree {embeds}\tembeds\n"));
            let commit = git(&self.storage, &["commit-tree", &tree, "-m", "identity"]);
            Oid::from_str(&commit).unwrap()
        }
    }

    /// Build a tree from `mktree` input and return its ID.
    fn git_input(storage: &std::path::Path, entries: &str) -> String {
        let file = storage.join("mktree-input");
        fs::write(&file, entries).unwrap();
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg("git -C \"$0\" mktree < \"$1\"")
            .arg(storage)
            .arg(&file)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn commit_is_the_commit_a_ref_names_and_never_a_peeled_tag() {
        let site = Site::new();
        git(
            &site.storage,
            &["tag", "-a", "v1", "-m", "tag", &site.next.to_string()],
        );
        let blob = site.object("blob", "not a commit\n");
        git(
            &site.storage,
            &["update-ref", "refs/rad/blob", &blob.to_string()],
        );

        assert_eq!(
            site.repository.commit("refs/rad/id").unwrap(),
            site.identity
        );
        assert_eq!(
            site.repository.commit("refs/heads/next").unwrap(),
            site.next
        );
        for reference in [
            "refs/tags/v1",
            "refs/rad/blob",
            "refs/heads/absent",
            "not a ref",
        ] {
            assert!(
                matches!(
                    site.repository.commit(reference),
                    Err(ReadError::Missing(_))
                ),
                "{reference}"
            );
        }
    }

    #[test]
    fn has_commit_needs_a_commit_with_a_readable_tree() {
        let site = Site::new();
        let blob = site.object("blob", "not a commit\n");
        let absent_tree = "1".repeat(40);
        let treeless = site.object(
            "commit",
            &format!(
                "tree {absent_tree}\nauthor A <a@example.com> 0 +0000\ncommitter A <a@example.com> 0 +0000\n\ntreeless\n"
            ),
        );

        assert!(site.repository.has_commit(site.identity));
        assert!(site.repository.has_commit(site.next));
        assert!(!site.repository.has_commit(blob));
        assert!(!site.repository.has_commit(treeless));
        assert!(
            !site
                .repository
                .has_commit(Oid::from_str(&"f".repeat(40)).unwrap())
        );
    }

    #[test]
    fn contains_is_true_for_the_tip_and_its_ancestors_only() {
        let site = Site::new();
        let unrelated = site.identity_commit("{}");
        let absent = Oid::from_str(&"f".repeat(40)).unwrap();

        assert!(site.repository.contains(site.next, site.next).unwrap());
        assert!(site.repository.contains(site.next, site.identity).unwrap());
        assert!(!site.repository.contains(site.identity, site.next).unwrap());
        assert!(!site.repository.contains(site.next, unrelated).unwrap());
        assert!(matches!(
            site.repository.contains(site.next, absent),
            Err(ReadError::Git(_))
        ));
    }

    #[test]
    fn identity_blob_is_the_document_a_commit_records() {
        let site = Site::new();
        let expected = git(
            &site.storage,
            &[
                "rev-parse",
                &format!("{}:embeds/radicle.json", site.identity),
            ],
        );
        let empty_tree = git_input(&site.storage, "");
        let bare = git(&site.storage, &["commit-tree", &empty_tree, "-m", "bare"]);

        assert_eq!(
            site.repository
                .identity_blob(site.identity)
                .unwrap()
                .to_string(),
            expected
        );
        for commit in [bare, "f".repeat(40)] {
            assert!(
                matches!(
                    site.repository
                        .identity_blob(Oid::from_str(&commit).unwrap()),
                    Err(ReadError::Missing(_))
                ),
                "{commit}"
            );
        }
    }

    #[test]
    fn identity_is_the_document_radicle_loads_at_a_commit() {
        let site = Site::new();
        let delegate = Nid::from_str(DELEGATE).unwrap();
        let document = |visibility: &str| {
            format!(
                "{{\"delegates\":[\"did:key:{DELEGATE}\"],\"payload\":{{\"xyz.radicle.project\":{{\"defaultBranch\":\"main\",\"description\":\"\",\"name\":\"cli\"}}}},\"threshold\":1,\"visibility\":{visibility}}}"
            )
        };

        let public = site.repository.identity(site.identity).unwrap();
        assert_eq!(public.delegates, [delegate]);
        assert_eq!(public.visibility, Visibility::Public);
        assert_eq!(site.repository.identity(site.next).unwrap(), public);

        let private = site.identity_commit(&document("{\"type\":\"private\"}"));
        assert!(matches!(
            site.repository.identity(private).unwrap().visibility,
            Visibility::Private { .. }
        ));

        for unloadable in [
            document("{\"type\":\"mystery\"}"),
            document("\"private\""),
            "{}".to_owned(),
            "not JSON".to_owned(),
        ] {
            let commit = site.identity_commit(&unloadable);
            assert!(
                matches!(
                    site.repository.identity(commit),
                    Err(ReadError::Identity(_))
                ),
                "{unloadable}"
            );
        }
        let empty_tree = git_input(&site.storage, "");
        let bare = git(&site.storage, &["commit-tree", &empty_tree, "-m", "bare"]);
        assert!(matches!(
            site.repository.identity(Oid::from_str(&bare).unwrap()),
            Err(ReadError::Missing(_))
        ));
    }
}
