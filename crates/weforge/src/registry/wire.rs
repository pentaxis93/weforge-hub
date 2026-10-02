//! Exact registry request text and strict, bounded response classification.

use std::{collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, de::DeserializeOwned};

pub const NAMESPACE: &str = "registry-v1@weforge.build";
pub(crate) const SCHEME: &str = "WeForge-SSHSIG";
pub(crate) const MAX_AUTHORIZATION_BYTES: usize = 2048;
pub const MAX_BODY_BYTES: usize = 16 * 1024;
pub const MAX_STATUS_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Add,
    Remove,
}

impl Action {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Challenge([u8; 32]);

impl Challenge {
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for Challenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for Challenge {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() != 64 {
            return Err(());
        }
        let digit = |byte| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let mut bytes = [0; 32];
        for (index, pair) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            bytes[index] = (digit(pair[0]).ok_or(())? << 4) | digit(pair[1]).ok_or(())?;
        }
        Ok(Self(bytes))
    }
}

#[must_use]
pub fn signed_text(host: &str, action: Action, rid: &str, challenge: &Challenge) -> Vec<u8> {
    format!(
        "weforge-registry-v1\nhost {host}\naction {}\nrid {rid}\nchallenge {challenge}\n",
        action.as_str()
    )
    .into_bytes()
}

#[must_use]
pub fn authorization(challenge: &Challenge, signature_base64: &str) -> Option<String> {
    let header = format!("{SCHEME} challenge=\"{challenge}\", signature=\"{signature_base64}\"");
    (header.len() <= MAX_AUTHORIZATION_BYTES).then_some(header)
}

#[must_use]
pub fn status_query(creator_nid: &str, branch: &str, initial_commit: &str) -> String {
    form_urlencoded::Serializer::new(String::new())
        .append_pair("creator_nid", creator_nid)
        .append_pair("branch", branch)
        .append_pair("initial_commit", initial_commit)
        .finish()
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub listed: bool,
    #[serde(deserialize_with = "nullable")]
    pub added_at: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub pending: Option<Pending>,
    #[serde(deserialize_with = "nullable")]
    pub seeding: Option<Seeding>,
    pub delegates: Vec<Delegate>,
    #[serde(deserialize_with = "nullable")]
    pub target: Option<TargetResult>,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pending {
    pub requested_at: String,
    pub unverified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seeding {
    pub policy: SeedingPolicy,
    pub scope: SeedingScope,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeedingPolicy {
    Allow,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeedingScope {
    All,
    Followed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegate {
    pub nid: String,
    pub branches: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetResult {
    pub verification: Verification,
    #[serde(deserialize_with = "nullable")]
    pub error_code: Option<PredicateCode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verification {
    Verified,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PredicateCode {
    ContentUnavailable,
    ContentInvalid,
    UnsupportedExternalObjects,
    IdentityMismatch,
    TargetNotInBranch,
    NotPublic,
    Timeout,
    UnsafeStorage,
    IdentityInspectionFailed,
    GitCommandFailed,
    OperationFailed,
}

impl PredicateCode {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ContentUnavailable => "content-unavailable",
            Self::ContentInvalid => "content-invalid",
            Self::UnsupportedExternalObjects => "unsupported-external-objects",
            Self::IdentityMismatch => "identity-mismatch",
            Self::TargetNotInBranch => "target-not-in-branch",
            Self::NotPublic => "not-public",
            Self::Timeout => "timeout",
            Self::UnsafeStorage => "unsafe-storage",
            Self::IdentityInspectionFailed => "identity-inspection-failed",
            Self::GitCommandFailed => "git-command-failed",
            Self::OperationFailed => "operation-failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Added {
    pub added: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Removed {
    pub removed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply<T> {
    Ok(T),
    Rechallenge,
    Wait { code: String },
    Refused { code: String, message: String },
    Broken { detail: String },
    Transport { detail: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChallengeBody {
    challenge: String,
    expires_in: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddBody {
    rid: String,
    signer: String,
    listed: bool,
    added: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveBody {
    rid: String,
    signer: String,
    listed: bool,
    removed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorBody {
    error: ErrorFields,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorFields {
    code: String,
    message: String,
    retryable: bool,
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

fn parse<T: DeserializeOwned>(body: &[u8], cap: usize) -> Result<T, ()> {
    if body.len() > cap {
        return Err(());
    }
    serde_json::from_slice(body).map_err(|_| ())
}

fn broken<T>(detail: &str) -> Reply<T> {
    Reply::Broken {
        detail: detail.to_owned(),
    }
}

#[must_use]
pub fn classify_challenge(status: u16, body: &[u8]) -> Reply<Challenge> {
    if status != 201 {
        return classify_non_success(status, body);
    }
    let Ok(response) = parse::<ChallengeBody>(body, MAX_BODY_BYTES) else {
        return broken("Malformed registry challenge response");
    };
    match response.challenge.parse() {
        Ok(challenge) if response.expires_in > 0 => Reply::Ok(challenge),
        _ => broken("Invalid registry challenge response"),
    }
}

#[must_use]
pub fn classify_add(status: u16, body: &[u8], rid: &str, signer: &str) -> Reply<Added> {
    if status != 200 {
        return classify_non_success(status, body);
    }
    let Ok(response) = parse::<AddBody>(body, MAX_BODY_BYTES) else {
        return broken("Malformed registry add response");
    };
    if response.rid != rid || response.signer != signer || !response.listed {
        return broken("Registry add response disagrees with the request");
    }
    Reply::Ok(Added {
        added: response.added,
    })
}

#[must_use]
pub fn classify_remove(status: u16, body: &[u8], rid: &str, signer: &str) -> Reply<Removed> {
    if status != 200 {
        return classify_non_success(status, body);
    }
    let Ok(response) = parse::<RemoveBody>(body, MAX_BODY_BYTES) else {
        return broken("Malformed registry remove response");
    };
    if response.rid != rid || response.signer != signer || response.listed {
        return broken("Registry remove response disagrees with the request");
    }
    Reply::Ok(Removed {
        removed: response.removed,
    })
}

#[must_use]
pub fn classify_status(status: u16, body: &[u8], with_target: bool) -> Reply<Status> {
    if status != 200 {
        return match classify_non_success(status, body) {
            Reply::Rechallenge => broken("Status response unexpectedly asks for a challenge"),
            other => other,
        };
    }
    let Ok(response) = parse::<Status>(body, MAX_STATUS_BYTES) else {
        return broken("Malformed registry status response");
    };
    if response.listed != response.added_at.is_some() || response.target.is_some() != with_target {
        return broken("Registry status response has inconsistent fields");
    }
    if let Some(target) = &response.target
        && (target.verification == Verification::Verified) != target.error_code.is_none()
    {
        return broken("Registry target result has inconsistent fields");
    }
    Reply::Ok(response)
}

fn classify_non_success<T>(status: u16, body: &[u8]) -> Reply<T> {
    if (200..300).contains(&status) {
        broken("Unexpected registry success status")
    } else {
        classify_error(status, body)
    }
}

fn classify_error<T>(status: u16, body: &[u8]) -> Reply<T> {
    let Ok(ErrorBody { error }) = parse::<ErrorBody>(body, MAX_BODY_BYTES) else {
        return if matches!(status, 502..=504) {
            Reply::Transport {
                detail: format!("HTTP {status} without a registry response"),
            }
        } else {
            broken("Malformed registry error response")
        };
    };
    let ErrorFields {
        code,
        message,
        retryable,
    } = error;
    match (status, code.as_str(), retryable) {
        (401, "invalid-challenge", true) => Reply::Rechallenge,
        (409, "unverified-add" | "reconciliation-pending", true)
        | (
            503,
            "busy"
            | "ledger-contention"
            | "ledger-failed"
            | "lock-failed"
            | "inspection-unavailable"
            | "identity-inspection-failed"
            | "policy-read-failed"
            | "policy-apply-failed"
            | "fetch-incomplete"
            | "radicle-command-failed"
            | "radicle-command-timeout"
            | "git-command-failed"
            | "superseded"
            | "storage-failed"
            | "operation-failed"
            | "interrupted",
            true,
        ) => Reply::Wait { code },
        (403, "not-delegate", false)
        | (
            500,
            "unsupported-schema" | "corrupt-state" | "unsafe-storage" | "invalid-option"
            | "invalid-input" | "invalid-json" | "invalid-schema" | "invalid-nid" | "invalid-host",
            false,
        ) => Reply::Refused {
            code,
            message: sanitize_message(&message),
        },
        (401, "bad-signature", false) => {
            broken("the registry rejected this client's signature (bad-signature)")
        }
        (400, "invalid-request" | "invalid-rid" | "invalid-target", false)
        | (404 | 405, "invalid-request", false) => broken("The registry rejected the request"),
        _ => broken("Unexpected registry error status or code"),
    }
}

#[must_use]
pub fn sanitize_message(message: &str) -> String {
    message
        .chars()
        .filter(|ch| !ch.is_control())
        .take(300)
        .collect()
}
