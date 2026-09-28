use crate::state::{Origin, Setup};
use serde::Serialize;
use std::path::PathBuf;

/// Whether `rad artifact` downloads can run now: the artifact daemon answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactDownloads {
    Ready,
    NotRunning,
}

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
/// The final result of a command, whether ready, incomplete or failed.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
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
    /// Each declared tool, for `weforge tools`; omitted elsewhere.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<crate::toolchain::ToolEntry>,
    /// Setup's observation of the artifact daemon; omitted elsewhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_downloads: Option<ArtifactDownloads>,
}
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    pub path: Option<PathBuf>,
    pub rid: Option<Box<String>>,
    pub resume: Option<Box<Resume>>,
    pub recovery: String,
    pub operation: Option<Box<Setup>>,
    pub signal: Option<i32>,
}
impl Error {
    /// Error codes are a closed v1 automation contract.
    /// ```compile_fail
    /// weforge::report::Error::new("invented_code", "invalid contract");
    /// ```
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            path: None,
            rid: None,
            resume: None,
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
            "Setup was interrupted; resume the recorded setup.",
        );
        e.signal = Some(signal);
        e
    }
    pub fn owned(mut self, setup: &Setup) -> Self {
        self.path = Some(setup.path.clone());
        self.operation = Some(Box::new(setup.clone()));
        self
    }
    pub fn with_rid(mut self, rid: impl Into<String>) -> Self {
        self.rid = Some(Box::new(rid.into()));
        self
    }
    pub fn with_resume(mut self, resume: Resume) -> Self {
        self.resume = Some(Box::new(resume));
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
    pub fn report(&self) -> Report {
        let setup = self.operation.as_deref();
        Report {
            schema_version: 1,
            status: if setup.is_some() || self.resume.is_some() {
                "incomplete"
            } else {
                "error"
            }
            .into(),
            path: self.path.clone(),
            rid: setup
                .and_then(|o| o.rid.clone())
                .or_else(|| self.rid.as_deref().cloned()),
            visibility: setup.map(|o| {
                if o.choices.private {
                    "private"
                } else {
                    "public"
                }
                .into()
            }),
            initial_commit: setup.and_then(|o| o.initial_commit.clone()),
            warnings: setup.map(|o| o.warnings.clone()).unwrap_or_default(),
            error: Some(ErrorDetail {
                code: self.code,
                message: sanitize(&format!("{} {}", self.message, self.recovery)),
            }),
            resume: self.resume.as_deref().cloned().or_else(|| {
                setup.map(|o| match o.origin {
                    Origin::Created => Resume {
                        cwd: o.parent.clone(),
                        argv: vec!["weforge".into(), "new".into(), o.name.clone()],
                    },
                    Origin::Adopted => Resume {
                        cwd: o.path.clone(),
                        argv: vec!["weforge".into(), "init".into()],
                    },
                })
            }),
            next_steps: vec![],
            tools: vec![],
            artifact_downloads: None,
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
pub fn render(report: &Report, json: bool) -> String {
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
    if let Some(downloads) = report.artifact_downloads {
        out.push_str(match downloads {
            ArtifactDownloads::Ready => "Artifact downloads: ready\n",
            ArtifactDownloads::NotRunning => "Artifact downloads: not running\n",
        });
    }
    for tool in &report.tools {
        let outcome = match tool.outcome {
            crate::toolchain::ToolOutcome::Reused => "reused",
            crate::toolchain::ToolOutcome::Installed => "installed",
            crate::toolchain::ToolOutcome::Blocked => "blocked",
        };
        match &tool.path {
            Some(path) => out.push_str(&format!(
                "Tool: {} {outcome} {}\n",
                tool.name,
                sanitize(&path.display().to_string())
            )),
            None => out.push_str(&format!("Tool: {} {outcome}\n", tool.name)),
        }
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
            let error = Error::new(*code, "test");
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
