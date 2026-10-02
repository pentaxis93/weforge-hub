//! Native Ed25519 signing for the registry's OpenSSH SSHSIG envelope.

use std::time::Instant;

use crate::{
    registry::wire::{self, Action, Challenge, NAMESPACE},
    report::{Error, ErrorCode},
};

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

pub fn signer_nid<S: RequestSigner + ?Sized>(signer: &S) -> String {
    ::radicle::crypto::PublicKey::from_bytes(signer.public_key_bytes()).to_human()
}

pub(crate) fn signature_base64<S: RequestSigner + ?Sized>(
    signer: &S,
    message: &[u8],
    deadline: Instant,
) -> Result<String, Error> {
    let preimage = ssh_key::SshSig::signed_data(NAMESPACE, ssh_key::HashAlg::Sha512, message)
        .map_err(|_| invalid_envelope())?;
    let bytes = signer.sign_before(&preimage, deadline)?;
    let public = ssh_key::public::KeyData::Ed25519(ssh_key::public::Ed25519PublicKey(
        signer.public_key_bytes(),
    ));
    let signature = ssh_key::Signature::new(ssh_key::Algorithm::Ed25519, bytes.to_vec())
        .map_err(|_| invalid_envelope())?;
    let pem = ssh_key::SshSig::new(public, NAMESPACE, ssh_key::HashAlg::Sha512, signature)
        .and_then(|signature| signature.to_pem(ssh_key::LineEnding::LF))
        .map_err(|_| invalid_envelope())?;
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    if body.is_empty() {
        return Err(invalid_envelope());
    }
    Ok(body)
}

/// Encode a signed registry authorization header.
///
/// # Errors
///
/// Returns `tool_verification_failed` when the authorization header exceeds its size
/// limit. Passes through envelope encoding errors (`tool_verification_failed`) and
/// errors from `RequestSigner::sign_before`.
pub fn authorization<S: RequestSigner + ?Sized>(
    signer: &S,
    host: &str,
    action: Action,
    rid: &str,
    challenge: &Challenge,
    deadline: Instant,
) -> Result<String, Error> {
    let message = wire::signed_text(host, action, rid, challenge);
    let signature = signature_base64(signer, &message, deadline)?;
    wire::authorization(challenge, &signature).ok_or_else(|| {
        Error::new(
            ErrorCode::ToolVerificationFailed,
            "The registry authorization header exceeds 2 KiB.",
        )
    })
}

fn invalid_envelope() -> Error {
    Error::new(
        ErrorCode::ToolVerificationFailed,
        "Registry request signing envelope is invalid.",
    )
}
