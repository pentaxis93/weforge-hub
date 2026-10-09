use crate::state::{Origin, Setup};
use conventions::Exit;
use serde::Serialize;
use std::fmt::Write as _;
use std::path::PathBuf;

/// How `weforge init` ended, in `git init`'s terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Initialized,
    Reinitialized,
}

/// Whether `rad artifact` downloads can run now: the artifact daemon answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactDownloads {
    Ready,
    NotRunning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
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
    UnsupportedRepository,
    PermissionDenied,
}
impl ErrorCode {
    #[cfg(test)]
    pub(crate) const ALL: &'static [Self] = &[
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
        Self::UnsupportedRepository,
        Self::PermissionDenied,
    ];
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid-input",
            Self::PublicUnavailable => "public-unavailable",
            Self::ExistingPath => "existing-path",
            Self::NotGit => "not-git",
            Self::UnownedRepository => "unowned-repository",
            Self::ChoiceConflict => "choice-conflict",
            Self::MissingPrerequisite => "missing-prerequisite",
            Self::UnsupportedEnvironment => "unsupported-environment",
            Self::CredentialRequired => "credential-required",
            Self::StartupUnavailable => "startup-unavailable",
            Self::InitialCommitRequired => "initial-commit-required",
            Self::PathConflict => "path-conflict",
            Self::StateConflict => "state-conflict",
            Self::Busy => "busy",
            Self::ToolFailed => "tool-failed",
            Self::Interrupted => "interrupted",
            Self::ProfilePartial => "profile-partial",
            Self::UnlockRequired => "unlock-required",
            Self::NodeUnavailable => "node-unavailable",
            Self::UnverifiedEnvironment => "unverified-environment",
            Self::UnownedRadicleRepository => "unowned-radicle-repository",
            Self::ToolVerificationFailed => "tool-verification-failed",
            Self::UnsupportedRepository => "unsupported-repository",
            Self::PermissionDenied => "permission-denied",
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
pub(crate) struct ErrorDetail {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Resume {
    pub cwd: PathBuf,
    pub argv: Vec<String>,
}
/// The final result of a command, whether ready, incomplete or failed.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub(crate) schema_version: u32,
    pub status: String,
    pub path: Option<PathBuf>,
    pub rid: Option<String>,
    pub visibility: Option<String>,
    pub initial_commit: Option<String>,
    pub warnings: Vec<String>,
    pub(crate) error: Option<ErrorDetail>,
    pub resume: Option<Resume>,
    pub next_steps: Vec<String>,
    /// Each declared tool, for `weforge tools`; omitted elsewhere.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<crate::toolchain::ToolEntry>,
    /// Setup's observation of the artifact daemon; omitted elsewhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_downloads: Option<ArtifactDownloads>,
    /// `init`'s outcome; the text report names it, the JSON report does not.
    #[serde(skip)]
    pub outcome: Option<Outcome>,
}
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    // Optional context stays small in every Result that carries Error.
    pub(crate) path: Option<Box<PathBuf>>,
    #[expect(
        clippy::box_collection,
        reason = "Boxing optional context keeps Error small for every Result that carries it"
    )]
    pub(crate) rid: Option<Box<String>>,
    pub(crate) resume: Option<Box<Resume>>,
    pub recovery: String,
    pub(crate) operation: Option<Box<Setup>>,
    pub warnings: Vec<String>,
}
impl Error {
    /// Error codes are a closed v1 automation contract.
    /// ```compile_fail
    /// weforge::report::Error::new("invented-code", "invalid contract");
    /// ```
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            warnings: Vec::new(),
            path: None,
            rid: None,
            resume: None,
            recovery: "Correct the reported problem, then rerun the command.".into(),
            operation: None,
        }
    }
    /// The command was asked to stop. The signal that asked ends it, so the
    /// error carries no exit status of its own.
    #[must_use]
    pub fn interrupted() -> Self {
        Self::new(
            crate::report::ErrorCode::Interrupted,
            "Setup was interrupted; resume the recorded setup.",
        )
    }
    pub(crate) fn owned(mut self, setup: &Setup) -> Self {
        self.path = Some(Box::new(setup.path.clone()));
        self.operation = Some(Box::new(setup.clone()));
        self
    }
    pub(crate) fn with_path(mut self, path: PathBuf) -> Self {
        self.path = Some(Box::new(path));
        self
    }
    pub(crate) fn with_rid(mut self, rid: impl Into<String>) -> Self {
        self.rid = Some(Box::new(rid.into()));
        self
    }
    pub(crate) fn with_resume(mut self, resume: Resume) -> Self {
        self.resume = Some(Box::new(resume));
        self
    }
    /// How a command that fails with this error exits: 2 for the codes
    /// that say the invocation cannot be acted on as given, and 1 otherwise.
    #[must_use]
    pub fn exit(&self) -> Exit {
        match self.code {
            ErrorCode::InvalidInput | ErrorCode::CredentialRequired => Exit::Usage,
            _ => Exit::Failed,
        }
    }
    #[must_use]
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
            path: self.path.as_deref().cloned(),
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
            warnings: setup.map_or_else(|| self.warnings.clone(), |o| o.warnings.clone()),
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
            outcome: None,
        }
    }
}
#[must_use]
pub fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}
#[must_use]
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
/// Render the report as text or JSON. A report that cannot be encoded as JSON
/// renders as an error report; a caller that exits with the report's status
/// uses [`render_with_exit`], which also gives the exit that error needs.
#[must_use]
pub fn render(report: &Report, json: bool) -> String {
    render_with_exit(report, json, Exit::Done).0
}

/// Render the report and preserve the command's exit unless JSON encoding fails.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "the JSON, init and general report forms are rendered together"
)]
pub fn render_with_exit(report: &Report, json: bool, exit: Exit) -> (String, Exit) {
    if json {
        return if let Ok(text) = serde_json::to_string(report) {
            (text, exit)
        } else {
            let mut error = Error::new(
                ErrorCode::StateConflict,
                "The result could not be encoded as JSON, for example because a path is not valid UTF-8.",
            );
            error.recovery =
                "The command may have completed; inspect its target before running it again."
                    .into();
            (unencodable(&error), error.exit())
        };
    }
    if let (Some(outcome), Some(path), Some(rid)) = (report.outcome, &report.path, &report.rid) {
        let mut out = String::new();
        for warning in &report.warnings {
            let _ = writeln!(out, "warning: {}", sanitize(warning));
        }
        let _ = writeln!(
            out,
            "{} in {} ({})",
            match outcome {
                Outcome::Initialized => "Initialized WeForge project",
                Outcome::Reinitialized => "Reinitialized existing WeForge project",
            },
            sanitize(&path.display().to_string()),
            sanitize(rid)
        );
        if let Some(downloads) = report.artifact_downloads {
            out.push_str(match downloads {
                ArtifactDownloads::Ready => "Artifact downloads: ready\n",
                ArtifactDownloads::NotRunning => "Artifact downloads: not running\n",
            });
        }
        for step in &report.next_steps {
            let _ = writeln!(out, "Next: {}", sanitize(step));
        }
        return (out, exit);
    }
    let mut out = format!("Status: {}\n", report.status);
    // Writing to a String cannot fail.
    if let Some(p) = &report.path {
        let _ = writeln!(out, "Path: {}", sanitize(&p.display().to_string()));
    }
    if let Some(v) = &report.visibility {
        let _ = writeln!(
            out,
            "Visibility: {}",
            if v == "private" { "Private" } else { "Public" }
        );
    }
    if let Some(rid) = &report.rid {
        let _ = writeln!(out, "RID: {}", sanitize(rid));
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
            Some(path) => {
                let _ = writeln!(
                    out,
                    "Tool: {} {outcome} {}",
                    tool.name,
                    sanitize(&path.display().to_string())
                );
            }
            None => {
                let _ = writeln!(out, "Tool: {} {outcome}", tool.name);
            }
        }
    }
    for step in &report.next_steps {
        let _ = writeln!(out, "Next: {}", sanitize(step));
    }
    for warning in &report.warnings {
        let _ = writeln!(out, "warning: {}", sanitize(warning));
    }
    if let Some(e) = &report.error {
        let _ = writeln!(out, "{}: {}", e.code, e.message);
    }
    if let Some(r) = &report.resume {
        let _ = writeln!(
            out,
            "Resume: cd {} && {}",
            shell_quote(&r.cwd.to_string_lossy()),
            r.argv
                .iter()
                .map(|s| shell_quote(s))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    (out, exit)
}

/// The JSON report of `error`, built only from strings so that it always encodes.
fn unencodable(error: &Error) -> String {
    serde_json::json!({
        "schema_version": 1,
        "status": "error",
        "path": null,
        "rid": null,
        "visibility": null,
        "initial_commit": null,
        "warnings": [],
        "error": {
            "code": error.code.as_str(),
            "message": sanitize(&format!("{} {}", error.message, error.recovery))
        },
        "resume": null,
        "next_steps": []
    })
    .to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod contract_tests {
    use super::*;

    #[test]
    fn unencodable_report_prints_state_conflict_and_exits_with_its_failure() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let mut report = Error::new(ErrorCode::StateConflict, "test").report();
        report.status = "ready".into();
        report.error = None;
        report.path = Some(PathBuf::from(OsStr::from_bytes(b"/tmp/\xff")));

        let mut expected = Error::new(ErrorCode::StateConflict, "test").report();
        expected.status = "error".into();
        expected.error = Some(ErrorDetail {
            code: ErrorCode::StateConflict,
            message: "The result could not be encoded as JSON, for example because a path \
                      is not valid UTF-8. The command may have completed; inspect its target \
                      before running it again."
                .into(),
        });
        let expected = serde_json::to_value(expected).unwrap();

        for original_exit in [Exit::Done, Exit::Usage] {
            let (text, exit) = render_with_exit(&report, true, original_exit);
            let output: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(output["status"], "error");
            assert_eq!(output["error"]["code"], "state-conflict");
            assert_eq!(output, expected);
            assert_eq!(exit, Exit::Failed);
        }
    }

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
        assert!(serde_json::from_str::<ErrorCode>("\"invented-code\"").is_err());
    }

    #[test]
    fn every_code_is_kebab_case() {
        for code in ErrorCode::ALL {
            assert!(conventions::code::is_kebab(code.as_str()), "{code}");
        }
        assert_eq!(ErrorCode::ALL.len(), 24);
    }

    #[test]
    fn only_invalid_input_and_credential_required_exit_two() {
        for code in ErrorCode::ALL {
            let expected = match code {
                ErrorCode::InvalidInput | ErrorCode::CredentialRequired => Exit::Usage,
                _ => Exit::Failed,
            };
            assert_eq!(Error::new(*code, "test").exit(), expected, "{code}");
        }
    }
}
