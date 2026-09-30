//! The registry: `WeForge`'s record of which repositories belong to it. It
//! accepts and removes them and has the seed carry out the result, through a
//! SQLite ledger that is the only authority for the seed's policies and
//! storage.

mod error;
#[cfg(test)]
mod fixture;
mod ledger;
mod model;
mod operations;
mod predicate;
mod reconciler;
mod worker;

pub use error::{Error, ErrorCode};
pub use model::{ExplorerUrl, Host, PublicUrl, Target, parse_nid, parse_rid};
pub(crate) use model::{Generation, Pending, Step, plan};
pub use operations::{
    Added, DelegateStatus, Imported, NativePolicy, NativeScope, Node, PendingStatus, Registry,
    Removed, SeedingStatus, Status, TargetStatus, Verification,
};
pub use reconciler::{Action, Outcome, ReconcileReport, ResultKind, Totals};
pub use worker::WorkOptions;

use std::path::Path;

use weforge_seed_radicle::Rid;

/// The repositories whose registration is complete, in RID order: the
/// registry's read-only query for readers such as usage statistics.
///
/// # Errors
///
/// Returns `ledger-failed` when the ledger does not exist, without creating
/// it, and otherwise the ledger's schema, corruption or read error.
pub fn registered(ledger: &Path) -> Result<Vec<Rid>, Error> {
    Registry::open_existing(ledger)?.registered()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::str::FromStr as _;

    use super::{
        Error, ErrorCode, ExplorerUrl, Host, Pending, PublicUrl, Step, Target, parse_nid,
        parse_rid, plan,
    };
    use weforge_seed_radicle::{Nid, Rid};

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";

    #[test]
    fn error_codes_and_retryability_are_closed() {
        let cases = [
            (Error::InvalidHost("bad".to_owned()), "invalid-host", false),
            (
                Error::LedgerFailed("down".to_owned()),
                "ledger-failed",
                true,
            ),
            (
                Error::UnsafeStorage("redirect".to_owned()),
                "unsafe-storage",
                false,
            ),
            (Error::Interrupted("stop".to_owned()), "interrupted", true),
            (
                Error::ContentInvalid("bad object".to_owned()),
                "content-invalid",
                false,
            ),
        ];
        for (error, code, retryable) in cases {
            assert_eq!(error.code().as_str(), code);
            assert_eq!(error.retryable(), retryable);
        }
        assert_eq!(ErrorCode::Superseded.as_str(), "superseded");
    }

    #[test]
    fn host_accepts_dns_names_and_rejects_urls_or_malformed_labels() {
        assert_eq!(
            Host::from_str("Seed.Example").unwrap().as_str(),
            "Seed.Example"
        );
        for invalid in [
            "",
            "https://seed.example",
            "seed.example:443",
            "seed.example/path",
            "-seed.example",
            "seed-.example",
            "seed..example",
            "seed_example",
            "user@seed.example",
        ] {
            assert!(Host::from_str(invalid).is_err(), "accepted {invalid}");
        }
    }

    #[test]
    fn explorer_url_accepts_only_an_https_origin_with_a_lowercase_host() {
        assert_eq!(
            ExplorerUrl::from_str("https://weforge.build")
                .unwrap()
                .to_string(),
            "https://weforge.build"
        );
        for invalid in [
            "",
            "weforge.build",
            "https://",
            "http://weforge.build",
            "HTTPS://weforge.build",
            "https://WeForge.build",
            "https://weforge.build/",
            "https://weforge.build/explorer",
            "https://weforge.build?x=1",
            "https://weforge.build#nodes",
            "https://weforge.build:443",
            "https://user@weforge.build",
            "https://weforge..build",
            " https://weforge.build",
        ] {
            assert_eq!(
                ExplorerUrl::from_str(invalid).map_err(|error| error.code()),
                Err(ErrorCode::InvalidOption),
                "accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn public_url_links_the_explorer_page_for_the_host_and_defaults_to_the_host() {
        let rid = Rid::from_str(RID).unwrap();
        let host = Host::from_str("seed.weforge.build").unwrap();
        assert_eq!(
            PublicUrl::new(host.clone(), None).repository(&rid),
            format!("https://seed.weforge.build/nodes/seed.weforge.build/{RID}")
        );
        let explorer = ExplorerUrl::from_str("https://weforge.build").unwrap();
        assert_eq!(
            PublicUrl::new(host, Some(explorer)).repository(&rid),
            format!("https://weforge.build/nodes/seed.weforge.build/{RID}")
        );
    }

    #[test]
    fn target_requires_exact_schema_one_fields_and_rejects_duplicates() {
        let valid = format!(
            "{{\"schema_version\":1,\"rid\":\"{RID}\",\"creator_nid\":\"{NID}\",\"branch\":\"refs/heads/main\",\"initial_commit\":\"0123456789012345678901234567890123456789\"}}"
        );
        let target = Target::from_json(valid.as_bytes()).unwrap();
        assert_eq!(target.rid.to_string(), RID);

        let duplicate = valid.replace(
            "\"schema_version\":1",
            "\"schema_version\":1,\"schema_version\":1",
        );
        assert_eq!(
            Target::from_json(duplicate.as_bytes()).unwrap_err().code(),
            ErrorCode::InvalidTarget
        );
        let unknown = valid.replace("\"schema_version\":1", "\"schema_version\":1,\"extra\":0");
        assert_eq!(
            Target::from_json(unknown.as_bytes()).unwrap_err().code(),
            ErrorCode::InvalidTarget
        );
        let wrong_schema = valid.replace("\"schema_version\":1", "\"schema_version\":2");
        assert_eq!(
            Target::from_json(wrong_schema.as_bytes())
                .unwrap_err()
                .code(),
            ErrorCode::InvalidTarget
        );
    }

    #[test]
    fn identifiers_are_accepted_only_in_their_canonical_form() {
        assert_eq!(parse_rid(RID).unwrap().to_string(), RID);
        assert_eq!(parse_nid(NID).unwrap().to_string(), NID);
        let bare = RID.trim_start_matches("rad:");
        assert!(Rid::from_str(bare).is_ok(), "Radicle accepts the bare form");
        for value in [
            bare,
            "",
            "rad:",
            "RAD:z6k5SHCkrAeE5ZMJiURaLvBkEN3c",
            "not-a-rid",
        ] {
            assert_eq!(
                parse_rid(value).map_err(|error| error.code()),
                Err(ErrorCode::InvalidRid),
                "{value}"
            );
        }
        let did = format!("did:key:{NID}");
        for value in [did.as_str(), "", &NID[1..], "not-a-nid"] {
            assert_eq!(
                parse_nid(value).map_err(|error| error.code()),
                Err(ErrorCode::InvalidNid),
                "{value}"
            );
        }
        let document = format!(
            "{{\"schema_version\":1,\"rid\":\"{bare}\",\"creator_nid\":\"{NID}\",\"branch\":\"refs/heads/main\",\"initial_commit\":\"0123456789abcdef0123456789abcdef01234567\"}}"
        );
        assert_eq!(
            Target::from_json(document.as_bytes()).map_err(|error| error.code()),
            Err(ErrorCode::InvalidTarget)
        );
    }

    #[test]
    fn target_branch_and_commit_take_only_their_schema_one_forms() {
        let valid = format!(
            "{{\"schema_version\":1,\"rid\":\"{RID}\",\"creator_nid\":\"{NID}\",\"branch\":\"refs/heads/main\",\"initial_commit\":\"0123456789abcdef0123456789abcdef01234567\"}}"
        );
        assert!(Target::from_json(valid.as_bytes()).is_ok());
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let non_ascii = format!("a{}", "\u{20ac}".repeat(13));
        assert_eq!(non_ascii.len(), 40);
        for (name, document) in [
            ("tag ref", valid.replace("refs/heads/main", "refs/tags/v1")),
            ("bare branch name", valid.replace("refs/heads/main", "main")),
            (
                "empty branch name",
                valid.replace("refs/heads/main", "refs/heads/"),
            ),
            (
                "uppercase commit",
                valid.replace(commit, &commit.to_ascii_uppercase()),
            ),
            (
                "signed commit digits",
                valid.replace(commit, &"+a".repeat(20)),
            ),
            ("non-ASCII commit", valid.replace(commit, &non_ascii)),
        ] {
            assert_eq!(
                Target::from_json(document.as_bytes()).map_err(|error| error.code()),
                Err(ErrorCode::InvalidTarget),
                "{name}"
            );
        }
    }

    #[test]
    fn target_rejects_every_malformed_document_as_invalid_target() {
        let valid = format!(
            "{{\"schema_version\":1,\"rid\":\"{RID}\",\"creator_nid\":\"{NID}\",\"branch\":\"refs/heads/main\",\"initial_commit\":\"0123456789012345678901234567890123456789\"}}"
        );
        let padded = valid.replacen(
            '{',
            &format!("{{\"padding\":\"{}\",", "x".repeat(16 * 1024)),
            1,
        );
        let nested = valid.replacen(
            '{',
            &format!(
                "{{\"nested\":{}0{},",
                "[".repeat(10_000),
                "]".repeat(10_000)
            ),
            1,
        );
        let cases = [
            ("oversized", padded.into_bytes()),
            ("deeply nested", nested.into_bytes()),
            (
                "boolean schema",
                valid
                    .replace("\"schema_version\":1", "\"schema_version\":true")
                    .into_bytes(),
            ),
            (
                "float schema",
                valid
                    .replace("\"schema_version\":1", "\"schema_version\":1.0")
                    .into_bytes(),
            ),
            (
                "missing member",
                valid
                    .replace(",\"branch\":\"refs/heads/main\"", "")
                    .into_bytes(),
            ),
            (
                "non-string member",
                valid.replace(&format!("\"{RID}\""), "7").into_bytes(),
            ),
            (
                "lone surrogate in branch",
                valid
                    .replace("refs/heads/main", "refs/heads/\\ud800")
                    .into_bytes(),
            ),
            (
                "NUL in branch",
                valid
                    .replace("refs/heads/main", "refs/heads/a\\u0000b")
                    .into_bytes(),
            ),
            (
                "short commit",
                valid
                    .replace("0123456789012345678901234567890123456789", "0123456")
                    .into_bytes(),
            ),
            (
                "nonstandard constant",
                valid
                    .replace("\"schema_version\":1", "\"schema_version\":NaN")
                    .into_bytes(),
            ),
            ("not an object", b"[]".to_vec()),
            ("invalid UTF-8", [valid.as_bytes(), b"\xff"].concat()),
        ];
        for (name, document) in cases {
            assert_eq!(
                Target::from_json(&document).map_err(|error| error.code()),
                Err(ErrorCode::InvalidTarget),
                "{name}"
            );
        }
    }

    #[test]
    fn plan_covers_every_pending_and_ledger_state() {
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        let fresh = Pending::for_test(rid, Some(nid), 900);
        let expired = Pending::for_test(rid, Some(nid), 100);
        let restore = Pending::for_test(rid, None, 900);

        assert_eq!(plan(&fresh, true, 1_000), Step::VerifyAdd);
        assert_eq!(plan(&expired, true, 604_900), Step::Expire);
        assert_eq!(plan(&restore, true, 1_000), Step::Restore);
        assert_eq!(plan(&fresh, false, 1_000), Step::Remove);
        assert_eq!(plan(&restore, false, 1_000), Step::Remove);
    }

    #[test]
    fn registered_reads_an_existing_ledger_and_never_creates_one() {
        let directory = crate::fixture::temp_dir("registered-ledger");
        let ledger = directory.join("ledger.sqlite3");

        assert_eq!(
            super::registered(&ledger).map_err(|error| error.code()),
            Err(ErrorCode::LedgerFailed)
        );
        assert!(!ledger.exists());

        super::Registry::open(&ledger).unwrap();
        crate::fixture::ledger_sql(
            &ledger,
            &format!("INSERT INTO repositories VALUES ('{RID}', '2026-09-27T08:00:00Z')"),
        );
        assert_eq!(
            super::registered(&ledger).unwrap(),
            [Rid::from_str(RID).unwrap()]
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
