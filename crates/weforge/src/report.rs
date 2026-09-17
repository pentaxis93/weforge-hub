use crate::state::{Operation, Origin};
use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidInput,
    PublicUnavailable,
    ExistingPath,
    NotGit,
    UnownedRepository,
    ChoiceConflict,
    MissingPrerequisite,
    UnsupportedEnvironment,
    CredentialRequired,
    StartupUnavailable,
    InitialCommitRequired,
    PathConflict,
    StateConflict,
    Busy,
    ToolFailed,
    Interrupted,
    ProfilePartial,
    UnlockRequired,
    NodeUnavailable,
    UnverifiedEnvironment,
    UnownedRadicleRepository,
    ToolVerificationFailed,
}
impl ErrorCode {
    pub const ALL: &'static [Self] = &[
        Self::InvalidInput,
        Self::PublicUnavailable,
        Self::ExistingPath,
        Self::NotGit,
        Self::UnownedRepository,
        Self::ChoiceConflict,
        Self::MissingPrerequisite,
        Self::UnsupportedEnvironment,
        Self::CredentialRequired,
        Self::StartupUnavailable,
        Self::InitialCommitRequired,
        Self::PathConflict,
        Self::StateConflict,
        Self::Busy,
        Self::ToolFailed,
        Self::Interrupted,
        Self::ProfilePartial,
        Self::UnlockRequired,
        Self::NodeUnavailable,
        Self::UnverifiedEnvironment,
        Self::UnownedRadicleRepository,
        Self::ToolVerificationFailed,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::PublicUnavailable => "public_unavailable",
            Self::ExistingPath => "existing_path",
            Self::NotGit => "not_git",
            Self::UnownedRepository => "unowned_repository",
            Self::ChoiceConflict => "choice_conflict",
            Self::MissingPrerequisite => "missing_prerequisite",
            Self::UnsupportedEnvironment => "unsupported_environment",
            Self::CredentialRequired => "credential_required",
            Self::StartupUnavailable => "startup_unavailable",
            Self::InitialCommitRequired => "initial_commit_required",
            Self::PathConflict => "path_conflict",
            Self::StateConflict => "state_conflict",
            Self::Busy => "busy",
            Self::ToolFailed => "tool_failed",
            Self::Interrupted => "interrupted",
            Self::ProfilePartial => "profile_partial",
            Self::UnlockRequired => "unlock_required",
            Self::NodeUnavailable => "node_unavailable",
            Self::UnverifiedEnvironment => "unverified_environment",
            Self::UnownedRadicleRepository => "unowned_radicle_repository",
            Self::ToolVerificationFailed => "tool_verification_failed",
        }
    }
}
impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
impl PartialEq<&str> for ErrorCode {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ErrorDetail {
    pub code: ErrorCode,
    pub message: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Resume {
    pub cwd: PathBuf,
    pub argv: Vec<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Ready {
    pub schema_version: u32,
    pub status: String,
    pub path: Option<PathBuf>,
    pub rid: Option<String>,
    pub visibility: Option<String>,
    pub initial_commit: Option<String>,
    pub warnings: Vec<String>,
    pub error: Option<ErrorDetail>,
    pub resume: Option<Resume>,
    pub next_steps: Vec<String>,
}
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct SetupError {
    pub code: ErrorCode,
    pub message: String,
    pub path: Option<PathBuf>,
    pub recovery: String,
    pub operation: Option<Box<Operation>>,
    pub signal: Option<i32>,
}
impl SetupError {
    /// Error codes are a closed v1 automation contract.
    /// ```compile_fail
    /// weforge::report::SetupError::new("invented_code", "invalid contract");
    /// ```
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            path: None,
            recovery: "Correct the reported problem, then rerun the command.".into(),
            operation: None,
            signal: None,
        }
    }
    pub fn interrupted() -> Self {
        Self::signal(libc::SIGINT)
    }
    pub fn signal(signal: i32) -> Self {
        let mut e = Self::new(
            crate::report::ErrorCode::Interrupted,
            "Setup was interrupted; resume the recorded operation.",
        );
        e.signal = Some(signal);
        e
    }
    pub fn owned(mut self, op: &Operation) -> Self {
        self.path = Some(op.path.clone());
        self.operation = Some(Box::new(op.clone()));
        self
    }
    pub fn exit_code(&self) -> i32 {
        match self.signal {
            Some(s) => 128 + s,
            None => match self.code.as_str() {
                "invalid_input" | "credential_required" => 2,
                _ => 1,
            },
        }
    }
    pub fn report(&self) -> Ready {
        let op = self.operation.as_deref();
        Ready {
            schema_version: 1,
            status: if op.is_some() { "incomplete" } else { "error" }.into(),
            path: self.path.clone(),
            rid: op.and_then(|o| o.rid.clone()),
            visibility: op.map(|o| {
                if o.policy.private {
                    "private"
                } else {
                    "public"
                }
                .into()
            }),
            initial_commit: op.and_then(|o| o.initial_commit.clone()),
            warnings: op.map(|o| o.warnings.clone()).unwrap_or_default(),
            error: Some(ErrorDetail {
                code: self.code,
                message: sanitize(&format!("{} {}", self.message, self.recovery)),
            }),
            resume: op.map(|o| match o.origin {
                Origin::Created => Resume {
                    cwd: o.parent.clone(),
                    argv: vec!["weforge".into(), "new".into(), o.name.clone()],
                },
                Origin::Adopted => Resume {
                    cwd: o.path.clone(),
                    argv: vec!["weforge".into(), "init".into()],
                },
            }),
            next_steps: vec![],
        }
    }
}
pub fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
pub fn render(report: &Ready, json: bool) -> String {
    if json {
        return serde_json::to_string(report).expect("result contains only JSON-safe values");
    }
    let mut out = format!("Status: {}\n", report.status);
    if let Some(p) = &report.path {
        out.push_str(&format!("Path: {}\n", sanitize(&p.display().to_string())));
    }
    if let Some(v) = &report.visibility {
        out.push_str(&format!(
            "Visibility: {}\n",
            if v == "private" { "Private" } else { "Public" }
        ));
    }
    if let Some(rid) = &report.rid {
        out.push_str(&format!("RID: {}\n", sanitize(rid)));
    }
    for step in &report.next_steps {
        out.push_str(&format!("Next: {}\n", sanitize(step)));
    }
    for warning in &report.warnings {
        out.push_str(&format!("Warning: {}\n", sanitize(warning)));
    }
    if let Some(e) = &report.error {
        out.push_str(&format!("{}: {}\n", e.code, e.message));
    }
    if let Some(r) = &report.resume {
        out.push_str(&format!(
            "Resume: cd {} && {}\n",
            shell_quote(&r.cwd.to_string_lossy()),
            r.argv
                .iter()
                .map(|s| shell_quote(s))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    out
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    #[test]
    fn codes_round_trip_and_unknown_codes_are_rejected() {
        for code in ErrorCode::ALL {
            let error = SetupError::new(*code, "test");
            let json = serde_json::to_value(error.report()).unwrap();
            assert_eq!(json["error"]["code"], code.as_str());
            assert_eq!(
                serde_json::from_value::<ErrorCode>(json["error"]["code"].clone()).unwrap(),
                *code
            );
        }
        assert!(serde_json::from_str::<ErrorCode>("\"invented_code\"").is_err());
    }
}
