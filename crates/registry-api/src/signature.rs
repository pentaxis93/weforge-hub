//! Registry signatures: OpenSSH SSHSIG in the registry's namespace, hashed
//! with SHA-512 and made by an Ed25519 key, which is the signer's NID.

use std::fmt;

use ssh_encoding::{Decode as _, Encode as _};
use ssh_key::public::{Ed25519PublicKey, KeyData};
use ssh_key::{Algorithm, HashAlg, PublicKey, SshSig};

use crate::{NAMESPACE, NodeId};

/// Why a signature was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadSignature(&'static str);

impl fmt::Display for BadSignature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for BadSignature {}

/// Verify `blob`, a binary SSHSIG signature, over `signed_text` and return
/// the signer's NID, which is the Ed25519 key inside the signature.
///
/// # Errors
///
/// Returns [`BadSignature`] when the blob is not exactly one SSHSIG
/// structure, when it is not the unique canonical encoding of that structure
/// (which also catches trailing bytes and malleable inner length prefixes),
/// when the key is not Ed25519, the namespace is not [`NAMESPACE`], the hash
/// is not SHA-512, or the signature does not verify.
pub fn verify(signed_text: &[u8], blob: &[u8]) -> Result<NodeId, BadSignature> {
    let mut reader = blob;
    let signature = SshSig::decode(&mut reader)
        .map_err(|_| BadSignature("signature is not an SSHSIG structure"))?;
    let mut canonical = Vec::new();
    signature
        .encode(&mut canonical)
        .map_err(|_| BadSignature("signature is not a canonical SSHSIG structure"))?;
    if canonical != blob {
        return Err(BadSignature(
            "signature is not a canonical SSHSIG structure",
        ));
    }
    let KeyData::Ed25519(key) = signature.public_key() else {
        return Err(BadSignature("signing key is not Ed25519"));
    };
    if signature.namespace() != NAMESPACE {
        return Err(BadSignature(
            "signature namespace must be registry-v1@weforge.build",
        ));
    }
    if signature.hash_alg() != HashAlg::Sha512 {
        return Err(BadSignature("signature must hash with SHA-512"));
    }
    PublicKey::from(KeyData::Ed25519(*key))
        .verify(NAMESPACE, signed_text, &signature)
        .map_err(|_| BadSignature("signature does not verify"))?;
    Ok(NodeId::from(key.0))
}

/// Why [`sign`] made no signature.
#[derive(Debug, PartialEq, Eq)]
pub enum SignError<E> {
    /// The signer failed; its own error.
    Signer(E),
    /// The signature could not be assembled into an SSHSIG structure.
    Envelope,
}

/// Sign `signed_text` as the registry requires and return the binary SSHSIG
/// structure, in the canonical encoding `ssh-keygen -Y sign` writes; an
/// [`crate::Authorization`] carries it as padded base64.
///
/// `sign` receives the SSHSIG preimage, which commits to the namespace, the
/// hash algorithm and the text's SHA-512 digest. It must return the Ed25519
/// signature over those bytes by the key whose public half is `public_key`.
///
/// # Errors
///
/// Returns [`SignError::Signer`] with the signer's own error, or
/// [`SignError::Envelope`] when the structure cannot be built.
pub fn sign<E>(
    public_key: [u8; 32],
    signed_text: &[u8],
    sign: impl FnOnce(&[u8]) -> Result<[u8; 64], E>,
) -> Result<Vec<u8>, SignError<E>> {
    let preimage = SshSig::signed_data(NAMESPACE, HashAlg::Sha512, signed_text)
        .map_err(|_| SignError::Envelope)?;
    let bytes = sign(&preimage).map_err(SignError::Signer)?;
    let signature = ssh_key::Signature::new(Algorithm::Ed25519, bytes.to_vec())
        .map_err(|_| SignError::Envelope)?;
    let structure = SshSig::new(
        KeyData::Ed25519(Ed25519PublicKey(public_key)),
        NAMESPACE,
        HashAlg::Sha512,
        signature,
    )
    .map_err(|_| SignError::Envelope)?;
    let mut blob = Vec::new();
    structure
        .encode(&mut blob)
        .map_err(|_| SignError::Envelope)?;
    Ok(blob)
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use ssh_encoding::Encode as _;
    use ssh_key::private::Ed25519Keypair;
    use ssh_key::{HashAlg, PrivateKey};

    use super::{SignError, sign, verify};
    use crate::authorization::Authorization;
    use crate::{MAX_AUTHORIZATION_BYTES, NAMESPACE, NodeId};

    const TEXT: &[u8] = b"weforge-registry-v1\nhost seed.example.com\naction add\n";

    fn key(seed: u8) -> PrivateKey {
        PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
    }

    fn public(key: &PrivateKey) -> [u8; 32] {
        key.public_key().key_data().ed25519().expect("Ed25519").0
    }

    fn nid(key: &PrivateKey) -> NodeId {
        NodeId::from(public(key))
    }

    /// The raw Ed25519 signature of `message`: what a client's signer returns.
    fn raw(key: &impl ssh_key::SigningKey, message: &[u8]) -> [u8; 64] {
        key.try_sign(message)
            .expect("sign")
            .as_bytes()
            .try_into()
            .expect("an Ed25519 signature is 64 bytes")
    }

    fn signed(key: &PrivateKey, text: &[u8]) -> Vec<u8> {
        sign(public(key), text, |preimage| {
            Ok::<_, Infallible>(raw(key, preimage))
        })
        .expect("sign")
    }

    /// A binary SSHSIG blob over `text`, in `namespace` with `hash`.
    fn sign_with(key: &PrivateKey, namespace: &str, hash: HashAlg, text: &[u8]) -> Vec<u8> {
        let signature = key.sign(namespace, hash, text).expect("sign test text");
        let mut blob = Vec::new();
        signature.encode(&mut blob).expect("encode test signature");
        blob
    }

    #[test]
    fn a_signature_matches_ssh_keys_own_encoding_and_yields_its_signer() {
        let signer = key(1);
        let blob = signed(&signer, TEXT);
        assert_eq!(blob, sign_with(&signer, NAMESPACE, HashAlg::Sha512, TEXT));
        assert_eq!(verify(TEXT, &blob), Ok(nid(&signer)));
        assert_ne!(nid(&key(1)), nid(&key(2)));
    }

    #[test]
    fn a_signed_header_fits_the_limit() {
        let header = Authorization {
            challenge: crate::Challenge::from_bytes([0xff; 32]),
            signature: signed(&key(1), TEXT),
        }
        .to_header();
        assert!(header.len() <= MAX_AUTHORIZATION_BYTES, "{}", header.len());
    }

    #[test]
    fn a_signer_failure_is_its_own_error() {
        assert_eq!(
            sign(public(&key(1)), TEXT, |_| Err("locked")),
            Err(SignError::Signer("locked"))
        );
    }

    #[test]
    fn a_signature_over_other_text_does_not_verify() {
        let blob = signed(&key(1), TEXT);
        let error = verify(b"weforge-registry-v1\nhost staging.example.com\n", &blob)
            .expect_err("other text");
        assert_eq!(error.to_string(), "signature does not verify");
    }

    #[test]
    fn a_signature_by_another_key_names_that_key() {
        let blob = signed(&key(2), TEXT);
        assert_eq!(verify(TEXT, &blob), Ok(nid(&key(2))));
    }

    #[test]
    fn the_namespace_and_hash_are_fixed() {
        let signer = key(1);
        let namespace = verify(TEXT, &sign_with(&signer, "file", HashAlg::Sha512, TEXT))
            .expect_err("wrong namespace");
        assert_eq!(
            namespace.to_string(),
            "signature namespace must be registry-v1@weforge.build"
        );
        let hash = verify(TEXT, &sign_with(&signer, NAMESPACE, HashAlg::Sha256, TEXT))
            .expect_err("SHA-256");
        assert_eq!(hash.to_string(), "signature must hash with SHA-512");
    }

    #[test]
    fn a_blob_must_be_exactly_one_sshsig_structure() {
        let mut trailing = signed(&key(1), TEXT);
        trailing.push(0);
        assert_eq!(
            verify(TEXT, &trailing).expect_err("trailing").to_string(),
            "signature is not a canonical SSHSIG structure"
        );
        assert_eq!(
            verify(TEXT, b"not a signature")
                .expect_err("garbage")
                .to_string(),
            "signature is not an SSHSIG structure"
        );
    }

    /// The public-key field's 4-byte big-endian length prefix sits right
    /// after the 6-byte "SSHSIG" magic and the 4-byte version, at offset 10.
    /// Inflating it still decodes (the nested reader only bounds individual
    /// reads against the declared length; it never requires the declared
    /// length to be fully consumed), so a canonical re-encoding is the only
    /// way to catch this malleability.
    #[test]
    fn an_inflated_inner_length_prefix_is_refused() {
        let mut blob = signed(&key(1), TEXT);
        let prefix = <[u8; 4]>::try_from(&blob[10..14]).expect("4-byte prefix");
        let inflated = u32::from_be_bytes(prefix) + 1000;
        blob[10..14].copy_from_slice(&inflated.to_be_bytes());
        assert_eq!(
            verify(TEXT, &blob)
                .expect_err("corrupted prefix")
                .to_string(),
            "signature is not a canonical SSHSIG structure"
        );
    }
}
