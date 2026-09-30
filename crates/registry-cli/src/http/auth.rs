//! Verification of registry signatures.

use ssh_encoding::{Decode as _, Encode as _};
use ssh_key::public::KeyData;
use ssh_key::{HashAlg, PublicKey, SshSig};
use weforge_seed_radicle::Nid;

use crate::http::message::NAMESPACE;

/// Why a signature was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BadSignature(&'static str);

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
pub fn verify(signed_text: &[u8], blob: &[u8]) -> Result<Nid, BadSignature> {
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
    Ok(Nid::from(*key))
}

#[cfg(test)]
mod tests {
    use ssh_key::HashAlg;

    use super::verify;
    use crate::http::testing::{key, nid, sign, sign_with};

    const TEXT: &[u8] = b"weforge-registry-v1\nhost seed.example.com\naction add\n";

    #[test]
    fn a_registry_signature_yields_its_signer() {
        let signer = key(1);
        assert_eq!(verify(TEXT, &sign(&signer, TEXT)), Ok(nid(&signer)));
        assert_ne!(nid(&key(1)), nid(&key(2)));
    }

    #[test]
    fn a_signature_over_other_text_does_not_verify() {
        let blob = sign(&key(1), TEXT);
        let error = verify(b"weforge-registry-v1\nhost staging.example.com\n", &blob)
            .expect_err("other text");
        assert_eq!(error.to_string(), "signature does not verify");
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
        let hash = verify(
            TEXT,
            &sign_with(
                &signer,
                crate::http::message::NAMESPACE,
                HashAlg::Sha256,
                TEXT,
            ),
        )
        .expect_err("SHA-256");
        assert_eq!(hash.to_string(), "signature must hash with SHA-512");
    }

    #[test]
    fn a_blob_must_be_exactly_one_sshsig_structure() {
        let mut trailing = sign(&key(1), TEXT);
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
        let mut blob = sign(&key(1), TEXT);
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
