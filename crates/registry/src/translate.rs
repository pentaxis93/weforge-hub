//! The registry's results in the registry API's language.
//!
//! The registry library never depends on the wire: this module is the one
//! place its results become the API's types, for the HTTP replies and for
//! the program's own envelopes alike. Each match is exhaustive, so a library
//! result without a wire translation does not compile.

use registry_api as api;
use registry_core::{
    Added, DeregistrationCause, ErrorCode, NativePolicy, NativeScope, Registration, Removed,
    Status, Verification,
};
use seed_radicle::{Nid, Rid};
use serde::Serialize;

/// The API's code for one of the library's.
#[must_use]
pub const fn error_code(code: ErrorCode) -> api::ErrorCode {
    match code {
        ErrorCode::InvalidOption => api::ErrorCode::InvalidOption,
        ErrorCode::InvalidInput => api::ErrorCode::InvalidInput,
        ErrorCode::InvalidJson => api::ErrorCode::InvalidJson,
        ErrorCode::InvalidSchema => api::ErrorCode::InvalidSchema,
        ErrorCode::InvalidRid => api::ErrorCode::InvalidRid,
        ErrorCode::InvalidNid => api::ErrorCode::InvalidNid,
        ErrorCode::InvalidTarget => api::ErrorCode::InvalidTarget,
        ErrorCode::InvalidHost => api::ErrorCode::InvalidHost,
        ErrorCode::UnsupportedSchema => api::ErrorCode::UnsupportedSchema,
        ErrorCode::CorruptState => api::ErrorCode::CorruptState,
        ErrorCode::LedgerContention => api::ErrorCode::LedgerContention,
        ErrorCode::LedgerFailed => api::ErrorCode::LedgerFailed,
        ErrorCode::LockFailed => api::ErrorCode::LockFailed,
        ErrorCode::UnverifiedAdd => api::ErrorCode::UnverifiedAdd,
        ErrorCode::ReconciliationPending => api::ErrorCode::ReconciliationPending,
        ErrorCode::NotDelegate => api::ErrorCode::NotDelegate,
        ErrorCode::InspectionUnavailable => api::ErrorCode::InspectionUnavailable,
        ErrorCode::IdentityInspectionFailed => api::ErrorCode::IdentityInspectionFailed,
        ErrorCode::PolicyReadFailed => api::ErrorCode::PolicyReadFailed,
        ErrorCode::PolicyApplyFailed => api::ErrorCode::PolicyApplyFailed,
        ErrorCode::FetchIncomplete => api::ErrorCode::FetchIncomplete,
        ErrorCode::RadicleCommandFailed => api::ErrorCode::RadicleCommandFailed,
        ErrorCode::RadicleCommandTimeout => api::ErrorCode::RadicleCommandTimeout,
        ErrorCode::GitCommandFailed => api::ErrorCode::GitCommandFailed,
        ErrorCode::Superseded => api::ErrorCode::Superseded,
        ErrorCode::UnsafeStorage => api::ErrorCode::UnsafeStorage,
        ErrorCode::StorageFailed => api::ErrorCode::StorageFailed,
        ErrorCode::OperationFailed => api::ErrorCode::OperationFailed,
        ErrorCode::Interrupted => api::ErrorCode::Interrupted,
        ErrorCode::ContentUnavailable => api::ErrorCode::ContentUnavailable,
        ErrorCode::ContentInvalid => api::ErrorCode::ContentInvalid,
        ErrorCode::UnsupportedExternalObjects => api::ErrorCode::UnsupportedExternalObjects,
        ErrorCode::IdentityMismatch => api::ErrorCode::IdentityMismatch,
        ErrorCode::TargetNotInBranch => api::ErrorCode::TargetNotInBranch,
        ErrorCode::NotPublic => api::ErrorCode::NotPublic,
        ErrorCode::Timeout => api::ErrorCode::Timeout,
    }
}

/// The reply to `signer`'s add of `rid`.
#[must_use]
pub const fn added(rid: Rid, signer: Nid, added: Added) -> api::Added {
    let (registered, added) = match added {
        Added::Requested => (false, true),
        Added::AlreadyPending => (false, false),
        Added::AlreadyRegistered => (true, false),
    };
    api::Added {
        rid,
        signer,
        registered,
        added,
    }
}

/// The reply to `signer`'s remove of `rid`.
#[must_use]
pub const fn removed(rid: Rid, signer: Nid, removed: Removed) -> api::Removed {
    let (registered, removed) = match removed {
        Removed::Deregistering => (false, true),
        Removed::NotRegistered => (false, false),
    };
    api::Removed {
        rid,
        signer,
        registered,
        removed,
    }
}

/// A status's members in the API's types, all but its URL, which each
/// representation supplies: the HTTP reply always has one, the program's
/// envelope only with `--public-host`. The status is computed once, here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StatusParts {
    pub registered: bool,
    pub added_at: Option<String>,
    pub pending: Option<api::Pending>,
    pub seeding: Option<api::Seeding>,
    pub delegates: Vec<api::Delegate>,
    pub target: Option<api::TargetResult>,
}

impl StatusParts {
    /// The HTTP reply: these members and the repository's Explorer URL.
    #[must_use]
    pub fn with_url(self, url: String) -> api::Status {
        api::Status {
            registered: self.registered,
            added_at: self.added_at,
            pending: self.pending,
            seeding: self.seeding,
            delegates: self.delegates,
            target: self.target,
            url,
        }
    }
}

impl From<Status> for StatusParts {
    fn from(status: Status) -> Self {
        let (added_at, pending) = registration(status.registration);
        Self {
            registered: status.registration.is_registered(),
            added_at,
            pending,
            seeding: status.seeding.map(|seeding| api::Seeding {
                policy: match seeding.policy {
                    NativePolicy::Allow => api::Policy::Allow,
                    NativePolicy::Block => api::Policy::Block,
                },
                scope: match seeding.scope {
                    NativeScope::All => api::Scope::All,
                    NativeScope::Followed => api::Scope::Followed,
                },
            }),
            delegates: status
                .delegates
                .into_iter()
                .map(|delegate| api::Delegate {
                    nid: delegate.nid,
                    branches: delegate
                        .branches
                        .into_iter()
                        .map(|(name, oid)| (name.to_string(), oid.to_string()))
                        .collect(),
                })
                .collect(),
            target: status.target.map(|target| api::TargetResult {
                verification: match target.verification {
                    Verification::Verified => api::Verification::Verified,
                    Verification::Failed => api::Verification::Failed,
                },
                error_code: target.error_code.map(error_code),
            }),
        }
    }
}

/// The members that say what state a registration is in, besides
/// `registered`: `added_at` and `pending`.
fn registration(registration: Registration) -> (Option<String>, Option<api::Pending>) {
    match registration {
        Registration::Unregistered => (None, None),
        Registration::Pending {
            requested_at,
            added_at,
            ..
        } => (
            Some(added_at.to_string()),
            Some(api::Pending {
                requested_at: requested_at.to_string(),
                unverified: true,
            }),
        ),
        Registration::Registered {
            added_at,
            restore_requested_at,
        } => (
            Some(added_at.to_string()),
            restore_requested_at.map(|requested_at| api::Pending {
                requested_at: requested_at.to_string(),
                unverified: false,
            }),
        ),
        Registration::Deregistering {
            requested_at,
            cause,
        } => (
            None,
            Some(api::Pending {
                requested_at: requested_at.to_string(),
                unverified: cause == DeregistrationCause::Rejected,
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::str::FromStr as _;

    use registry_api as api;
    use registry_core::{
        Added, DelegateStatus, DeregistrationCause, Error, NativePolicy, NativeScope, Registration,
        Removed, SeedingStatus, Status, TargetStatus, Timestamp, Verification,
    };
    use seed_radicle::{BranchName, Nid, Oid, Rid};
    use serde_json::json;

    use super::{StatusParts, added, error_code, removed};

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    fn reply(value: &impl serde::Serialize) -> serde_json::Value {
        serde_json::to_value(value).expect("serialize")
    }

    fn status(registration: Registration) -> Status {
        Status {
            registration,
            seeding: None,
            delegates: Vec::new(),
            target: None,
            url: None,
        }
    }

    #[test]
    fn add_and_remove_outcomes_keep_their_members() {
        let rid = Rid::from_str(RID).expect("RID");
        let signer = Nid::from_str(NID).expect("NID");
        assert_eq!(
            reply(&added(rid, signer, Added::Requested)),
            json!({"rid": RID, "signer": NID, "registered": false, "added": true})
        );
        assert_eq!(
            reply(&added(rid, signer, Added::AlreadyPending)),
            json!({"rid": RID, "signer": NID, "registered": false, "added": false})
        );
        assert_eq!(
            reply(&added(rid, signer, Added::AlreadyRegistered)),
            json!({"rid": RID, "signer": NID, "registered": true, "added": false})
        );
        assert_eq!(
            reply(&removed(rid, signer, Removed::Deregistering)),
            json!({"rid": RID, "signer": NID, "registered": false, "removed": true})
        );
        assert_eq!(
            reply(&removed(rid, signer, Removed::NotRegistered)),
            json!({"rid": RID, "signer": NID, "registered": false, "removed": false})
        );
    }

    #[test]
    fn every_registration_state_keeps_its_status_members() {
        let nid = Nid::from_str("z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t").expect("NID");
        let added = "2020-01-02T03:04:05Z";
        let requested = "2020-01-03T00:00:00Z";
        let at = |value: &str| value.parse::<Timestamp>().expect("timestamp");
        let cases = [
            (
                Registration::Unregistered,
                json!({"registered": false, "added_at": null, "pending": null}),
            ),
            (
                Registration::Pending {
                    requested_by: nid,
                    requested_at: at(requested),
                    added_at: at(added),
                },
                json!({"registered": false, "added_at": added,
                    "pending": {"requested_at": requested, "unverified": true}}),
            ),
            (
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: None,
                },
                json!({"registered": true, "added_at": added, "pending": null}),
            ),
            (
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: Some(at(requested)),
                },
                json!({"registered": true, "added_at": added,
                    "pending": {"requested_at": requested, "unverified": false}}),
            ),
            (
                Registration::Deregistering {
                    requested_at: at(requested),
                    cause: DeregistrationCause::Removed,
                },
                json!({"registered": false, "added_at": null,
                    "pending": {"requested_at": requested, "unverified": false}}),
            ),
            (
                Registration::Deregistering {
                    requested_at: at(requested),
                    cause: DeregistrationCause::Rejected,
                },
                json!({"registered": false, "added_at": null,
                    "pending": {"requested_at": requested, "unverified": true}}),
            ),
        ];
        for (registration, expected) in cases {
            let name = format!("{registration:?}");
            let mut body =
                serde_json::to_value(StatusParts::from(status(registration))).expect("status");
            for member in ["seeding", "delegates", "target"] {
                body.as_object_mut().expect("status object").remove(member);
            }
            assert_eq!(body, expected, "{name}");
        }
    }

    #[test]
    fn a_status_becomes_the_http_reply_with_its_url() {
        let nid = Nid::from_str(NID).expect("NID");
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let reply = StatusParts::from(Status {
            registration: Registration::Unregistered,
            seeding: Some(SeedingStatus {
                policy: NativePolicy::Block,
                scope: NativeScope::All,
            }),
            delegates: vec![DelegateStatus {
                nid,
                branches: BTreeMap::from([(
                    BranchName::try_from("refs/heads/main").expect("branch"),
                    Oid::from_str(oid).expect("OID"),
                )]),
            }],
            target: Some(TargetStatus {
                verification: Verification::Failed,
                error_code: Some(registry_core::ErrorCode::NotPublic),
            }),
            url: Some("ignored".to_owned()),
        })
        .with_url("https://h/nodes/h/r".to_owned());
        assert_eq!(
            serde_json::to_value(reply).expect("status"),
            json!({
                "registered": false,
                "added_at": null,
                "pending": null,
                "seeding": {"policy": "block", "scope": "all"},
                "delegates": [{"nid": NID, "branches": {"refs/heads/main": oid}}],
                "target": {"verification": "failed", "error_code": "not-public"},
                "url": "https://h/nodes/h/r",
            })
        );
    }

    /// Every library error, one per code.
    fn every_error() -> Vec<Error> {
        let message = String::new;
        vec![
            Error::InvalidOption(message()),
            Error::InvalidInput(message()),
            Error::InvalidJson(message()),
            Error::InvalidSchema(message()),
            Error::InvalidRid(message()),
            Error::InvalidNid(message()),
            Error::InvalidTarget(message()),
            Error::InvalidHost(message()),
            Error::UnsupportedSchema(message()),
            Error::CorruptState(message()),
            Error::LedgerContention(message()),
            Error::LedgerFailed(message()),
            Error::LockFailed(message()),
            Error::UnverifiedAdd(message()),
            Error::ReconciliationPending(message()),
            Error::NotDelegate(message()),
            Error::InspectionUnavailable(message()),
            Error::IdentityInspectionFailed(message()),
            Error::PolicyReadFailed(message()),
            Error::PolicyApplyFailed(message()),
            Error::FetchIncomplete(message()),
            Error::RadicleCommandFailed(message()),
            Error::RadicleCommandTimeout(message()),
            Error::GitCommandFailed(message()),
            Error::Superseded(message()),
            Error::UnsafeStorage(message()),
            Error::StorageFailed(message()),
            Error::OperationFailed(message()),
            Error::Interrupted(message()),
            Error::ContentUnavailable(message()),
            Error::ContentInvalid(message()),
            Error::UnsupportedExternalObjects(message()),
            Error::IdentityMismatch(message()),
            Error::TargetNotInBranch(message()),
            Error::NotPublic(message()),
            Error::Timeout(message()),
        ]
    }

    #[test]
    fn every_library_code_keeps_its_name_and_retryability() {
        let errors = every_error();
        assert_eq!(errors.len() + 4, api::ErrorCode::ALL.len());
        for error in errors {
            let code = error_code(error.code());
            assert_eq!(code.as_str(), error.code().as_str());
            assert_eq!(code.retryable(), error.retryable(), "{code}");
        }
    }
}
