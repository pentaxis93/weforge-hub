//! What one repository holds: the keys that signed into it, and how many
//! releases, patches, issues and commits it has.

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr as _;
use std::time::Instant;

use radicle::cob::cache::{COBS_DB_FILE, StoreReader};
use radicle::cob::issue::cache::Issues as _;
use radicle::cob::object::Storage as _;
use radicle::cob::patch::cache::Patches as _;
use radicle::cob::store::access::ReadOnly;
use radicle::cob::{TypeName, issue, patch};
use radicle::storage::ReadRepository as _;
use radicle::storage::git::Repository;

use crate::{CancellationToken, Error, Nid, process};

/// The COB type of a release record, as `radicle-artifact` 0.18 names it.
const RELEASE_TYPE: &str = "dev.radicle.artifact";

/// What one repository holds, as the profile's storage and COB cache record it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    /// Keys whose namespace carries signed references (`refs/rad/sigrefs`).
    pub signers: BTreeSet<Nid>,
    /// Release records, each counted once whichever namespaces hold it.
    pub releases: usize,
    /// Patches in any state, from the COB cache.
    pub patches: usize,
    /// Issues in any state, from the COB cache.
    pub issues: usize,
    /// Commits reachable from the canonical default branch head.
    pub commits: usize,
}

fn read_error(context: &'static str, error: impl std::fmt::Display) -> Error {
    Error::Read {
        context,
        detail: error.to_string(),
    }
}

/// Read `repository`, already checked as RID-local storage in `home`.
pub(crate) fn read(
    home: &Path,
    repository: &Repository,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<Contents, Error> {
    let signers = repository
        .remote_ids()
        .map_err(|error| read_error("signed namespaces", error))?
        .collect::<Result<BTreeSet<Nid>, _>>()
        .map_err(|error| read_error("signed namespace", error))?;
    let release_type =
        TypeName::from_str(RELEASE_TYPE).map_err(|error| read_error("release type", error))?;
    let releases = repository
        .types(&release_type)
        .map_err(|error| read_error("release records", error))?
        .len();

    let cache_path = home.join("cobs").join(COBS_DB_FILE);
    if !cache_path.is_file() {
        return Err(Error::Read {
            context: "COB cache",
            detail: format!("{} does not exist", cache_path.display()),
        });
    }
    let cache = StoreReader::reader(&cache_path).map_err(|error| read_error("COB cache", error))?;
    cache
        .check_version()
        .map_err(|error| read_error("COB cache", error))?;
    let issues = issue::Cache::reader(
        issue::Issues::open(repository, ReadOnly).map_err(|error| read_error("issues", error))?,
        cache.clone(),
    )
    .counts()
    .map_err(|error| read_error("issue counts", error))?
    .total();
    let patches = patch::Cache::reader(
        patch::Patches::open(repository, ReadOnly).map_err(|error| read_error("patches", error))?,
        cache,
    )
    .counts()
    .map_err(|error| read_error("patch counts", error))?
    .total();

    let (_, head) = repository
        .head()
        .map_err(|error| read_error("canonical default branch", error))?;
    let commits = process::run_count(
        Path::new("git"),
        home,
        repository.backend.path(),
        &head.to_string(),
        deadline,
        cancellation,
    )?;
    Ok(Contents {
        signers,
        releases,
        patches,
        issues,
        commits,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;
    use std::time::{Duration, Instant};

    use radicle::cob::cache::{COBS_DB_FILE, StoreWriter};
    use weforge_test_fixture::{TempDir, git, identity_storage};

    use crate::{CancellationToken, Contents, Error, Nid, Profile, Rid};

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const SIGNER: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
    const SILENT: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
    const CONTRIBUTOR: &str = "z6MkfKmZsh7SJBJhksyYKVpRa9gXvK8UJxAS9KTJx11yZ6x5";
    const FIRST_RELEASE: &str = "1111111111111111111111111111111111111111";
    const SECOND_RELEASE: &str = "2222222222222222222222222222222222222222";

    /// One repository whose identity names `SIGNER` and `SILENT` as
    /// delegates, with signed references from `SIGNER` and `CONTRIBUTOR`
    /// only, and a migrated, empty COB cache.
    struct Site {
        _root: TempDir,
        home: PathBuf,
        storage: PathBuf,
        commit: String,
    }

    impl Site {
        fn new() -> Self {
            let root = TempDir::new();
            let home = root.0.join("home");
            fs::create_dir_all(home.join("storage")).unwrap();
            let commit = identity_storage(&root.0, &home, RID, &[SIGNER, SILENT]);
            let storage = home.join("storage").join(RID.trim_start_matches("rad:"));
            for nid in [SIGNER, CONTRIBUTOR] {
                git(
                    &storage,
                    &[
                        "update-ref",
                        &format!("refs/namespaces/{nid}/refs/rad/sigrefs"),
                        &commit,
                    ],
                );
            }
            fs::create_dir(home.join("cobs")).unwrap();
            let mut cache = StoreWriter::open(home.join("cobs").join(COBS_DB_FILE)).unwrap();
            cache.migrate(radicle::cob::migrate::ignore).unwrap();
            Self {
                _root: root,
                home,
                storage,
                commit,
            }
        }

        fn release(&self, nid: &str, id: &str) {
            git(
                &self.storage,
                &[
                    "update-ref",
                    &format!("refs/namespaces/{nid}/refs/cobs/dev.radicle.artifact/{id}"),
                    &self.commit,
                ],
            );
        }

        fn contents(&self, cancellation: &CancellationToken) -> Result<Contents, Error> {
            Profile::open(&self.home, "/dev/null").unwrap().contents(
                &Rid::from_str(RID).unwrap(),
                Instant::now() + Duration::from_secs(30),
                cancellation,
            )
        }
    }

    #[test]
    fn contents_counts_signers_releases_and_default_branch_commits() {
        let site = Site::new();
        site.release(SIGNER, FIRST_RELEASE);
        site.release(SIGNER, SECOND_RELEASE);
        site.release(CONTRIBUTOR, FIRST_RELEASE);
        let second = git(
            &site.storage,
            &[
                "commit-tree",
                &format!("{}^{{tree}}", site.commit),
                "-p",
                &site.commit,
                "-m",
                "second",
            ],
        );
        git(&site.storage, &["update-ref", "refs/heads/main", &second]);
        let topic_commit = git(
            &site.storage,
            &[
                "commit-tree",
                &format!("{second}^{{tree}}"),
                "-p",
                &second,
                "-m",
                "not on the default branch",
            ],
        );
        git(
            &site.storage,
            &[
                "update-ref",
                &format!("refs/namespaces/{CONTRIBUTOR}/refs/heads/topic"),
                &topic_commit,
            ],
        );

        let contents = site.contents(&CancellationToken::new()).unwrap();

        assert_eq!(
            contents,
            Contents {
                signers: BTreeSet::from([
                    Nid::from_str(SIGNER).unwrap(),
                    Nid::from_str(CONTRIBUTOR).unwrap(),
                ]),
                releases: 2,
                patches: 0,
                issues: 0,
                commits: 2,
            }
        );
    }

    #[test]
    fn contents_requires_a_current_cob_cache() {
        let site = Site::new();
        let cache = site.home.join("cobs").join(COBS_DB_FILE);
        fs::remove_file(&cache).unwrap();
        let missing = site.contents(&CancellationToken::new()).unwrap_err();
        assert!(
            matches!(
                missing,
                Error::Read {
                    context: "COB cache",
                    ..
                }
            ),
            "{missing:?}"
        );
        assert!(!cache.exists(), "a read created the cache");

        drop(StoreWriter::open(&cache).unwrap());
        let outdated = site.contents(&CancellationToken::new()).unwrap_err();
        assert!(
            matches!(
                outdated,
                Error::Read {
                    context: "COB cache",
                    ..
                }
            ),
            "{outdated:?}"
        );
    }

    #[test]
    fn contents_stops_when_cancelled() {
        let site = Site::new();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert!(matches!(
            site.contents(&cancellation),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn contents_of_missing_storage_is_a_read_error() {
        let site = Site::new();
        fs::remove_dir_all(&site.storage).unwrap();

        assert!(matches!(
            site.contents(&CancellationToken::new()),
            Err(Error::Read { .. })
        ));
    }
}
