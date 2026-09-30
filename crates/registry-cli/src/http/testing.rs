//! Keys, signatures and sites shared by the crate's unit tests.

use ssh_encoding::Encode as _;
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::KeyData;
use ssh_key::{HashAlg, PrivateKey};
use weforge_seed_radicle::Nid;

use crate::http::message::NAMESPACE;

/// A deterministic Ed25519 key; different seeds give different signers.
pub(crate) fn key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

pub(crate) fn nid(key: &PrivateKey) -> Nid {
    let KeyData::Ed25519(public) = key.public_key().key_data() else {
        panic!("test keys are Ed25519");
    };
    Nid::from(*public)
}

/// A binary SSHSIG blob over `text`, in `namespace` with `hash`.
pub(crate) fn sign_with(key: &PrivateKey, namespace: &str, hash: HashAlg, text: &[u8]) -> Vec<u8> {
    let signature = key.sign(namespace, hash, text).expect("sign test text");
    let mut blob = Vec::new();
    signature.encode(&mut blob).expect("encode test signature");
    blob
}

/// A registry signature over `text`.
pub(crate) fn sign(key: &PrivateKey, text: &[u8]) -> Vec<u8> {
    sign_with(key, NAMESPACE, HashAlg::Sha512, text)
}

use std::path::PathBuf;

use weforge_registry::Registry;
use weforge_test_fixture::TempDir;

/// A profile with empty storage and a fresh ledger beside it.
pub(crate) struct Site {
    pub(crate) root: TempDir,
    pub(crate) home: PathBuf,
    pub(crate) ledger: PathBuf,
}

impl Site {
    pub(crate) fn new() -> Self {
        let root = TempDir::new();
        let home = root.0.join("profile");
        std::fs::create_dir_all(home.join("storage")).expect("create storage");
        let ledger = root.0.join("ledger.sqlite3");
        Registry::open(&ledger).expect("create ledger");
        Self { root, home, ledger }
    }

    /// Give `rid` an identity naming `delegates`; returns its commit.
    pub(crate) fn identity(&self, rid: &str, delegates: &[&str]) -> String {
        weforge_test_fixture::identity_storage(&self.root.0, &self.home, rid, delegates)
    }

    /// Delete `rid`'s pending row, as if its reconciliation had settled.
    pub(crate) fn settle(&self, rid: &str) {
        sqlite::open(&self.ledger)
            .expect("open ledger")
            .execute(format!("DELETE FROM pending WHERE rid = '{rid}'"))
            .expect("settle pending row");
    }
}
