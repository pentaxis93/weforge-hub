use serde::Serialize;
use thiserror::Error;

use crate::ReconcileReport;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    InvalidOption,
    InvalidInput,
    InvalidJson,
    InvalidSchema,
    InvalidRid,
    InvalidNid,
    InvalidTarget,
    InvalidHost,
    UnsupportedSchema,
    CorruptState,
    LedgerContention,
    LedgerFailed,
    LockFailed,
    UnverifiedAdd,
    ReconciliationPending,
    NotDelegate,
    InspectionUnavailable,
    IdentityInspectionFailed,
    PolicyReadFailed,
    PolicyApplyFailed,
    FetchIncomplete,
    RadicleCommandFailed,
    RadicleCommandTimeout,
    GitCommandFailed,
    Superseded,
    UnsafeStorage,
    StorageFailed,
    OperationFailed,
    Interrupted,
    ContentUnavailable,
    ContentInvalid,
    UnsupportedExternalObjects,
    IdentityMismatch,
    TargetNotInBranch,
    NotPublic,
    Timeout,
}

impl ErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidOption => "invalid-option",
            Self::InvalidInput => "invalid-input",
            Self::InvalidJson => "invalid-json",
            Self::InvalidSchema => "invalid-schema",
            Self::InvalidRid => "invalid-rid",
            Self::InvalidNid => "invalid-nid",
            Self::InvalidTarget => "invalid-target",
            Self::InvalidHost => "invalid-host",
            Self::UnsupportedSchema => "unsupported-schema",
            Self::CorruptState => "corrupt-state",
            Self::LedgerContention => "ledger-contention",
            Self::LedgerFailed => "ledger-failed",
            Self::LockFailed => "lock-failed",
            Self::UnverifiedAdd => "unverified-add",
            Self::ReconciliationPending => "reconciliation-pending",
            Self::NotDelegate => "not-delegate",
            Self::InspectionUnavailable => "inspection-unavailable",
            Self::IdentityInspectionFailed => "identity-inspection-failed",
            Self::PolicyReadFailed => "policy-read-failed",
            Self::PolicyApplyFailed => "policy-apply-failed",
            Self::FetchIncomplete => "fetch-incomplete",
            Self::RadicleCommandFailed => "radicle-command-failed",
            Self::RadicleCommandTimeout => "radicle-command-timeout",
            Self::GitCommandFailed => "git-command-failed",
            Self::Superseded => "superseded",
            Self::UnsafeStorage => "unsafe-storage",
            Self::StorageFailed => "storage-failed",
            Self::OperationFailed => "operation-failed",
            Self::Interrupted => "interrupted",
            Self::ContentUnavailable => "content-unavailable",
            Self::ContentInvalid => "content-invalid",
            Self::UnsupportedExternalObjects => "unsupported-external-objects",
            Self::IdentityMismatch => "identity-mismatch",
            Self::TargetNotInBranch => "target-not-in-branch",
            Self::NotPublic => "not-public",
            Self::Timeout => "timeout",
        }
    }
}

macro_rules! errors {
    ($($variant:ident => $code:ident),+ $(,)?) => {
        #[derive(Clone, Debug, Error, PartialEq, Eq)]
        pub enum Error {
            $(
                #[error("{0}")]
                $variant(String),
            )+
            /// A stopping failure that ended reconciliation after it selected
            /// its pending work. `report` holds the outcomes produced before
            /// the stop; its totals count every request not reached as
            /// pending. The code, message and retryability are those of
            /// `error`.
            #[error("{error}")]
            Stopped {
                error: Box<Error>,
                report: ReconcileReport,
            },
        }

        impl Error {
            #[must_use]
            pub fn code(&self) -> ErrorCode {
                match self {
                    $(Self::$variant(_) => ErrorCode::$code,)+
                    Self::Stopped { error, .. } => error.code(),
                }
            }
        }
    };
}

errors! {
    InvalidOption => InvalidOption,
    InvalidInput => InvalidInput,
    InvalidJson => InvalidJson,
    InvalidSchema => InvalidSchema,
    InvalidRid => InvalidRid,
    InvalidNid => InvalidNid,
    InvalidTarget => InvalidTarget,
    InvalidHost => InvalidHost,
    UnsupportedSchema => UnsupportedSchema,
    CorruptState => CorruptState,
    LedgerContention => LedgerContention,
    LedgerFailed => LedgerFailed,
    LockFailed => LockFailed,
    UnverifiedAdd => UnverifiedAdd,
    ReconciliationPending => ReconciliationPending,
    NotDelegate => NotDelegate,
    InspectionUnavailable => InspectionUnavailable,
    IdentityInspectionFailed => IdentityInspectionFailed,
    PolicyReadFailed => PolicyReadFailed,
    PolicyApplyFailed => PolicyApplyFailed,
    FetchIncomplete => FetchIncomplete,
    RadicleCommandFailed => RadicleCommandFailed,
    RadicleCommandTimeout => RadicleCommandTimeout,
    GitCommandFailed => GitCommandFailed,
    Superseded => Superseded,
    UnsafeStorage => UnsafeStorage,
    StorageFailed => StorageFailed,
    OperationFailed => OperationFailed,
    Interrupted => Interrupted,
    ContentUnavailable => ContentUnavailable,
    ContentInvalid => ContentInvalid,
    UnsupportedExternalObjects => UnsupportedExternalObjects,
    IdentityMismatch => IdentityMismatch,
    TargetNotInBranch => TargetNotInBranch,
    NotPublic => NotPublic,
    Timeout => Timeout,
}

impl Error {
    #[must_use]
    pub fn retryable(&self) -> bool {
        matches!(
            self.code(),
            ErrorCode::LedgerContention
                | ErrorCode::LedgerFailed
                | ErrorCode::LockFailed
                | ErrorCode::UnverifiedAdd
                | ErrorCode::ReconciliationPending
                | ErrorCode::InspectionUnavailable
                | ErrorCode::IdentityInspectionFailed
                | ErrorCode::PolicyReadFailed
                | ErrorCode::PolicyApplyFailed
                | ErrorCode::FetchIncomplete
                | ErrorCode::RadicleCommandFailed
                | ErrorCode::RadicleCommandTimeout
                | ErrorCode::GitCommandFailed
                | ErrorCode::Superseded
                | ErrorCode::StorageFailed
                | ErrorCode::OperationFailed
                | ErrorCode::Interrupted
        )
    }
}
