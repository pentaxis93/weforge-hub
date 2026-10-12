//! The `stats` view: current usage counts over the registered repositories.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use seed_radicle::{CancellationToken, Profile};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::Error;

/// The longest a single repository's commit count may take.
pub const COUNT_TIMEOUT: Duration = Duration::from_secs(60);

/// Current counts over the registered repositories, in display order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub identities: usize,
    pub repositories: usize,
    pub issues: usize,
    pub commits: usize,
    pub patches: usize,
    pub releases: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Document<'stats> {
    version: u8,
    generated_at: String,
    stats: &'stats Stats,
}

/// Count every statistic over the registered repositories in `ledger`,
/// reading their storage and COB cache through `profile`.
///
/// # Errors
///
/// Fails without a partial result when the ledger or any registered
/// repository cannot be read, and with [`Error::Interrupted`] when
/// `cancellation` is cancelled while it counts.
pub fn collect(
    ledger: &Path,
    profile: &Profile,
    cancellation: &CancellationToken,
) -> Result<Stats, Error> {
    let registered = registry_core::registered(ledger)?;
    let mut identities = BTreeSet::new();
    let mut stats = Stats {
        repositories: registered.len(),
        ..Stats::default()
    };
    for rid in registered {
        if cancellation.is_cancelled() {
            return Err(Error::Interrupted);
        }
        let contents = profile
            .contents(&rid, Instant::now() + COUNT_TIMEOUT, cancellation)
            .map_err(|source| match source {
                seed_radicle::Error::Cancelled => Error::Interrupted,
                source => Error::Repository { rid, source },
            })?;
        identities.extend(contents.signers);
        stats.issues += contents.issues;
        stats.commits += contents.commits;
        stats.patches += contents.patches;
        stats.releases += contents.releases;
    }
    stats.identities = identities.len();
    Ok(stats)
}

/// The complete `stats.json` for `stats` taken at `generated_at`: one line
/// of compact JSON and a newline.
///
/// # Errors
///
/// Returns [`Error::Format`] when the time or the JSON cannot be formatted.
pub fn document(stats: &Stats, generated_at: OffsetDateTime) -> Result<String, Error> {
    let generated_at = generated_at
        .to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .map_err(|error| Error::Format(error.to_string()))?
        .format(&Rfc3339)
        .map_err(|error| Error::Format(error.to_string()))?;
    let mut document = serde_json::to_string(&Document {
        version: 1,
        generated_at,
        stats,
    })
    .map_err(|error| Error::Format(error.to_string()))?;
    document.push('\n');
    Ok(document)
}

/// A published `stats.json`, as a reader takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Published {
    pub generated_at: OffsetDateTime,
    pub stats: Stats,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Read {
    version: u64,
    generated_at: String,
    stats: Stats,
}

/// Read a published `stats.json` as the observatory contract describes
/// it: `version` 1, `generatedAt` a UTC time written
/// `YYYY-MM-DDTHH:MM:SSZ`, and `stats` holding every key this version
/// writes as a non-negative integer. Members and keys a reader does not
/// know are ignored, as the contract asks.
///
/// # Errors
///
/// Returns what departs from the contract.
pub fn read(document: &[u8]) -> Result<Published, String> {
    let read: Read = serde_json::from_slice(document)
        .map_err(|error| format!("not a stats document: {error}"))?;
    if read.version != 1 {
        return Err(format!("version {} is not 1", read.version));
    }
    let malformed = || {
        format!(
            "generatedAt {:?} is not YYYY-MM-DDTHH:MM:SSZ",
            read.generated_at
        )
    };
    // `[year]` also takes a sign, which the contract's exact form has not.
    let exact = read.generated_at.len() == 20
        && read.generated_at.as_bytes()[..4]
            .iter()
            .all(u8::is_ascii_digit);
    if !exact {
        return Err(malformed());
    }
    let format = time::format_description::parse_borrowed::<1>(
        "[year]-[month]-[day]T[hour]:[minute]:[second]Z",
    )
    .map_err(|error| error.to_string())?;
    let generated_at = time::PrimitiveDateTime::parse(&read.generated_at, &format)
        .map_err(|_| malformed())?
        .assume_utc();
    Ok(Published {
        generated_at,
        stats: read.stats,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;

    use radicle::cob::cache::{COBS_DB_FILE, StoreWriter};
    use registry_core::{ErrorCode, Registry};
    use seed_radicle::{CancellationToken, Profile, Rid};
    use test_fixture::{TempDir, git, identity_storage};
    use time::OffsetDateTime;

    use super::{Published, Stats, collect, document, read};
    use crate::Error;

    const SETTLED: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const RESTORING: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    const UNVERIFIED: &str = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";
    const REMOVING: &str = "rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb";
    const ALICE: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
    const SILENT: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
    const CAROL: &str = "z6MkfKmZsh7SJBJhksyYKVpRa9gXvK8UJxAS9KTJx11yZ6x5";
    const DAVE: &str = "z6MknQ6y483kb1VNTZLnd1z6r6EP8JUZuyzQssbtxef6yNjk";
    const NOW: &str = "2026-09-27T08:00:00Z";

    struct Site {
        root: TempDir,
        home: PathBuf,
        ledger: PathBuf,
    }

    impl Site {
        fn new() -> Self {
            let root = TempDir::new();
            let home = root.0.join("home");
            fs::create_dir_all(home.join("storage")).unwrap();
            fs::create_dir(home.join("cobs")).unwrap();
            let mut cache = StoreWriter::open(home.join("cobs").join(COBS_DB_FILE)).unwrap();
            cache.migrate(radicle::cob::migrate::ignore).unwrap();
            let ledger = root.0.join("ledger").join("ledger.sqlite3");
            fs::create_dir(ledger.parent().unwrap()).unwrap();
            Registry::open(&ledger).unwrap();
            Self { root, home, ledger }
        }

        fn repository(&self, rid: &str, delegates: &[&str], signers: &[&str]) -> (PathBuf, String) {
            let commit = identity_storage(&self.root.0, &self.home, rid, delegates);
            let storage = self
                .home
                .join("storage")
                .join(rid.trim_start_matches("rad:"));
            for nid in signers {
                git(
                    &storage,
                    &[
                        "update-ref",
                        &format!("refs/namespaces/{nid}/refs/rad/sigrefs"),
                        &commit,
                    ],
                );
            }
            (storage, commit)
        }

        fn sql(&self, sql: &str) {
            sqlite::open(&self.ledger).unwrap().execute(sql).unwrap();
        }

        fn collect(&self) -> Result<Stats, Error> {
            collect(
                &self.ledger,
                &Profile::open(&self.home, "/dev/null").unwrap(),
                &CancellationToken::new(),
            )
        }
    }

    #[test]
    fn collect_counts_registered_repositories_once_per_identity() {
        let site = Site::new();
        let (settled, commit) = site.repository(SETTLED, &[ALICE, SILENT], &[ALICE, CAROL]);
        git(
            &settled,
            &[
                "update-ref",
                &format!("refs/namespaces/{ALICE}/refs/cobs/dev.radicle.artifact/{commit}"),
                &commit,
            ],
        );
        let second = git(
            &settled,
            &[
                "commit-tree",
                &format!("{commit}^{{tree}}"),
                "-p",
                &commit,
                "-m",
                "second",
            ],
        );
        git(&settled, &["update-ref", "refs/heads/main", &second]);
        site.repository(RESTORING, &[ALICE], &[ALICE]);
        site.repository(UNVERIFIED, &[DAVE], &[DAVE]);
        site.sql(&format!(
            "INSERT INTO repositories VALUES ('{SETTLED}', '{NOW}'), ('{RESTORING}', '{NOW}'), \
             ('{UNVERIFIED}', '{NOW}'); \
             INSERT INTO pending VALUES ('{RESTORING}', NULL, '{NOW}'), \
             ('{UNVERIFIED}', '{DAVE}', '{NOW}'), ('{REMOVING}', NULL, '{NOW}')"
        ));

        assert_eq!(
            site.collect().unwrap(),
            Stats {
                identities: 2,
                repositories: 2,
                issues: 0,
                commits: 3,
                patches: 0,
                releases: 1,
            }
        );
    }

    #[test]
    fn collect_of_an_empty_registry_is_all_zeros() {
        assert_eq!(Site::new().collect().unwrap(), Stats::default());
    }

    #[test]
    fn collect_fails_when_a_registered_repository_cannot_be_read() {
        let site = Site::new();
        site.sql(&format!(
            "INSERT INTO repositories VALUES ('{SETTLED}', '{NOW}')"
        ));

        match site.collect() {
            Err(Error::Repository { rid, .. }) => {
                assert_eq!(rid, Rid::from_str(SETTLED).unwrap());
            }
            other => panic!("expected a repository error, got {other:?}"),
        }
    }

    #[test]
    fn collect_stops_counting_when_it_is_cancelled() {
        let site = Site::new();
        site.sql(&format!(
            "INSERT INTO repositories VALUES ('{SETTLED}', '{NOW}')"
        ));
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let stopped = collect(
            &site.ledger,
            &Profile::open(&site.home, "/dev/null").unwrap(),
            &cancellation,
        );

        assert!(matches!(stopped, Err(Error::Interrupted)), "{stopped:?}");
    }

    #[test]
    fn collect_refuses_a_missing_ledger_without_creating_it() {
        let site = Site::new();
        let missing = site.root.0.join("ledger").join("missing.sqlite3");
        let error = collect(
            &missing,
            &Profile::open(&site.home, "/dev/null").unwrap(),
            &CancellationToken::new(),
        )
        .unwrap_err();

        assert!(
            matches!(&error, Error::Registry(inner) if inner.code() == ErrorCode::LedgerFailed),
            "{error:?}"
        );
        assert!(!missing.exists());
    }

    #[test]
    fn document_has_the_contract_shape() {
        let stats = Stats {
            identities: 1,
            repositories: 1,
            issues: 2,
            commits: 4_243,
            patches: 20,
            releases: 0,
        };
        let generated_at = OffsetDateTime::from_unix_timestamp(1_790_496_300).unwrap();

        assert_eq!(
            document(&stats, generated_at).unwrap(),
            "{\"version\":1,\"generatedAt\":\"2026-09-27T08:05:00Z\",\"stats\":{\"identities\":1,\
             \"repositories\":1,\"issues\":2,\"commits\":4243,\"patches\":20,\"releases\":0}}\n"
        );
    }

    #[test]
    fn a_published_document_reads_back_as_written() {
        let stats = Stats {
            identities: 1,
            repositories: 2,
            issues: 3,
            commits: 4,
            patches: 5,
            releases: 6,
        };
        let at = OffsetDateTime::from_unix_timestamp(1_790_000_000).unwrap();
        let written = document(&stats, at).unwrap();
        assert_eq!(
            read(written.as_bytes()).unwrap(),
            Published {
                generated_at: at,
                stats,
            }
        );
    }

    /// A document that departs from the contract in one way only, so each
    /// rule is seen to hold on its own.
    #[test]
    fn each_departure_from_the_contract_is_refused() {
        let complete = r#"{"version":1,"generatedAt":"2026-09-27T08:05:00Z","stats":{"identities":1,"repositories":1,"issues":2,"commits":90,"patches":20,"releases":0}}"#;
        assert!(read(complete.as_bytes()).is_ok());
        let later = complete
            .replace(r#""releases":0}"#, r#""releases":0,"stars":4}"#)
            .replace(r#"{"version":1,"#, r#"{"version":1,"note":"x","#);
        assert!(
            read(later.as_bytes()).is_ok(),
            "a reader ignores keys it does not know"
        );
        for (from, to) in [
            (r#""version":1"#, r#""version":2"#),
            (r#","releases":0"#, ""),
            (
                r#""stats":{"identities":1,"repositories":1,"issues":2,"commits":90,"patches":20,"releases":0}"#,
                r#""stats":{}"#,
            ),
            (r#""releases":0"#, r#""releases":-1"#),
            (r#""releases":0"#, r#""releases":0.5"#),
            ("2026-09-27T08:05:00Z", "xxxxxxxxxxTxxxxxxxxZ"),
            ("2026-09-27T08:05:00Z", "2026-13-27T08:05:00Z"),
            ("2026-09-27T08:05:00Z", "2026-09-27T08:05:00+00:00"),
            ("2026-09-27T08:05:00Z", "2026-09-27T08:05:00.5Z"),
            ("2026-09-27T08:05:00Z", "2026-09-27 08:05:00Z"),
            ("2026-09-27T08:05:00Z", "+2026-09-27T08:05:00Z"),
            ("2026-09-27T08:05:00Z", "-2026-09-27T08:05:00Z"),
        ] {
            let changed = complete.replacen(from, to, 1);
            assert_ne!(changed, complete, "{from}");
            assert!(read(changed.as_bytes()).is_err(), "{to}");
        }
    }
}
