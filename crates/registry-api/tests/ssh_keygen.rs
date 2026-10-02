//! Registry signatures interoperate with OpenSSH's `ssh-keygen -Y`: anyone
//! can check a request with `ssh-keygen -Y verify`, and a client may sign
//! with `ssh-keygen -Y sign`. Needs OpenSSH `ssh-keygen`.

use std::convert::Infallible;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64ct::{Base64, Encoding as _};
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::KeyData;
use ssh_key::{LineEnding, PrivateKey, PublicKey};
use weforge_registry_api::{
    Action, Authorization, Challenge, NAMESPACE, NodeId, canonical_rid, sign, signed_text, verify,
};

const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

fn text() -> Vec<u8> {
    signed_text(
        "seed.weforge.build",
        Action::Add,
        &canonical_rid(RID).expect("RID"),
        &HEX.parse::<Challenge>().expect("challenge"),
    )
}

fn temporary() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("wf-api-")
        .tempdir_in("/tmp")
        .expect("temporary directory")
}

fn ssh_keygen(arguments: &[&str]) {
    let output = Command::new("ssh-keygen")
        .args(arguments)
        .output()
        .expect("OpenSSH ssh-keygen must be installed for the registry API's tests");
    assert!(
        output.status.success(),
        "ssh-keygen {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Sign `message` with the key at `key` through `ssh-keygen -Y sign` and
/// return the PEM body: the canonical padded base64 of the binary signature.
fn keygen_sign(directory: &Path, key: &Path, message: &[u8]) -> String {
    let path = directory.join("message");
    fs::write(&path, message).expect("write message");
    ssh_keygen(&[
        "-Y",
        "sign",
        "-f",
        key.to_str().expect("UTF-8 key path"),
        "-n",
        NAMESPACE,
        path.to_str().expect("UTF-8 message path"),
    ]);
    fs::read_to_string(path.with_extension("sig"))
        .expect("read signature")
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect()
}

/// Whether `ssh-keygen -Y verify` accepts `body` as `key`'s signature over
/// `message` in `namespace`.
fn keygen_verifies(
    directory: &Path,
    key: &PrivateKey,
    namespace: &str,
    message: &[u8],
    body: &str,
) -> bool {
    let signature = directory.join("verify.sig");
    let wrapped = body
        .as_bytes()
        .chunks(70)
        .map(|chunk| std::str::from_utf8(chunk).expect("base64 is ASCII"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        &signature,
        format!("-----BEGIN SSH SIGNATURE-----\n{wrapped}\n-----END SSH SIGNATURE-----\n"),
    )
    .expect("write signature");
    let signers = directory.join("allowed_signers");
    fs::write(
        &signers,
        format!(
            "registry {}\n",
            key.public_key().to_openssh().expect("OpenSSH public key")
        ),
    )
    .expect("write allowed signers");
    let mut child = Command::new("ssh-keygen")
        .args(["-Y", "verify", "-f"])
        .arg(&signers)
        .args(["-I", "registry", "-n", namespace, "-s"])
        .arg(&signature)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("OpenSSH ssh-keygen must be installed for the registry API's tests");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(message)
        .expect("write message");
    child.wait().expect("wait for ssh-keygen").success()
}

/// A deterministic Ed25519 key, also written where `ssh-keygen` can use it.
fn key_file(directory: &Path) -> (PrivateKey, PathBuf) {
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
    let path = directory.join("ed25519-key");
    key.write_openssh_file(&path, LineEnding::LF)
        .expect("write private key");
    (key, path)
}

/// The raw Ed25519 signature of `message`: what a client's signer returns.
fn raw(key: &impl ssh_key::SigningKey, message: &[u8]) -> [u8; 64] {
    key.try_sign(message)
        .expect("sign")
        .as_bytes()
        .try_into()
        .expect("an Ed25519 signature is 64 bytes")
}

#[test]
fn a_registry_signature_is_the_one_ssh_keygen_makes_and_verifies() {
    let root = temporary();
    let (key, path) = key_file(root.path());
    let public = key.public_key().key_data().ed25519().expect("Ed25519").0;
    let blob = sign(public, &text(), |preimage| {
        Ok::<_, Infallible>(raw(&key, preimage))
    })
    .expect("sign");
    let header = Authorization {
        challenge: HEX.parse().expect("challenge"),
        signature: blob.clone(),
    }
    .to_header();
    let body = Base64::encode_string(&blob);
    assert!(
        header.ends_with(&format!("signature=\"{body}\"")),
        "{header}"
    );

    assert_eq!(keygen_sign(root.path(), &path, &text()), body);
    assert!(keygen_verifies(
        root.path(),
        &key,
        NAMESPACE,
        &text(),
        &body
    ));
    assert!(!keygen_verifies(root.path(), &key, "file", &text(), &body));
    assert!(!keygen_verifies(
        root.path(),
        &key,
        NAMESPACE,
        b"changed message",
        &body
    ));
}

#[test]
fn an_ssh_keygen_signature_verifies_and_names_its_key() {
    let root = temporary();
    let key = root.path().join("generated");
    let key_text = key.to_str().expect("UTF-8 key path");
    ssh_keygen(&["-q", "-t", "ed25519", "-N", "", "-f", key_text]);
    let body = keygen_sign(root.path(), &key, &text());
    let public = PublicKey::read_openssh_file(&key.with_extension("pub")).expect("public key");
    let KeyData::Ed25519(expected) = public.key_data() else {
        panic!("generated key is Ed25519");
    };
    assert_eq!(
        verify(
            &text(),
            &Base64::decode_vec(&body).expect("PEM body is base64")
        ),
        Ok(NodeId::from(expected.0))
    );
}

#[test]
fn an_ecdsa_signature_is_refused() {
    let root = temporary();
    let key = root.path().join("ecdsa");
    ssh_keygen(&[
        "-q",
        "-t",
        "ecdsa",
        "-N",
        "",
        "-f",
        key.to_str().expect("UTF-8 key path"),
    ]);
    let body = keygen_sign(root.path(), &key, &text());
    // Without ssh-key's `ecdsa` feature the blob may not even decode; either
    // way it must be refused.
    assert!(
        verify(
            &text(),
            &Base64::decode_vec(&body).expect("PEM body is base64")
        )
        .is_err()
    );
}
