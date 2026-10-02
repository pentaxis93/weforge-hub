//! Signing registry requests with the profile's Radicle key. The signed
//! text, the SSHSIG structure and the header are the `registry-api` crate's;
//! this module binds them to Radicle's signer.

use std::time::Instant;

use registry_api::{Action, Authorization, Challenge, NodeId, RepoId, SignError};

use crate::report::{Error, ErrorCode};

pub trait RequestSigner {
    fn public_key_bytes(&self) -> [u8; 32];
    /// Sign the request preimage before its absolute deadline.
    ///
    /// # Errors
    ///
    /// Errors depend on the signer. The native signer returns `credential_required`
    /// when signing fails or the deadline expires, and passes through cancellation
    /// (`interrupted`).
    fn sign_before(&self, message: &[u8], deadline: Instant) -> Result<[u8; 64], Error>;
}

impl RequestSigner for crate::radicle::NativeSigner {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.public_key_bytes()
    }

    fn sign_before(&self, message: &[u8], deadline: Instant) -> Result<[u8; 64], Error> {
        self.sign_before(message, deadline)
    }
}

/// The signer's NID.
pub fn signer_id<S: RequestSigner + ?Sized>(signer: &S) -> NodeId {
    NodeId::from(signer.public_key_bytes())
}

/// The signer's NID in its canonical text form.
pub fn signer_nid<S: RequestSigner + ?Sized>(signer: &S) -> String {
    signer_id(signer).to_string()
}

/// Encode a signed registry authorization header.
///
/// # Errors
///
/// Returns `tool_verification_failed` when the signature cannot be assembled,
/// and passes through errors from `RequestSigner::sign_before`.
pub fn authorization<S: RequestSigner + ?Sized>(
    signer: &S,
    host: &str,
    action: Action,
    rid: &RepoId,
    challenge: &Challenge,
    deadline: Instant,
) -> Result<String, Error> {
    let text = registry_api::signed_text(host, action, rid, challenge);
    let signature = registry_api::sign(signer.public_key_bytes(), &text, |preimage| {
        signer.sign_before(preimage, deadline)
    })
    .map_err(|error| match error {
        SignError::Signer(error) => error,
        SignError::Envelope => Error::new(
            ErrorCode::ToolVerificationFailed,
            "Registry request signing envelope is invalid.",
        ),
    })?;
    Ok(Authorization {
        challenge: *challenge,
        signature,
    }
    .to_header())
}
