//! Strict v1 seed-service wire values and the one-request decision boundary.
//!
//! This module deliberately has no journal or retry loop.  It accepts a single
//! peer response only after it has been bound to the immutable local target;
//! Task 3 owns choosing a subsequent action and persisting a first receipt.

use crate::state::{SeedReceipt, SeedReceiptTarget, SeedTarget};
use ::radicle::identity::RepoId;
use serde::{Deserialize, de::DeserializeOwned};
use sha2::Digest;
use std::str::FromStr;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub const MAX_CHALLENGE: usize = 1024;
pub const MAX_REQUEST: usize = 32 * 1024;
pub const MAX_PAYLOAD: usize = 16 * 1024;
pub const MAX_RESPONSE: usize = 64 * 1024;

/// Minimal native-key capability required by one request.  Production uses the
/// existing Radicle signer; test transports can exercise TLS failures without
/// manufacturing or exporting an operator key.
pub trait RequestSigner {
    fn public_key_bytes(&self) -> [u8; 32];
    fn sign_before(
        &self,
        message: &[u8],
        deadline: std::time::Instant,
    ) -> Result<[u8; 64], crate::report::SetupError>;
}
impl RequestSigner for crate::radicle::NativeSigner {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.public_key_bytes()
    }
    fn sign_before(
        &self,
        message: &[u8],
        deadline: std::time::Instant,
    ) -> Result<[u8; 64], crate::report::SetupError> {
        self.sign_before(message, deadline)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Accept,
    Get,
    Resume,
}
impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Get => "get",
            Self::Resume => "resume",
        }
    }
}

/// Serialize exactly the bytes the service verifies.  Keeping this separate
/// from `Payload` avoids any accidental reserialization after signing.
pub fn request_payload(
    action: Action,
    signer_nid: &str,
    target: &SeedTarget,
) -> Result<Vec<u8>, ProtocolError> {
    validate_target(target)?;
    validate_nid(signer_nid)?;
    let value = match action {
        Action::Accept => {
            serde_json::json!({"version":1,"action":"accept","signer_nid":signer_nid,"rid":target.rid,"target":{"creator_nid":target.creator_nid,"branch":target.branch,"initial_commit":target.initial_commit}})
        }
        Action::Get => {
            serde_json::json!({"version":1,"action":"get","signer_nid":signer_nid,"rid":target.rid})
        }
        Action::Resume => {
            serde_json::json!({"version":1,"action":"resume","signer_nid":signer_nid,"rid":target.rid})
        }
    };
    let bytes = serde_json::to_vec(&value).map_err(|_| ProtocolError::InvalidRequest)?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(ProtocolError::InvalidRequest);
    }
    Ok(bytes)
}

/// Produce the SSHSIG PEM for one already-serialized payload.  The nonce and
/// verified TLS leaf are part of the signed message, so a signature cannot be
/// replayed against another service certificate or challenge.
pub fn sshsig<S: RequestSigner + ?Sized>(
    signer: &S,
    nonce: &[u8; 32],
    leaf_der: &[u8],
    payload: &[u8],
    deadline: std::time::Instant,
) -> Result<String, crate::report::SetupError> {
    if leaf_der.is_empty() || payload.len() > MAX_PAYLOAD || std::time::Instant::now() >= deadline {
        return Err(crate::report::SetupError::new(
            crate::report::ErrorCode::ToolFailed,
            "Seed request deadline elapsed before signing.",
        ));
    }
    let mut message = b"weforge-seed-v1\0".to_vec();
    message.extend_from_slice(nonce);
    message.extend_from_slice(&sha2::Sha256::digest(leaf_der));
    message.extend_from_slice(payload);
    let signed =
        ssh_key::SshSig::signed_data("weforge-seed-v1", ssh_key::HashAlg::Sha512, &message)
            .map_err(|_| signing_rejected())?;
    // A native credential/agent error is actionable local state. Preserve its
    // code rather than relabelling it as transport uncertainty and looking it
    // up/replaying through the service.
    let bytes = signer.sign_before(&signed, deadline).map_err(|mut error| {
        error.message = format!("Native seed signer failure: {}", error.message);
        error
    })?;
    let public = ssh_key::public::KeyData::Ed25519(ssh_key::public::Ed25519PublicKey(
        signer.public_key_bytes(),
    ));
    let signature = ssh_key::Signature::new(ssh_key::Algorithm::Ed25519, bytes.to_vec())
        .map_err(|_| signing_rejected())?;
    ssh_key::SshSig::new(
        public,
        "weforge-seed-v1",
        ssh_key::HashAlg::Sha512,
        signature,
    )
    .and_then(|signature| signature.to_pem(ssh_key::LineEnding::LF))
    .map_err(|_| signing_rejected())
}

fn signing_rejected() -> crate::report::SetupError {
    crate::report::SetupError::new(
        crate::report::ErrorCode::ToolVerificationFailed,
        "Seed request signing envelope is invalid.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    InvalidRequest,
    InvalidResponse,
    UntrustedService,
    Deadline,
    Cancelled,
}
impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidRequest => "invalid seed request",
            Self::InvalidResponse => "invalid seed-service response",
            Self::UntrustedService => "untrusted seed service",
            Self::Deadline => "seed request deadline elapsed",
            Self::Cancelled => "seed request cancelled",
        })
    }
}
impl std::error::Error for ProtocolError {}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireResponse {
    version: u8,
    action: Option<Action>,
    rid: Option<String>,
    ok: bool,
    record: Option<WireRecord>,
    verification: Verification,
    error: Option<WireError>,
    recovery: Option<Recovery>,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Verification {
    NotRun,
    Verified,
    Incomplete,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireError {
    code: String,
    message: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    pub action: RecoveryAction,
    pub retryable: bool,
    pub after_seconds: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecoveryAction {
    Get,
    Accept,
    Resume,
    CorrectRequest,
    Operator,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRecord {
    rid: String,
    receiver_nid: String,
    target: WireTarget,
    accepted_at: String,
    receipt: Option<WireReceipt>,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTarget {
    creator_nid: String,
    branch: String,
    initial_commit: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReceipt {
    schema_version: u32,
    rid: String,
    target: WireTarget,
    receiver_nid: String,
    identity_root_commit: String,
    identity_root_blob: String,
    identity_commit: String,
    initial_tree: String,
    branch_tip: String,
    sigrefs_commit: String,
    visibility: String,
    verified_at: String,
    native_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedResponse {
    pub action: Action,
    pub ok: bool,
    pub receipt: Option<SeedReceipt>,
    pub recovery: Option<Recovery>,
    pub remote_code: Option<String>,
    pub historical: bool,
}

pub fn validate_response(
    bytes: &[u8],
    requested: Action,
    target: &SeedTarget,
    receiver_nid: &str,
) -> Result<ValidatedResponse, ProtocolError> {
    required_members(
        bytes,
        &[
            "version",
            "action",
            "rid",
            "ok",
            "record",
            "verification",
            "error",
            "recovery",
        ],
    )?;
    let response: WireResponse = strict(bytes, MAX_RESPONSE)?;
    if response.version != 1 {
        return Err(ProtocolError::InvalidResponse);
    }
    let preauth = response.action.is_none() && response.rid.is_none();
    if preauth {
        if response.ok
            || response.record.is_some()
            || !matches!(response.verification, Verification::NotRun)
            || response.recovery.is_some()
            || !matches!(
                response.error.as_ref().map(|e| e.code.as_str()),
                Some("invalid-request" | "unauthenticated" | "stale-request")
            )
        {
            return Err(ProtocolError::InvalidResponse);
        }
        return Ok(ValidatedResponse {
            action: requested,
            ok: false,
            receipt: None,
            recovery: None,
            remote_code: response.error.map(|e| e.code),
            historical: false,
        });
    }
    if response.action != Some(requested) || response.rid.as_deref() != Some(&target.rid) {
        return Err(ProtocolError::InvalidResponse);
    }
    let record = response
        .record
        .as_ref()
        .map(|record| validate_record(record, target, receiver_nid))
        .transpose()?;
    if response.ok {
        if response.error.is_some()
            || matches!(
                response.verification,
                Verification::Unknown | Verification::Incomplete
            )
        {
            return Err(ProtocolError::InvalidResponse);
        }
        if requested == Action::Resume && !matches!(response.verification, Verification::Verified) {
            return Err(ProtocolError::InvalidResponse);
        }
        if requested != Action::Resume && !matches!(response.verification, Verification::NotRun) {
            return Err(ProtocolError::InvalidResponse);
        }
        let receipt_present = record.as_ref().and_then(|r| r.receipt.as_ref()).is_some();
        let expected = if requested == Action::Resume || receipt_present {
            None
        } else {
            Some((RecoveryAction::Resume, true, 0))
        };
        if response
            .recovery
            .as_ref()
            .map(|r| (r.action.clone(), r.retryable, r.after_seconds))
            != expected
        {
            return Err(ProtocolError::InvalidResponse);
        }
    } else {
        if record.as_ref().and_then(|r| r.receipt.as_ref()).is_some() {
            return Err(ProtocolError::InvalidResponse);
        }
        let error = response
            .error
            .as_ref()
            .ok_or(ProtocolError::InvalidResponse)?;
        let expected = error_recovery(&error.code).ok_or(ProtocolError::InvalidResponse)?;
        if response
            .recovery
            .as_ref()
            .map(|r| (r.action.clone(), r.retryable, r.after_seconds))
            != Some(expected)
        {
            return Err(ProtocolError::InvalidResponse);
        }
    }
    let receipt = record.and_then(|record| record.receipt);
    Ok(ValidatedResponse {
        action: requested,
        ok: response.ok,
        historical: requested == Action::Get && receipt.is_some(),
        receipt,
        recovery: response.recovery,
        remote_code: response.error.map(|e| e.code),
    })
}

#[derive(Clone, Debug)]
struct CheckedRecord {
    receipt: Option<SeedReceipt>,
}
fn validate_record(
    record: &WireRecord,
    target: &SeedTarget,
    receiver: &str,
) -> Result<CheckedRecord, ProtocolError> {
    if record.rid != target.rid
        || record.receiver_nid != receiver
        || record.target.creator_nid != target.creator_nid
        || record.target.branch != target.branch
        || record.target.initial_commit != target.initial_commit
    {
        return Err(ProtocolError::InvalidResponse);
    }
    validate_nid(&record.receiver_nid)?;
    OffsetDateTime::parse(&record.accepted_at, &Rfc3339)
        .map_err(|_| ProtocolError::InvalidResponse)?;
    let receipt = record
        .receipt
        .as_ref()
        .map(|r| receipt(r, target, receiver))
        .transpose()?;
    Ok(CheckedRecord { receipt })
}
fn receipt(
    r: &WireReceipt,
    target: &SeedTarget,
    receiver: &str,
) -> Result<SeedReceipt, ProtocolError> {
    if r.schema_version != 1
        || r.rid != target.rid
        || r.receiver_nid != receiver
        || r.target.creator_nid != target.creator_nid
        || r.target.branch != target.branch
        || r.target.initial_commit != target.initial_commit
        || r.initial_tree != target.initial_tree
        || r.visibility != "public"
        || r.native_version.trim().is_empty()
        || OffsetDateTime::parse(&r.verified_at, &Rfc3339).is_err()
    {
        return Err(ProtocolError::InvalidResponse);
    }
    for oid in [
        &r.identity_root_commit,
        &r.identity_root_blob,
        &r.identity_commit,
        &r.initial_tree,
        &r.branch_tip,
        &r.sigrefs_commit,
    ] {
        if !oid40(oid) {
            return Err(ProtocolError::InvalidResponse);
        }
    }
    let rid = RepoId::from_str(&target.rid).map_err(|_| ProtocolError::InvalidResponse)?;
    if r.identity_root_blob != format!("{}", *rid) {
        return Err(ProtocolError::InvalidResponse);
    }
    Ok(SeedReceipt {
        schema_version: r.schema_version,
        rid: r.rid.clone(),
        target: SeedReceiptTarget {
            creator_nid: r.target.creator_nid.clone(),
            branch: r.target.branch.clone(),
            initial_commit: r.target.initial_commit.clone(),
        },
        receiver_nid: r.receiver_nid.clone(),
        identity_root_commit: r.identity_root_commit.clone(),
        identity_root_blob: r.identity_root_blob.clone(),
        identity_commit: r.identity_commit.clone(),
        initial_tree: r.initial_tree.clone(),
        branch_tip: r.branch_tip.clone(),
        sigrefs_commit: r.sigrefs_commit.clone(),
        visibility: r.visibility.clone(),
        verified_at: r.verified_at.clone(),
        native_version: r.native_version.clone(),
    })
}

pub fn next_action(response: &ValidatedResponse) -> Option<RecoveryAction> {
    response
        .recovery
        .as_ref()
        .filter(|r| r.retryable)
        .map(|r| r.action.clone())
}
fn strict<T: DeserializeOwned>(bytes: &[u8], max: usize) -> Result<T, ProtocolError> {
    if bytes.len() > max || std::str::from_utf8(bytes).is_err() {
        return Err(ProtocolError::InvalidResponse);
    }
    serde_json::from_slice(bytes).map_err(|_| ProtocolError::InvalidResponse)
}
fn required_members(bytes: &[u8], names: &[&str]) -> Result<(), ProtocolError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| ProtocolError::InvalidResponse)?;
    let map = value.as_object().ok_or(ProtocolError::InvalidResponse)?;
    if map.len() != names.len() || names.iter().any(|name| !map.contains_key(*name)) {
        return Err(ProtocolError::InvalidResponse);
    }
    if let Some(record) = map.get("record").and_then(serde_json::Value::as_object) {
        require_map(
            record,
            &["rid", "receiver_nid", "target", "accepted_at", "receipt"],
        )?;
        require_value_map(
            record.get("target"),
            &["creator_nid", "branch", "initial_commit"],
        )?;
        if let Some(receipt) = record.get("receipt").and_then(serde_json::Value::as_object) {
            require_map(
                receipt,
                &[
                    "schema_version",
                    "rid",
                    "target",
                    "receiver_nid",
                    "identity_root_commit",
                    "identity_root_blob",
                    "identity_commit",
                    "initial_tree",
                    "branch_tip",
                    "sigrefs_commit",
                    "visibility",
                    "verified_at",
                    "native_version",
                ],
            )?;
            require_value_map(
                receipt.get("target"),
                &["creator_nid", "branch", "initial_commit"],
            )?;
        }
    }
    Ok(())
}
fn require_value_map(
    value: Option<&serde_json::Value>,
    names: &[&str],
) -> Result<(), ProtocolError> {
    require_map(
        value
            .and_then(serde_json::Value::as_object)
            .ok_or(ProtocolError::InvalidResponse)?,
        names,
    )
}
fn require_map(
    map: &serde_json::Map<String, serde_json::Value>,
    names: &[&str],
) -> Result<(), ProtocolError> {
    if map.len() == names.len() && names.iter().all(|name| map.contains_key(*name)) {
        Ok(())
    } else {
        Err(ProtocolError::InvalidResponse)
    }
}
fn error_recovery(code: &str) -> Option<(RecoveryAction, bool, u64)> {
    use RecoveryAction::*;
    match code {
        "not-found" => Some((Accept, false, 0)),
        "target-conflict" | "invalid-input" | "invalid-json" | "invalid-schema"
        | "invalid-option" | "invalid-rid" | "invalid-nid" | "invalid-branch"
        | "invalid-commit" | "invalid-request" | "unauthenticated" | "forbidden" => {
            Some((CorrectRequest, false, 0))
        }
        "radicle-command-timeout"
        | "content-unavailable"
        | "timeout"
        | "fetch-failed"
        | "state-changed"
        | "database-contention"
        | "storage-failed"
        | "operation-failed"
        | "interrupted"
        | "busy"
        | "deadline"
        | "service-failed" => Some((Get, true, 1)),
        "stale-request" => Some((Get, true, 0)),
        "unsupported-schema"
        | "profile-conflict"
        | "corrupt-state"
        | "corrupt-record"
        | "profile-precondition"
        | "policy-read-failed"
        | "policy-conflict"
        | "not-public"
        | "native-incompatible"
        | "policy-apply-failed"
        | "radicle-command-failed"
        | "content-invalid"
        | "unsafe-storage"
        | "unsupported-external-objects"
        | "identity-mismatch"
        | "identity-inspection-failed"
        | "target-not-in-branch"
        | "git-command-failed" => Some((Operator, false, 0)),
        _ => None,
    }
}
fn validate_target(t: &SeedTarget) -> Result<(), ProtocolError> {
    validate_nid(&t.creator_nid)?;
    if !t.rid.starts_with("rad:z")
        || !oid40(&t.initial_commit)
        || !t.branch.starts_with("refs/heads/")
        || t.branch.len() > 255
        || t.branch.bytes().any(|b| {
            b.is_ascii_control()
                || b == b' '
                || b == b'~'
                || b == b'^'
                || b == b':'
                || b == b'?'
                || b == b'*'
                || b == b'['
                || b == b'\\'
        })
    {
        return Err(ProtocolError::InvalidRequest);
    }
    Ok(())
}
fn validate_nid(value: &str) -> Result<(), ProtocolError> {
    let did = ::radicle::identity::Did::from_str(&format!("did:key:{value}"))
        .map_err(|_| ProtocolError::InvalidRequest)?;
    if did.to_string() == format!("did:key:{value}") {
        Ok(())
    } else {
        Err(ProtocolError::InvalidRequest)
    }
}
fn oid40(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
