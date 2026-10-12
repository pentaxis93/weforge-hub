//! Keys and signatures for the crate's own unit tests.

use std::convert::Infallible;

use seed_radicle::Nid;
use ssh_key::PrivateKey;
use ssh_key::private::Ed25519Keypair;

/// A deterministic Ed25519 key; different seeds give different signers.
pub(crate) fn key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

fn public(key: &PrivateKey) -> [u8; 32] {
    key.public_key().key_data().ed25519().expect("Ed25519").0
}

pub(crate) fn nid(key: &PrivateKey) -> Nid {
    Nid::from(public(key))
}

/// The raw Ed25519 signature of `message`: what a client's signer returns.
fn raw(key: &impl ssh_key::SigningKey, message: &[u8]) -> [u8; 64] {
    key.try_sign(message)
        .expect("sign")
        .as_bytes()
        .try_into()
        .expect("an Ed25519 signature is 64 bytes")
}

/// A registry signature over `text`, made through the API's `sign`.
pub(crate) fn sign(key: &PrivateKey, text: &[u8]) -> Vec<u8> {
    registry_api::sign(public(key), text, |preimage| {
        Ok::<_, Infallible>(raw(key, preimage))
    })
    .expect("sign")
}
