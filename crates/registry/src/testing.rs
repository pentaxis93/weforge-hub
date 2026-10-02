//! A disposable site for tests of the HTTP interface: a profile whose
//! storage tests fill with crafted repositories, and a fresh ledger beside
//! it. Another crate's tests use it through the `test-site` feature; it needs
//! `git`, and no Radicle.

#![allow(
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    reason = "a test site reports failure by panicking"
)]

use std::path::PathBuf;

use registry_core::Registry;
use seed_radicle::{Oid, Rid};
use test_fixture::{TempDir, git};

/// A profile with empty storage and a fresh ledger beside it.
pub struct Site {
    pub root: TempDir,
    pub home: PathBuf,
    pub ledger: PathBuf,
}

impl Default for Site {
    fn default() -> Self {
        Self::new()
    }
}

impl Site {
    pub fn new() -> Self {
        let root = TempDir::new();
        let home = root.0.join("profile");
        std::fs::create_dir_all(home.join("storage")).expect("create storage");
        let ledger = root.0.join("ledger.sqlite3");
        Registry::open(&ledger).expect("create ledger");
        Self { root, home, ledger }
    }

    /// Give `rid` an identity naming `delegates`; returns its commit. The
    /// identity is enough for status and remove, but a target in it does
    /// not verify: see [`Site::public_repository`].
    pub fn identity(&self, rid: &str, delegates: &[&str]) -> String {
        test_fixture::identity_storage(&self.root.0, &self.home, rid, delegates)
    }

    /// Store a public repository whose only delegate is `delegate`, with
    /// the refs the status predicate reads, as the seed holds one after
    /// fetching it. Returns its RID, which Radicle derives from the root
    /// identity document, and an initial commit that target verification
    /// accepts on `refs/heads/main` in the delegate's namespace.
    pub fn public_repository(&self, delegate: &str) -> (String, String) {
        let work = self.root.0.join(format!("public-{delegate}"));
        git(
            &self.root.0,
            &["init", "-q", "-b", "main", work.to_str().expect("UTF-8")],
        );
        std::fs::create_dir(work.join("embeds")).expect("create embeds");
        std::fs::write(
            work.join("embeds/radicle.json"),
            format!(
                "{{\"delegates\":[\"did:key:{delegate}\"],\"payload\":{{\"xyz.radicle.project\":{{\"defaultBranch\":\"main\",\"description\":\"\",\"name\":\"site\"}}}},\"threshold\":1,\"visibility\":{{\"type\":\"public\"}}}}"
            ),
        )
        .expect("write identity");
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "identity"]);
        let identity = git(&work, &["rev-parse", "HEAD"]);
        let root_blob = git(&work, &["rev-parse", "HEAD:embeds/radicle.json"]);
        let rid = Rid::from(root_blob.parse::<Oid>().expect("root blob OID"));
        std::fs::write(work.join("README"), "initial\n").expect("write README");
        git(&work, &["add", "README"]);
        git(&work, &["commit", "-qm", "initial"]);
        let initial = git(&work, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("README"), "later\n").expect("write README");
        git(&work, &["commit", "-qam", "later"]);
        let tip = git(&work, &["rev-parse", "HEAD"]);
        let storage = self.home.join("storage").join(rid.canonical());
        git(
            &self.root.0,
            &[
                "clone",
                "-q",
                "--bare",
                work.to_str().expect("UTF-8"),
                storage.to_str().expect("UTF-8"),
            ],
        );
        let namespace = format!("refs/namespaces/{delegate}");
        for (reference, oid) in [
            (format!("{namespace}/refs/heads/main"), &tip),
            (format!("{namespace}/refs/rad/root"), &identity),
            (format!("{namespace}/refs/rad/sigrefs"), &identity),
            ("refs/rad/id".to_owned(), &identity),
        ] {
            git(&storage, &["update-ref", &reference, oid]);
        }
        (rid.to_string(), initial)
    }

    /// Delete `rid`'s pending row, as if its reconciliation had settled.
    pub fn settle(&self, rid: &str) {
        sqlite::open(&self.ledger)
            .expect("open ledger")
            .execute(format!("DELETE FROM pending WHERE rid = '{rid}'"))
            .expect("settle pending row");
    }
}

#[cfg(test)]
pub(crate) use keys::{key, nid, sign};

/// Keys and signatures for the crate's own unit tests.
#[cfg(test)]
mod keys {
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
}
