//! Registry signatures interoperate with OpenSSH's `ssh-keygen -Y`.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use base64ct::{Base64, Encoding as _};
use registry_cli::http::auth::verify;
use registry_cli::http::message::NAMESPACE;
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::KeyData;
use ssh_key::{HashAlg, LineEnding, PrivateKey, PublicKey};
use weforge_seed_radicle::Nid;
use weforge_test_fixture::TempDir;

const TEXT: &[u8] = b"weforge-registry-v1\nhost seed.example.com\naction add\n\
rid rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c\n\
challenge 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\n";

fn ssh_keygen(arguments: &[&str]) {
    let output = Command::new("ssh-keygen")
        .args(arguments)
        .output()
        .expect("OpenSSH ssh-keygen must be installed for the registry suites");
    assert!(
        output.status.success(),
        "ssh-keygen {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Generate a `kind` key in `directory`, sign `TEXT` with it, and return the
/// signature blob decoded from the PEM body and the key's path.
fn keygen_signature(directory: &Path, kind: &str) -> (Vec<u8>, std::path::PathBuf) {
    let key = directory.join(format!("{kind}-key"));
    let key_text = key.to_str().expect("UTF-8 key path");
    ssh_keygen(&["-q", "-t", kind, "-N", "", "-f", key_text]);
    let message = directory.join(format!("{kind}-message"));
    fs::write(&message, TEXT).expect("write message");
    ssh_keygen(&[
        "-Y",
        "sign",
        "-f",
        key_text,
        "-n",
        NAMESPACE,
        message.to_str().expect("UTF-8"),
    ]);
    let pem = fs::read_to_string(message.with_extension("sig")).expect("read signature");
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    (Base64::decode_vec(&body).expect("PEM body is base64"), key)
}

#[test]
fn an_ssh_keygen_signature_verifies_and_names_its_key() {
    let root = TempDir::new();
    let (blob, key) = keygen_signature(&root.0, "ed25519");
    let public = PublicKey::read_openssh_file(&key.with_extension("pub")).expect("public key");
    let KeyData::Ed25519(expected) = public.key_data() else {
        panic!("generated key is Ed25519");
    };
    assert_eq!(verify(TEXT, &blob), Ok(Nid::from(*expected)));
}

#[test]
fn an_ecdsa_signature_is_refused() {
    let root = TempDir::new();
    let (blob, _) = keygen_signature(&root.0, "ecdsa");
    // Without ssh-key's `ecdsa` feature the blob may not even decode; either
    // way it must be refused.
    assert!(verify(TEXT, &blob).is_err());
}

#[test]
fn a_registry_signature_passes_ssh_keygen_verify() {
    let root = TempDir::new();
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
    let signature = key.sign(NAMESPACE, HashAlg::Sha512, TEXT).expect("sign");
    let signature_path = root.0.join("registry.sig");
    fs::write(
        &signature_path,
        signature.to_pem(LineEnding::LF).expect("PEM"),
    )
    .expect("write");
    let signers = root.0.join("allowed_signers");
    fs::write(
        &signers,
        format!(
            "registry {}\n",
            key.public_key().to_openssh().expect("OpenSSH key")
        ),
    )
    .expect("write allowed signers");

    let mut child = Command::new("ssh-keygen")
        .args([
            "-Y",
            "verify",
            "-f",
            signers.to_str().expect("UTF-8"),
            "-I",
            "registry",
            "-n",
            NAMESPACE,
            "-s",
            signature_path.to_str().expect("UTF-8"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("OpenSSH ssh-keygen must be installed for the registry suites");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(TEXT)
        .expect("write text");
    let output = child.wait_with_output().expect("wait for ssh-keygen");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
