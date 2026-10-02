//! Error codes: the closed set a conforming server emits, and what a client
//! reads, which may be a code its version does not know.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! codes {
    ($($variant:ident => $text:literal),+ $(,)?) => {
        /// A code a conforming server emits: the registry contract's closed
        /// codes and the API's own `invalid-request`, `invalid-challenge`,
        /// `bad-signature` and `busy`. Each has the HTTP status and
        /// retryability the contract's table gives it.
        ///
        /// A server builds error replies and target results only from these,
        /// so it cannot emit an unlisted code. Reading one is strict; a
        /// client reads [`ReceivedCode`] instead.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $($variant,)+
        }

        impl ErrorCode {
            /// Every code, in the contract's order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The code as it appears on the wire.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }
    };
}

codes! {
    InvalidRequest => "invalid-request",
    InvalidChallenge => "invalid-challenge",
    BadSignature => "bad-signature",
    Busy => "busy",
    InvalidOption => "invalid-option",
    InvalidInput => "invalid-input",
    InvalidJson => "invalid-json",
    InvalidSchema => "invalid-schema",
    InvalidRid => "invalid-rid",
    InvalidNid => "invalid-nid",
    InvalidTarget => "invalid-target",
    InvalidHost => "invalid-host",
    UnsupportedSchema => "unsupported-schema",
    CorruptState => "corrupt-state",
    LedgerContention => "ledger-contention",
    LedgerFailed => "ledger-failed",
    LockFailed => "lock-failed",
    UnverifiedAdd => "unverified-add",
    ReconciliationPending => "reconciliation-pending",
    NotDelegate => "not-delegate",
    InspectionUnavailable => "inspection-unavailable",
    IdentityInspectionFailed => "identity-inspection-failed",
    PolicyReadFailed => "policy-read-failed",
    PolicyApplyFailed => "policy-apply-failed",
    FetchIncomplete => "fetch-incomplete",
    RadicleCommandFailed => "radicle-command-failed",
    RadicleCommandTimeout => "radicle-command-timeout",
    GitCommandFailed => "git-command-failed",
    Superseded => "superseded",
    UnsafeStorage => "unsafe-storage",
    StorageFailed => "storage-failed",
    OperationFailed => "operation-failed",
    Interrupted => "interrupted",
    ContentUnavailable => "content-unavailable",
    ContentInvalid => "content-invalid",
    UnsupportedExternalObjects => "unsupported-external-objects",
    IdentityMismatch => "identity-mismatch",
    TargetNotInBranch => "target-not-in-branch",
    NotPublic => "not-public",
    Timeout => "timeout",
}

impl ErrorCode {
    /// Whether the request may succeed when repeated: `invalid-challenge`
    /// with a new challenge, and the registry contract's retryable codes.
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(
            self,
            Self::InvalidChallenge
                | Self::Busy
                | Self::LedgerContention
                | Self::LedgerFailed
                | Self::LockFailed
                | Self::UnverifiedAdd
                | Self::ReconciliationPending
                | Self::InspectionUnavailable
                | Self::IdentityInspectionFailed
                | Self::PolicyReadFailed
                | Self::PolicyApplyFailed
                | Self::FetchIncomplete
                | Self::RadicleCommandFailed
                | Self::RadicleCommandTimeout
                | Self::GitCommandFailed
                | Self::Superseded
                | Self::StorageFailed
                | Self::OperationFailed
                | Self::Interrupted
        )
    }

    /// The HTTP status an error reply with this code carries. An unrouted
    /// path or method is the exception: `invalid-request` with `404` or
    /// `405`.
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Self::InvalidRequest | Self::InvalidRid | Self::InvalidTarget => 400,
            Self::InvalidChallenge | Self::BadSignature => 401,
            Self::NotDelegate => 403,
            Self::UnverifiedAdd | Self::ReconciliationPending => 409,
            code if code.retryable() => 503,
            _ => 500,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A code that is not one of [`ErrorCode::ALL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownCode;

impl fmt::Display for UnknownCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("unknown registry error code")
    }
}

impl std::error::Error for UnknownCode {}

impl FromStr for ErrorCode {
    type Err = UnknownCode;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|code| code.as_str() == value)
            .ok_or(UnknownCode)
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// A code as a client reads it, in `error.code` or `target.error_code`.
/// Codes are open: a server may add one within `/registry/v1`, so a code
/// this version does not know is kept, not refused.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReceivedCode {
    Known(ErrorCode),
    Unknown(String),
}

impl ReceivedCode {
    /// The code as it appeared on the wire.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Known(code) => code.as_str(),
            Self::Unknown(code) => code,
        }
    }

    /// The code, when this version knows it.
    #[must_use]
    pub const fn known(&self) -> Option<ErrorCode> {
        match self {
            Self::Known(code) => Some(*code),
            Self::Unknown(_) => None,
        }
    }
}

impl From<ErrorCode> for ReceivedCode {
    fn from(code: ErrorCode) -> Self {
        Self::Known(code)
    }
}

impl From<&str> for ReceivedCode {
    fn from(code: &str) -> Self {
        code.parse()
            .map_or_else(|_| Self::Unknown(code.to_owned()), Self::Known)
    }
}

impl PartialEq<ErrorCode> for ReceivedCode {
    fn eq(&self, other: &ErrorCode) -> bool {
        self.known() == Some(*other)
    }
}

impl fmt::Display for ReceivedCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for ReceivedCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReceivedCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from(String::deserialize(deserializer)?.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorCode, ReceivedCode};

    #[test]
    fn every_code_has_the_contracts_status_and_retryability() {
        let rows: [(u16, bool, &[&str]); 7] = [
            (
                400,
                false,
                &["invalid-request", "invalid-rid", "invalid-target"],
            ),
            (401, true, &["invalid-challenge"]),
            (401, false, &["bad-signature"]),
            (403, false, &["not-delegate"]),
            (409, true, &["unverified-add", "reconciliation-pending"]),
            (
                503,
                true,
                &[
                    "busy",
                    "ledger-contention",
                    "ledger-failed",
                    "lock-failed",
                    "inspection-unavailable",
                    "identity-inspection-failed",
                    "policy-read-failed",
                    "policy-apply-failed",
                    "fetch-incomplete",
                    "radicle-command-failed",
                    "radicle-command-timeout",
                    "git-command-failed",
                    "superseded",
                    "storage-failed",
                    "operation-failed",
                    "interrupted",
                ],
            ),
            (
                500,
                false,
                &[
                    "invalid-option",
                    "invalid-input",
                    "invalid-json",
                    "invalid-schema",
                    "invalid-nid",
                    "invalid-host",
                    "unsupported-schema",
                    "corrupt-state",
                    "unsafe-storage",
                    "content-unavailable",
                    "content-invalid",
                    "unsupported-external-objects",
                    "identity-mismatch",
                    "target-not-in-branch",
                    "not-public",
                    "timeout",
                ],
            ),
        ];
        let mut listed = 0;
        for (status, retryable, codes) in rows {
            for text in codes {
                let code: ErrorCode = text.parse().expect("a known code");
                assert_eq!(code.as_str(), *text);
                assert_eq!(
                    (code.http_status(), code.retryable()),
                    (status, retryable),
                    "{text}"
                );
                listed += 1;
            }
        }
        assert_eq!(listed, ErrorCode::ALL.len());
    }

    #[test]
    fn codes_are_json_strings_and_a_server_cannot_read_an_unknown_one() {
        for code in ErrorCode::ALL {
            let value = serde_json::to_value(code).expect("serialize");
            assert_eq!(value, serde_json::json!(code.as_str()));
            assert_eq!(
                serde_json::from_value::<ErrorCode>(value).expect("read"),
                *code
            );
        }
        assert!(serde_json::from_value::<ErrorCode>(serde_json::json!("teapot")).is_err());
        assert!("Not-Delegate".parse::<ErrorCode>().is_err());
    }

    #[test]
    fn a_client_keeps_an_unknown_code() {
        let read = |text: &str| {
            serde_json::from_value::<ReceivedCode>(serde_json::json!(text)).expect("read")
        };
        assert_eq!(
            read("not-delegate"),
            ReceivedCode::Known(ErrorCode::NotDelegate)
        );
        assert_eq!(read("not-delegate"), ErrorCode::NotDelegate);
        let unknown = read("teapot");
        assert_eq!(unknown, ReceivedCode::Unknown("teapot".to_owned()));
        assert_eq!(unknown.known(), None);
        assert_eq!(unknown.as_str(), "teapot");
        assert_eq!(
            serde_json::to_value(&unknown).expect("serialize"),
            serde_json::json!("teapot")
        );
        assert!(serde_json::from_value::<ReceivedCode>(serde_json::json!(1)).is_err());
    }
}
