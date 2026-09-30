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
mod timeout;
mod timestamp;
mod worker;

pub use error::{Error, ErrorCode};
pub use model::{
    DeregistrationCause, ExplorerUrl, Host, PublicUrl, Registration, StatusQuery, Target,
    parse_nid, parse_rid,
};
pub(crate) use model::{Request, Step};
pub use operations::{
    Added, DelegateStatus, Identities, Imported, NativePolicy, NativeScope, Node, Registry,
    Removed, SeedingStatus, Status, TargetStatus, Verification,
};
pub use reconciler::{Action, Outcome, ReconcileReport, ResultKind, Totals};
pub use timeout::Timeout;
pub use timestamp::Timestamp;
pub use worker::WorkOptions;

use std::path::Path;

use seed_radicle::Rid;

/// The registered repositories, in RID order: the registry's read-only query
/// for readers such as usage statistics.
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
        DeregistrationCause, Error, ErrorCode, ExplorerUrl, Host, PublicUrl, Registration, Request,
        StatusQuery, Step, Target, Timestamp, parse_nid, parse_rid,
    };
    use seed_radicle::{Nid, Rid};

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
    fn host_accepts_lowercase_dns_names_and_rejects_everything_else() {
        for valid in [
            "seed.example",
            "seed-1.example.com",
            "localhost",
            "0.example",
        ] {
            assert_eq!(Host::from_str(valid).unwrap().as_str(), valid);
        }
        for invalid in [
            "",
            "Seed.Example",
            "seed.Example",
            "SEED.EXAMPLE",
            "s\u{e9}ed.example",
            "seed.example.",
            "https://seed.example",
            "seed.example:443",
            "seed.example/path",
            "-seed.example",
            "seed-.example",
            "seed..example",
            "seed_example",
            "user@seed.example",
        ] {
            assert_eq!(
                Host::from_str(invalid),
                Err(Error::InvalidHost(
                    "public host must be a lowercase hostname without scheme, port, or path"
                        .to_owned()
                )),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn a_status_query_verifies_only_a_target_that_names_its_repository() {
        let rid = Rid::from_str(RID).unwrap();
        let other = Rid::from_str("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
        let target = |rid: Rid| {
            Target::from_json(
                format!(
                    "{{\"schema_version\":1,\"rid\":\"{rid}\",\"creator_nid\":\"{NID}\",\"branch\":\"refs/heads/main\",\"initial_commit\":\"0123456789abcdef0123456789abcdef01234567\"}}"
                )
                .as_bytes(),
            )
            .unwrap()
        };

        let plain = StatusQuery::of(rid);
        assert_eq!((plain.rid(), plain.target()), (&rid, None));
        let verifying = StatusQuery::with_target(rid, target(rid)).unwrap();
        assert_eq!(
            (verifying.rid(), verifying.target()),
            (&rid, Some(&target(rid)))
        );
        assert_eq!(
            StatusQuery::with_target(rid, target(other)),
            Err(Error::InvalidTarget(
                "target RID does not match status RID".to_owned()
            ))
        );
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

    const ADDED: &str = "2026-09-24T12:00:00Z";
    const REQUESTED: &str = "2026-09-25T08:30:00Z";

    fn at(value: &str) -> Timestamp {
        Timestamp::from_str(value).unwrap()
    }

    fn request(requested_by: Option<Nid>) -> Request {
        Request {
            rid: Rid::from_str(RID).unwrap(),
            requested_by,
            requested_at: at(REQUESTED),
        }
    }

    /// Every combination of the two ledger rows, with the state it is.
    fn every_state() -> [Registration; 6] {
        let nid = Nid::from_str(NID).unwrap();
        let added = Some(at(ADDED));
        [
            Registration::from_rows(None, None),
            Registration::from_rows(added, Some(request(Some(nid)))),
            Registration::from_rows(added, None),
            Registration::from_rows(added, Some(request(None))),
            Registration::from_rows(None, Some(request(None))),
            Registration::from_rows(None, Some(request(Some(nid)))),
        ]
    }

    #[test]
    fn registration_names_every_combination_of_the_two_ledger_rows() {
        let expected = [
            Registration::Unregistered,
            Registration::Pending {
                requested_by: Nid::from_str(NID).unwrap(),
                requested_at: at(REQUESTED),
                added_at: at(ADDED),
            },
            Registration::Registered {
                added_at: at(ADDED),
                restore_requested_at: None,
            },
            Registration::Registered {
                added_at: at(ADDED),
                restore_requested_at: Some(at(REQUESTED)),
            },
            Registration::Deregistering {
                requested_at: at(REQUESTED),
                cause: DeregistrationCause::Removed,
            },
            Registration::Deregistering {
                requested_at: at(REQUESTED),
                cause: DeregistrationCause::Rejected,
            },
        ];

        assert_eq!(every_state(), expected);
        assert_eq!(
            every_state().map(|state| state.is_registered()),
            [false, false, true, true, false, false]
        );
    }

    #[test]
    fn step_is_the_work_due_in_every_state() {
        let now = at("2026-09-25T08:31:00Z");

        assert_eq!(
            every_state().map(|state| state.step(now)),
            [
                None,
                Some(Step::VerifyAdd),
                None,
                Some(Step::Restore),
                Some(Step::Remove),
                Some(Step::Remove),
            ]
        );
    }

    #[test]
    fn a_pending_add_expires_seven_days_after_its_request() {
        let [_, pending, ..] = every_state();

        assert_eq!(
            pending.step(at("2026-10-02T08:29:59Z")),
            Some(Step::VerifyAdd)
        );
        assert_eq!(pending.step(at("2026-10-02T08:30:00Z")), Some(Step::Expire));
        assert_eq!(
            pending.step(at("2026-09-25T07:30:00Z")),
            Some(Step::VerifyAdd),
            "a clock behind the request"
        );
        assert_eq!(pending.step(at("9999-12-31T23:59:59Z")), Some(Step::Expire));
        assert_eq!(
            pending.step(at("0000-01-01T00:00:00Z")),
            Some(Step::VerifyAdd)
        );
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
