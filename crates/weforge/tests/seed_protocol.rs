use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use weforge::{
    seed::protocol::{self, Action, ProtocolError, RecoveryAction},
    state::{SeedBinding, SeedTarget},
};

const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
const OID: &str = "0123456789abcdef0123456789abcdef01234567";

fn target() -> SeedTarget {
    SeedTarget {
        rid: RID.into(),
        creator_nid: NID.into(),
        branch: "refs/heads/main".into(),
        initial_commit: OID.into(),
        initial_tree: OID.into(),
    }
}

fn certificate_hashes(path: &std::path::Path) -> Vec<String> {
    let der = Command::new("openssl")
        .args(["x509", "-in"])
        .arg(path)
        .args(["-outform", "DER"])
        .output()
        .unwrap();
    assert!(der.status.success());
    vec![format!("{:x}", Sha256::digest(der.stdout))]
}
fn rid_object_id() -> String {
    let rid = ::radicle::identity::RepoId::from_str(RID).unwrap();
    format!("{}", *rid)
}
fn response(value: serde_json::Value) -> Result<protocol::ValidatedResponse, ProtocolError> {
    protocol::validate_response(
        &serde_json::to_vec(&value).unwrap(),
        Action::Get,
        &target(),
        NID,
    )
}
fn record(receipt: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"rid":RID,"receiver_nid":NID,"target":{"creator_nid":NID,"branch":"refs/heads/main","initial_commit":OID},"accepted_at":"2026-09-20T12:00:00Z","receipt":receipt})
}
fn base() -> serde_json::Value {
    serde_json::json!({"version":1,"action":"get","rid":RID,"ok":true,"record":record(serde_json::Value::Null),"verification":"not-run","error":null,"recovery":{"action":"resume","retryable":true,"after_seconds":0}})
}

#[test]
fn request_payload_is_exact_and_target_bound() {
    let payload = protocol::request_payload(Action::Accept, NID, &target()).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&payload).unwrap()["target"]["initial_commit"],
        OID
    );
    assert!(
        protocol::request_payload(
            Action::Get,
            NID,
            &SeedTarget {
                initial_commit: "BAD".into(),
                ..target()
            }
        )
        .is_err()
    );
}

#[test]
fn response_is_closed_and_requires_nullable_members() {
    assert!(response(base()).is_ok());
    let duplicate = format!(
        "{{\"version\":1,\"version\":1,{}",
        serde_json::to_string(&base())
            .unwrap()
            .trim_start_matches('{')
    );
    assert_eq!(
        protocol::validate_response(duplicate.as_bytes(), Action::Get, &target(), NID).unwrap_err(),
        ProtocolError::InvalidResponse
    );
    let mut unknown = base();
    unknown["unexpected"] = serde_json::json!(true);
    assert_eq!(
        response(unknown).unwrap_err(),
        ProtocolError::InvalidResponse
    );
    let mut absent = base();
    absent.as_object_mut().unwrap().remove("recovery");
    assert_eq!(
        response(absent).unwrap_err(),
        ProtocolError::InvalidResponse
    );
}

#[test]
fn validates_all_closed_error_recovery_mappings() {
    let cases = [
        ("not-found", "accept", false, 0),
        ("target-conflict", "correct-request", false, 0),
        ("invalid-input", "correct-request", false, 0),
        ("invalid-json", "correct-request", false, 0),
        ("invalid-schema", "correct-request", false, 0),
        ("invalid-option", "correct-request", false, 0),
        ("invalid-rid", "correct-request", false, 0),
        ("invalid-nid", "correct-request", false, 0),
        ("invalid-branch", "correct-request", false, 0),
        ("invalid-commit", "correct-request", false, 0),
        ("invalid-request", "correct-request", false, 0),
        ("unauthenticated", "correct-request", false, 0),
        ("forbidden", "correct-request", false, 0),
        ("unsupported-schema", "operator", false, 0),
        ("profile-conflict", "operator", false, 0),
        ("corrupt-state", "operator", false, 0),
        ("corrupt-record", "operator", false, 0),
        ("profile-precondition", "operator", false, 0),
        ("policy-read-failed", "operator", false, 0),
        ("policy-conflict", "operator", false, 0),
        ("not-public", "operator", false, 0),
        ("native-incompatible", "operator", false, 0),
        ("policy-apply-failed", "operator", false, 0),
        ("radicle-command-failed", "operator", false, 0),
        ("content-invalid", "operator", false, 0),
        ("unsafe-storage", "operator", false, 0),
        ("unsupported-external-objects", "operator", false, 0),
        ("identity-mismatch", "operator", false, 0),
        ("identity-inspection-failed", "operator", false, 0),
        ("target-not-in-branch", "operator", false, 0),
        ("git-command-failed", "operator", false, 0),
        ("radicle-command-timeout", "get", true, 1),
        ("content-unavailable", "get", true, 1),
        ("timeout", "get", true, 1),
        ("fetch-failed", "get", true, 1),
        ("state-changed", "get", true, 1),
        ("database-contention", "get", true, 1),
        ("storage-failed", "get", true, 1),
        ("operation-failed", "get", true, 1),
        ("interrupted", "get", true, 1),
        ("stale-request", "get", true, 0),
        ("busy", "get", true, 1),
        ("deadline", "get", true, 1),
        ("service-failed", "get", true, 1),
    ];
    for (code, action, retryable, after_seconds) in cases {
        let value = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":false,"record":null,"verification":"not-run","error":{"code":code,"message":"fixed"},"recovery":{"action":action,"retryable":retryable,"after_seconds":after_seconds}});
        assert_eq!(response(value).unwrap().remote_code.as_deref(), Some(code));
    }
}

#[test]
fn rejects_wrong_binding_and_historical_receipt_on_failure() {
    let mut wrong = base();
    wrong["record"]["receiver_nid"] =
        serde_json::json!("z6Mkhf7c8BEZGBcXTDW95X5STpsf5jZyTPQVZcPEHoxrxvGJ");
    assert_eq!(response(wrong).unwrap_err(), ProtocolError::InvalidResponse);
    let receipt = serde_json::json!({"schema_version":1,"rid":RID,"target":{"creator_nid":NID,"branch":"refs/heads/main","initial_commit":OID},"receiver_nid":NID,"identity_root_commit":OID,"identity_root_blob":rid_object_id(),"identity_commit":OID,"initial_tree":OID,"branch_tip":OID,"sigrefs_commit":OID,"visibility":"public","verified_at":"2026-09-20T12:00:00Z","native_version":"1.10.3"});
    let valid = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":true,"record":record(receipt.clone()),"verification":"not-run","error":null,"recovery":null});
    assert!(response(valid).unwrap().historical);
    let mut wrong_tree = receipt.clone();
    wrong_tree["initial_tree"] = serde_json::json!("f".repeat(40));
    let wrong_tree = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":true,"record":record(wrong_tree),"verification":"not-run","error":null,"recovery":null});
    assert_eq!(
        response(wrong_tree).unwrap_err(),
        ProtocolError::InvalidResponse
    );
    let mut wrong_identity = receipt.clone();
    wrong_identity["identity_root_blob"] = serde_json::json!("a".repeat(40));
    let wrong_identity = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":true,"record":record(wrong_identity),"verification":"not-run","error":null,"recovery":null});
    assert_eq!(
        response(wrong_identity).unwrap_err(),
        ProtocolError::InvalidResponse
    );
    let mut malformed = receipt.clone();
    malformed["verified_at"] = serde_json::json!("yesterday");
    let invalid_time = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":true,"record":record(malformed),"verification":"not-run","error":null,"recovery":null});
    assert_eq!(
        response(invalid_time).unwrap_err(),
        ProtocolError::InvalidResponse
    );
    let failed = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":false,"record":record(receipt),"verification":"not-run","error":{"code":"busy","message":"fixed"},"recovery":{"action":"get","retryable":true,"after_seconds":1}});
    assert_eq!(
        response(failed).unwrap_err(),
        ProtocolError::InvalidResponse
    );
}

#[test]
fn next_action_only_exposes_retryable_service_advice() {
    let value = serde_json::json!({"version":1,"action":"get","rid":RID,"ok":false,"record":null,"verification":"not-run","error":{"code":"busy","message":"fixed"},"recovery":{"action":"get","retryable":true,"after_seconds":1}});
    assert_eq!(
        protocol::next_action(&response(value).unwrap()),
        Some(RecoveryAction::Get)
    );
}

#[test]
fn openssl_trace_requires_client_hello_progress() {
    assert!(!is_tls_client_hello_progress(
        "SSL_accept:before SSL initialization"
    ));
    assert!(is_tls_client_hello_progress(
        "SSL_accept:SSLv3/TLS read client hello"
    ));
}

#[test]
fn sshsig_sha512_pem_is_accepted_only_for_its_namespace_and_message() {
    use std::{
        fs,
        process::{Command, Stdio},
    };
    let temp = tempfile::tempdir().unwrap();
    let key = temp.path().join("key");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success()
    );
    let key = ssh_key::PrivateKey::read_openssh_file(&key).unwrap();
    let message = b"weforge-seed-v1\0bound service audience and payload";
    let signature =
        ssh_key::SshSig::sign(&key, "weforge-seed-v1", ssh_key::HashAlg::Sha512, message)
            .unwrap()
            .to_pem(ssh_key::LineEnding::LF)
            .unwrap();
    let message_path = temp.path().join("message");
    let signature_path = temp.path().join("signature");
    let allowed = temp.path().join("allowed-signers");
    fs::write(&message_path, message).unwrap();
    fs::write(&signature_path, signature).unwrap();
    fs::write(
        &allowed,
        format!("creator {}\n", key.public_key().to_openssh().unwrap()),
    )
    .unwrap();
    let verify = |namespace: &str, text: &[u8]| {
        fs::write(&message_path, text).unwrap();
        Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f"])
            .arg(&allowed)
            .args(["-I", "creator", "-n", namespace, "-s"])
            .arg(&signature_path)
            .stdin(fs::File::open(&message_path).unwrap())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(verify("weforge-seed-v1", message));
    assert!(!verify("other", message));
    assert!(!verify("weforge-seed-v1", b"altered"));
}

#[test]
fn tls_hostname_failure_is_not_a_retryable_protocol_response() {
    struct NeverSigner;
    impl protocol::RequestSigner for NeverSigner {
        fn public_key_bytes(&self) -> [u8; 32] {
            [0; 32]
        }
        fn sign_before(
            &self,
            _: &[u8],
            _: Instant,
        ) -> Result<[u8; 64], weforge::report::SetupError> {
            Err(weforge::report::SetupError::new(
                weforge::report::ErrorCode::CredentialRequired,
                "not reached",
            ))
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let cert = temp.path().join("cert.pem");
    let key = temp.path().join("key.pem");
    make_test_certificate(&cert, &key);
    let server = OpenSslServer::start(&cert, &key);
    let config = weforge::seed::SeedConfig {
        binding: SeedBinding {
            service_host: "127.0.0.1".into(),
            service_port: server.port,
            server_name: "wrong.example".into(),
            ca_hashes: certificate_hashes(&cert),
            ca_file: cert,
            receiver_nid: NID.into(),
            receiver_address: "127.0.0.1:8776".into(),
        },
    };
    let error = weforge::seed::request_once(
        &config,
        Action::Get,
        &target(),
        &NeverSigner,
        &weforge::process::Processes::new(temp.path()),
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    assert!(server.client_hello_progress.load(Ordering::Acquire));
    assert_eq!(
        error.code,
        weforge::report::ErrorCode::ToolVerificationFailed
    );
}

#[test]
fn signer_failure_stays_local_and_is_not_relabelled_as_transport() {
    struct FailingSigner;
    impl protocol::RequestSigner for FailingSigner {
        fn public_key_bytes(&self) -> [u8; 32] {
            [0; 32]
        }
        fn sign_before(
            &self,
            _: &[u8],
            _: Instant,
        ) -> Result<[u8; 64], weforge::report::SetupError> {
            Err(weforge::report::SetupError::new(
                weforge::report::ErrorCode::ToolFailed,
                "agent socket refused the request",
            ))
        }
    }
    let error = protocol::sshsig(
        &FailingSigner,
        &[0; 32],
        b"verified leaf",
        b"payload",
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap_err();
    assert_eq!(error.code, weforge::report::ErrorCode::ToolFailed);
    assert!(error.message.starts_with("Native seed signer failure:"));
}

#[test]
fn prepared_client_does_not_read_ca_after_the_confirmation_deadline_starts() {
    struct NeverSigner;
    impl protocol::RequestSigner for NeverSigner {
        fn public_key_bytes(&self) -> [u8; 32] {
            [0; 32]
        }
        fn sign_before(
            &self,
            _: &[u8],
            _: Instant,
        ) -> Result<[u8; 64], weforge::report::SetupError> {
            unreachable!("the wrong TLS name rejects before signing")
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let cert = temp.path().join("cert.pem");
    let key = temp.path().join("key.pem");
    make_test_certificate(&cert, &key);
    let server = OpenSslServer::start(&cert, &key);
    let config = weforge::seed::SeedConfig {
        binding: SeedBinding {
            service_host: "127.0.0.1".into(),
            service_port: server.port,
            server_name: "wrong.example".into(),
            ca_hashes: certificate_hashes(&cert),
            ca_file: cert.clone(),
            receiver_nid: NID.into(),
            receiver_address: "127.0.0.1:8776".into(),
        },
    };
    let prepared = weforge::seed::prepare(&config).unwrap();
    fs::remove_file(cert).unwrap();
    let error = weforge::seed::request_prepared(
        &prepared,
        Action::Get,
        &target(),
        &NeverSigner,
        &weforge::process::Processes::new(temp.path()),
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(
        error.code,
        weforge::report::ErrorCode::ToolVerificationFailed
    );
    assert!(server.client_hello_progress.load(Ordering::Acquire));
}

#[test]
fn prepare_rejects_ca_material_changed_after_configuration_validation() {
    let temp = tempfile::tempdir().unwrap();
    let ca = temp.path().join("ca.pem");
    let key = temp.path().join("key.pem");
    let replacement = temp.path().join("replacement.pem");
    let replacement_key = temp.path().join("replacement-key.pem");
    make_test_certificate(&ca, &key);
    make_test_certificate(&replacement, &replacement_key);
    let config_path = temp.path().join("seed.json");
    fs::write(
        &config_path,
        format!(
            r#"{{"version":1,"service":{{"host":"127.0.0.1","port":8443,"server_name":"localhost","ca_file":"{}"}},"seed":{{"nid":"{}","address":"127.0.0.1:8776"}}}}"#,
            ca.display(), NID
        ),
    )
    .unwrap();
    let config = weforge::seed::SeedConfig::from_path(&config_path).unwrap();
    fs::copy(&replacement, &ca).unwrap();
    let error = match weforge::seed::prepare(&config) {
        Ok(_) => panic!("changed CA material must not produce a prepared client"),
        Err(error) => error,
    };
    assert_eq!(
        error.code,
        weforge::report::ErrorCode::ToolVerificationFailed
    );
}

#[test]
fn tls_deadline_is_parent_bounded_against_trickled_server_bytes() {
    struct NeverSigner;
    impl protocol::RequestSigner for NeverSigner {
        fn public_key_bytes(&self) -> [u8; 32] {
            [0; 32]
        }
        fn sign_before(
            &self,
            _: &[u8],
            _: std::time::Instant,
        ) -> Result<[u8; 64], weforge::report::SetupError> {
            Err(weforge::report::SetupError::new(
                weforge::report::ErrorCode::CredentialRequired,
                "not reached",
            ))
        }
    }

    let fixture = SlowTlsFixture::start();
    let started = std::time::Instant::now();
    let error = weforge::seed::request_once(
        &fixture.config,
        protocol::Action::Get,
        &target(),
        &NeverSigner,
        &weforge::process::Processes::new(fixture.temp.path()),
        started + Duration::from_millis(250),
    )
    .unwrap_err();
    let elapsed = started.elapsed();

    assert_eq!(error.code, weforge::report::ErrorCode::ToolFailed);
    assert!(
        error.message.contains("parent deadline"),
        "unexpected error: {}",
        error.message
    );
    assert!(elapsed >= Duration::from_millis(20), "elapsed: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "elapsed: {elapsed:?}");
    assert!(fixture.accepted.load(Ordering::Acquire));
    assert!(
        fixture.server.client_hello_progress.load(Ordering::Acquire),
        "OpenSSL did not report client-hello TLS progress"
    );
    assert!(fixture.trickled.load(Ordering::Acquire) >= 4);
    assert!(!fixture.stop.load(Ordering::Acquire));
}

struct OpenSslServer {
    child: Child,
    port: u16,
    client_hello_progress: Arc<AtomicBool>,
    output_thread: Option<JoinHandle<()>>,
}

impl OpenSslServer {
    fn start(cert: &std::path::Path, key: &std::path::Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut child = Command::new("openssl")
            .args([
                "s_server",
                "-quiet",
                "-state",
                "-accept",
                &port.to_string(),
                "-cert",
            ])
            .arg(cert)
            .args(["-key"])
            .arg(key)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let client_hello_progress = Arc::new(AtomicBool::new(false));
        let progress_for_thread = Arc::clone(&client_hello_progress);
        let stderr = child.stderr.take().unwrap();
        let output_thread = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if is_tls_client_hello_progress(&line) {
                    progress_for_thread.store(true, Ordering::Release);
                }
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        Self {
            child,
            port,
            client_hello_progress,
            output_thread: Some(output_thread),
        }
    }

    fn stop(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if self.child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(output_thread) = self.output_thread.take() {
            output_thread.join().unwrap();
        }
    }
}

impl Drop for OpenSslServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct SlowTlsFixture {
    temp: tempfile::TempDir,
    config: weforge::seed::SeedConfig,
    accepted: Arc<AtomicBool>,
    trickled: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    proxy_thread: Option<JoinHandle<()>>,
    server: OpenSslServer,
}

impl SlowTlsFixture {
    fn start() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let cert = temp.path().join("cert.pem");
        let key = temp.path().join("key.pem");
        make_test_certificate(&cert, &key);
        let server = OpenSslServer::start(&cert, &key);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicBool::new(false));
        let trickled = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let proxy_thread = Some(start_proxy(
            listener,
            ("127.0.0.1", server.port),
            Arc::clone(&accepted),
            Arc::clone(&trickled),
            Arc::clone(&stop),
        ));
        let config = weforge::seed::SeedConfig {
            binding: SeedBinding {
                service_host: "127.0.0.1".into(),
                service_port: proxy_port,
                server_name: "localhost".into(),
                ca_hashes: certificate_hashes(&cert),
                ca_file: cert,
                receiver_nid: NID.into(),
                receiver_address: "127.0.0.1:8776".into(),
            },
        };
        Self {
            temp,
            config,
            accepted,
            trickled,
            stop,
            proxy_thread,
            server,
        }
    }
}

impl Drop for SlowTlsFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.server.stop();
        if let Some(proxy_thread) = self.proxy_thread.take() {
            proxy_thread.join().unwrap();
        }
    }
}

fn start_proxy(
    listener: TcpListener,
    backend: (&str, u16),
    accepted: Arc<AtomicBool>,
    trickled: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    let backend = format!("{}:{}", backend.0, backend.1);
    std::thread::spawn(move || {
        let mut client = None;
        let mut upstream = None;
        let mut to_upstream = Vec::new();
        let mut to_client = std::collections::VecDeque::new();
        let mut next_byte = Instant::now();
        let mut buffer = [0u8; 16 * 1024];
        while !stop.load(Ordering::Acquire) {
            if client.is_none() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(true).unwrap();
                        accepted.store(true, Ordering::Release);
                        client = Some(stream);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
            if client.is_some()
                && upstream.is_none()
                && let Ok(stream) =
                    TcpStream::connect_timeout(&backend.parse().unwrap(), Duration::from_millis(20))
            {
                stream.set_nonblocking(true).unwrap();
                upstream = Some(stream);
            }
            if let (Some(client_stream), Some(upstream_stream)) =
                (client.as_mut(), upstream.as_mut())
            {
                match client_stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => to_upstream.extend_from_slice(&buffer[..count]),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
                if !to_upstream.is_empty() {
                    match upstream_stream.write(&to_upstream) {
                        Ok(count) => {
                            to_upstream.drain(..count);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => break,
                    }
                }
                match upstream_stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => to_client.extend(&buffer[..count]),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
                if !to_client.is_empty() && Instant::now() >= next_byte {
                    let byte = [*to_client.front().unwrap()];
                    match client_stream.write(&byte) {
                        Ok(1) => {
                            to_client.pop_front();
                            trickled.fetch_add(1, Ordering::AcqRel);
                            next_byte = Instant::now() + Duration::from_millis(10);
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => break,
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if let Some(stream) = client {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(stream) = upstream {
            let _ = stream.shutdown(Shutdown::Both);
        }
    })
}

fn is_tls_client_hello_progress(line: &str) -> bool {
    line.trim() == "SSL_accept:SSLv3/TLS read client hello"
}

fn make_test_certificate(cert: &std::path::Path, key: &std::path::Path) {
    assert!(
        Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost",
                "-keyout"
            ])
            .arg(key)
            .args(["-out"])
            .arg(cert)
            .args(["-days", "1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}
