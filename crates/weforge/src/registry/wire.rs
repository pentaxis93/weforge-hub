//! Bounded classification of registry replies. The reply bodies and the
//! rules for reading them are the `registry-api` crate's; this module
//! decides what each reply means for the client.
//!
//! Replies are read tolerantly: an unknown member is ignored, and an
//! unknown error code is acted on by its HTTP status and `retryable`. A
//! reply missing a member the client requires, or contradicting itself or
//! the request, is broken.

use registry_api::{ErrorCode, NodeId, ReceivedCode, RepoId};
use serde::de::DeserializeOwned;

pub use registry_api::{Added, Discovery, Pending, Removed, Status};

pub const MAX_BODY_BYTES: usize = 16 * 1024;
pub const MAX_STATUS_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply<T> {
    Ok(T),
    Rechallenge,
    Wait { code: ReceivedCode },
    Refused { code: ReceivedCode, message: String },
    Broken { detail: String },
    Transport { detail: String },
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
pub fn classify_challenge(status: u16, body: &[u8]) -> Reply<registry_api::Challenge> {
    if status != 201 {
        return classify_non_success(status, body);
    }
    match parse::<registry_api::ChallengeReply>(body, MAX_BODY_BYTES) {
        Ok(reply) if reply.expires_in > 0 => Reply::Ok(reply.challenge),
        Ok(_) => broken("Invalid registry challenge response"),
        Err(()) => broken("Malformed registry challenge response"),
    }
}

/// The discovery document's reply: `Ok(Some)` for a document, and
/// `Ok(None)` for `404` or a `200` whose body is not one, either of which
/// says the seed does not name its contracts. Any other status is
/// classified as every reply's is.
#[must_use]
pub fn classify_discovery(status: u16, body: &[u8]) -> Reply<Option<Discovery>> {
    match status {
        200 => Reply::Ok(parse::<Discovery>(body, MAX_BODY_BYTES).ok()),
        404 => Reply::Ok(None),
        _ => match classify_non_success(status, body) {
            Reply::Rechallenge => broken("Discovery response unexpectedly asks for a challenge"),
            other => other,
        },
    }
}

/// An add's reply. A new add (`added: true`) must be unregistered;
/// a repeated one (`added: false`) may be registered or not.
#[must_use]
pub fn classify_add(status: u16, body: &[u8], rid: &RepoId, signer: &NodeId) -> Reply<Added> {
    if status != 200 {
        return classify_non_success(status, body);
    }
    let Ok(reply) = parse::<Added>(body, MAX_BODY_BYTES) else {
        return broken("Malformed registry add response");
    };
    if reply.rid != *rid || reply.signer != *signer || (reply.added && reply.registered) {
        return broken("Registry add response disagrees with the request");
    }
    Reply::Ok(reply)
}

/// A remove's reply, which always answers `registered: false`.
#[must_use]
pub fn classify_remove(status: u16, body: &[u8], rid: &RepoId, signer: &NodeId) -> Reply<Removed> {
    if status != 200 {
        return classify_non_success(status, body);
    }
    let Ok(reply) = parse::<Removed>(body, MAX_BODY_BYTES) else {
        return broken("Malformed registry remove response");
    };
    if reply.rid != *rid || reply.signer != *signer || reply.registered {
        return broken("Registry remove response disagrees with the request");
    }
    Reply::Ok(reply)
}

/// A status. A registered repository has `added_at`; a settled unregistered
/// one has none. A pending unregistered repository may have or lack `added_at`,
/// including while a rejected registration is being cleaned up.
#[must_use]
pub fn classify_status(status: u16, body: &[u8]) -> Reply<Status> {
    if status != 200 {
        return match classify_non_success(status, body) {
            Reply::Rechallenge => broken("Status response unexpectedly asks for a challenge"),
            other => other,
        };
    }
    let Ok(reply) = parse::<Status>(body, MAX_STATUS_BYTES) else {
        return broken("Malformed registry status response");
    };
    if (reply.registered && reply.added_at.is_none())
        || (!reply.registered && reply.pending.is_none() && reply.added_at.is_some())
    {
        return broken("Registry status response has inconsistent fields");
    }
    Reply::Ok(reply)
}

fn classify_non_success<T>(status: u16, body: &[u8]) -> Reply<T> {
    if (200..300).contains(&status) {
        broken("Unexpected registry success status")
    } else {
        classify_error(status, body)
    }
}

fn classify_error<T>(status: u16, body: &[u8]) -> Reply<T> {
    let Ok(reply) = parse::<registry_api::ErrorReply<ReceivedCode>>(body, MAX_BODY_BYTES) else {
        return if matches!(status, 502..=504) {
            Reply::Transport {
                detail: format!("HTTP {status} without a registry response"),
            }
        } else {
            broken("Malformed registry error response")
        };
    };
    let registry_api::ErrorDetail {
        code,
        message,
        retryable,
    } = reply.error;
    match code.known() {
        Some(known) => classify_known(status, known, retryable, code, &message),
        None => classify_unknown(status, retryable, code, &message),
    }
}

/// A known code must arrive with the status and retryability the contract's
/// table gives it, or as `invalid-request` for an unrouted path or method.
fn classify_known<T>(
    status: u16,
    known: ErrorCode,
    retryable: bool,
    code: ReceivedCode,
    message: &str,
) -> Reply<T> {
    let unrouted = known == ErrorCode::InvalidRequest && matches!(status, 404 | 405);
    if (!unrouted && status != known.http_status()) || retryable != known.retryable() {
        return broken("Unexpected registry error status or code");
    }
    match known {
        ErrorCode::InvalidChallenge => Reply::Rechallenge,
        ErrorCode::InvalidRequest | ErrorCode::InvalidRid => {
            broken("The registry rejected the request")
        }
        _ if retryable => Reply::Wait { code },
        _ => Reply::Refused {
            code,
            message: sanitize_message(message),
        },
    }
}

/// A code added after this client: act on the HTTP status and `retryable`.
fn classify_unknown<T>(
    status: u16,
    retryable: bool,
    code: ReceivedCode,
    message: &str,
) -> Reply<T> {
    match (status, retryable) {
        (401, true) => Reply::Rechallenge,
        (400..=599, true) => Reply::Wait { code },
        (400..=599, false) => Reply::Refused {
            code,
            message: sanitize_message(message),
        },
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
