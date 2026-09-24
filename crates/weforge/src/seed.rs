//! Development-only seed configuration and the public-created journal seam.
//!
//! The network client deliberately does not live here yet. Task 1 validates
//! the explicit fixture configuration and records its normalized identity;
//! later tasks add the bounded protocol client without changing this journal
//! boundary.

pub mod protocol;

use crate::{
    report::{ErrorCode, SetupError},
    state::SeedBinding,
};
use base64::Engine as _;
use rustls::{
    RootCertStore,
    pki_types::{
        CertificateDer,
        pem::{PemObject, SectionKind},
    },
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{IpAddr, SocketAddr},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

pub const CONFIG_ENV: &str = "WEFORGE_DEV_SEED_CONFIG";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedConfig {
    pub binding: SeedBinding,
}

/// All local TLS and endpoint work needed by a confirmation attempt. This is
/// deliberately separate from `SeedConfig`: an operation may retain its
/// serializable binding, while its foreground confirmation owns this ephemeral
/// prepared client and starts its deadline only after preparation succeeds.
#[derive(Clone)]
pub struct PreparedSeedClient {
    tls: std::sync::Arc<rustls::ClientConfig>,
    server_name: rustls::pki_types::ServerName<'static>,
    address: SocketAddr,
    receiver_nid: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    version: u32,
    service: ServiceConfig,
    seed: SeedConfigFile,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceConfig {
    host: String,
    port: u16,
    server_name: String,
    ca_file: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedConfigFile {
    nid: String,
    address: String,
}

impl SeedConfig {
    pub fn from_path(path: &Path) -> Result<Self, SetupError> {
        if !path.is_absolute() {
            return Err(invalid_config(
                "WEFORGE_DEV_SEED_CONFIG must name an absolute file.",
            ));
        }
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            SetupError::new(
                ErrorCode::MissingPrerequisite,
                format!("Development seed configuration is unavailable: {error}."),
            )
        })?;
        if !metadata.is_file() {
            return Err(invalid_config(
                "Development seed configuration must be an ordinary file.",
            ));
        }
        let bytes = read_capped(path, 16 * 1024, "Development seed configuration")?;
        let value: ConfigFile = serde_json::from_slice(&bytes).map_err(|_| {
            invalid_config("Development seed configuration is malformed or contains unknown or duplicate fields.")
        })?;
        if value.version != 1 || value.service.port == 0 {
            return Err(invalid_config(
                "Development seed configuration has an unsupported version or port.",
            ));
        }
        let host = IpAddr::from_str(&value.service.host).map_err(|_| {
            invalid_config("Seed service host must be a numeric IPv4 or IPv6 address.")
        })?;
        let server_name = normalize_server_name(&value.service.server_name)?;
        let address = SocketAddr::from_str(&value.seed.address).map_err(|_| {
            invalid_config("Seed receiver address must be a numeric IP address and port.")
        })?;
        if address.port() == 0 || !valid_nid(&value.seed.nid) {
            return Err(invalid_config(
                "Seed receiver NID or address is not canonical.",
            ));
        }
        let ca_file = if value.service.ca_file.is_absolute() {
            value.service.ca_file
        } else {
            return Err(invalid_config(
                "Seed service ca_file must be an absolute path.",
            ));
        };
        let ca_metadata = fs::symlink_metadata(&ca_file).map_err(|error| {
            SetupError::new(
                ErrorCode::MissingPrerequisite,
                format!("Seed service CA file cannot be read: {error}."),
            )
        })?;
        if !ca_metadata.is_file() {
            return Err(invalid_config(
                "Seed service CA file must be an ordinary file.",
            ));
        }
        let ca_bytes = read_capped(&ca_file, 64 * 1024, "Seed service CA file")?;
        let (_, ca_hashes) = normalized_certificates(pem_certificates(&ca_bytes)?)?;
        Ok(Self {
            binding: SeedBinding {
                service_host: host.to_string(),
                service_port: value.service.port,
                server_name,
                ca_file,
                ca_hashes,
                receiver_nid: value.seed.nid,
                receiver_address: address.to_string(),
            },
        })
    }

    pub fn binding_matches(&self, recorded: &SeedBinding) -> bool {
        self.binding.service_host == recorded.service_host
            && self.binding.service_port == recorded.service_port
            && self.binding.server_name == recorded.server_name
            && self.binding.ca_hashes == recorded.ca_hashes
            && self.binding.receiver_nid == recorded.receiver_nid
            && self.binding.receiver_address == recorded.receiver_address
    }
}

pub fn parse_timeout(value: &str) -> Result<Duration, SetupError> {
    let (digits, multiplier) = if let Some(value) = value.strip_suffix("ms") {
        (value, 1u64)
    } else if let Some(value) = value.strip_suffix('s') {
        (value, 1_000)
    } else if let Some(value) = value.strip_suffix('m') {
        (value, 60_000)
    } else if let Some(value) = value.strip_suffix('h') {
        (value, 3_600_000)
    } else {
        return Err(invalid_duration());
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_duration());
    }
    let amount = digits.parse::<u64>().map_err(|_| invalid_duration())?;
    let millis = amount
        .checked_mul(multiplier)
        .ok_or_else(invalid_duration)?;
    let duration = Duration::from_millis(millis);
    if std::time::Instant::now().checked_add(duration).is_none() || duration.is_zero() {
        return Err(invalid_duration());
    }
    Ok(duration)
}

pub fn configured(
    path: Option<&Path>,
    inline: Option<&SeedConfig>,
) -> Result<SeedConfig, SetupError> {
    if let Some(config) = inline {
        return Ok(config.clone());
    }
    let path = path.ok_or_else(|| {
        SetupError::new(
            ErrorCode::MissingPrerequisite,
            format!("{CONFIG_ENV} must name an explicit development seed configuration file."),
        )
    })?;
    SeedConfig::from_path(path)
}

/// Read and validate every local service input before the public confirmation
/// deadline exists. No filesystem parsing or trust-store construction is left
/// to `request_prepared`.
pub fn prepare(config: &SeedConfig) -> Result<PreparedSeedClient, SetupError> {
    use rustls::{ClientConfig, pki_types::ServerName};

    let ca = read_capped(&config.binding.ca_file, 64 * 1024, "Seed service CA file")
        .map_err(|_| seed_failure("Seed service CA material cannot be read."))?;
    let (certificates, hashes) = normalized_certificates(
        pem_certificates(&ca).map_err(|_| seed_failure("Seed service CA material is invalid."))?,
    )
    .map_err(|_| seed_failure("Seed service CA material is invalid."))?;
    if hashes != config.binding.ca_hashes {
        return Err(seed_rejected(
            "Seed service CA material changed after configuration validation.",
        ));
    }
    let mut roots = RootCertStore::empty();
    for der in certificates {
        roots
            .add(CertificateDer::from(der))
            .map_err(|_| seed_failure("Seed service CA material is invalid."))?;
    }
    let server_name = ServerName::try_from(config.binding.server_name.clone())
        .map_err(|_| seed_failure("Seed service TLS name is invalid."))?;
    let address: SocketAddr = format!(
        "{}:{}",
        config.binding.service_host, config.binding.service_port
    )
    .parse()
    .map_err(|_| seed_failure("Seed service address is invalid."))?;
    Ok(PreparedSeedClient {
        tls: std::sync::Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        ),
        server_name,
        address,
        receiver_nid: config.binding.receiver_nid.clone(),
    })
}

/// Send one authenticated seed-service request.  This intentionally performs
/// no retry, journal update, node connection, or receipt persistence: callers
/// receive only a validated service result and Task 3 owns those decisions.
pub fn request_once<S: protocol::RequestSigner + ?Sized>(
    config: &SeedConfig,
    action: protocol::Action,
    target: &crate::state::SeedTarget,
    signer: &S,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<protocol::ValidatedResponse, SetupError> {
    let prepared = prepare(config)?;
    request_prepared(&prepared, action, target, signer, processes, deadline)
}

/// Send one request with local TLS/configuration preparation already complete.
/// This is the production confirmation path; its first instruction is a
/// deadline check so all remaining work is remote I/O, signing, or response
/// validation.
pub fn request_prepared<S: protocol::RequestSigner + ?Sized>(
    prepared: &PreparedSeedClient,
    action: protocol::Action,
    target: &crate::state::SeedTarget,
    signer: &S,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<protocol::ValidatedResponse, SetupError> {
    use rustls::ClientConnection;
    check_deadline(processes, deadline)?;
    let mut connection = ClientConnection::new(prepared.tls.clone(), prepared.server_name.clone())
        .map_err(|_| seed_failure("Seed service TLS configuration is invalid."))?;
    let stream = connect(prepared.address, processes, deadline)?;
    handshake(&mut connection, &stream, processes, deadline)?;
    let leaf = connection
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or_else(|| seed_rejected("Seed service supplied no verified leaf certificate."))?
        .as_ref()
        .to_vec();
    let challenge = read_line(
        &mut connection,
        &stream,
        protocol::MAX_CHALLENGE,
        processes,
        deadline,
    )?;
    let nonce = parse_challenge(&challenge)?;
    let signer_nid = target.creator_nid.as_str();
    let payload = protocol::request_payload(action, signer_nid, target).map_err(seed_protocol)?;
    let signature = protocol::sshsig(
        signer,
        &nonce,
        &leaf,
        &payload,
        deadline.min(std::time::Instant::now() + Duration::from_secs(3)),
    )?;
    let request = serde_json::to_vec(&serde_json::json!({"version":1,"payload":base64::engine::general_purpose::STANDARD.encode(payload),"signature":signature}))
        .map_err(|_| seed_failure("Could not encode seed request."))?;
    if request.len() + 1 > protocol::MAX_REQUEST {
        return Err(seed_rejected("Seed request exceeds its protocol limit."));
    }
    let mut request = request;
    request.push(b'\n');
    connection
        .writer()
        .write_all(&request)
        .map_err(|_| seed_failure("Could not queue seed request."))?;
    flush(&mut connection, &stream, processes, deadline)?;
    let response = read_line(
        &mut connection,
        &stream,
        protocol::MAX_RESPONSE,
        processes,
        deadline,
    )?;
    protocol::validate_response(&response, action, target, &prepared.receiver_nid)
        .map_err(seed_protocol)
}

fn parse_challenge(bytes: &[u8]) -> Result<[u8; 32], SetupError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Challenge {
        version: u8,
        nonce: String,
        expires_in: u64,
    }
    let challenge: Challenge = serde_json::from_slice(bytes)
        .map_err(|_| seed_rejected("Seed service challenge is malformed."))?;
    if challenge.version != 1
        || challenge.expires_in == 0
        || challenge.expires_in > 15
        || challenge.nonce.len() != 64
        || !challenge
            .nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(seed_rejected("Seed service challenge is invalid."));
    }
    let mut nonce = [0u8; 32];
    let (pairs, remainder) = challenge.nonce.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(seed_rejected("Seed service challenge is invalid."));
    }
    for (index, pair) in pairs.iter().enumerate() {
        nonce[index] = u8::from_str_radix(std::str::from_utf8(pair).unwrap_or_default(), 16)
            .map_err(|_| seed_rejected("Seed service challenge is invalid."))?;
    }
    Ok(nonce)
}

fn connect(
    address: SocketAddr,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<std::net::TcpStream, SetupError> {
    use std::os::fd::FromRawFd;
    let phase = deadline.min(std::time::Instant::now() + Duration::from_secs(5));
    check_deadline(processes, phase)?;
    let (domain, storage, length) = match address {
        SocketAddr::V4(address) => {
            let mut value: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            value.sin_family = libc::AF_INET as _;
            value.sin_port = address.port().to_be();
            value.sin_addr = libc::in_addr {
                s_addr: u32::from_ne_bytes(address.ip().octets()),
            };
            let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&value as *const libc::sockaddr_in).cast::<u8>(),
                    (&mut storage as *mut libc::sockaddr_storage).cast::<u8>(),
                    std::mem::size_of::<libc::sockaddr_in>(),
                );
            }
            (
                libc::AF_INET,
                storage,
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        }
        SocketAddr::V6(address) => {
            let mut value: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            value.sin6_family = libc::AF_INET6 as _;
            value.sin6_port = address.port().to_be();
            value.sin6_flowinfo = address.flowinfo();
            value.sin6_scope_id = address.scope_id();
            value.sin6_addr = libc::in6_addr {
                s6_addr: address.ip().octets(),
            };
            let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&value as *const libc::sockaddr_in6).cast::<u8>(),
                    (&mut storage as *mut libc::sockaddr_storage).cast::<u8>(),
                    std::mem::size_of::<libc::sockaddr_in6>(),
                );
            }
            (
                libc::AF_INET6,
                storage,
                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
            )
        }
    };
    let fd = unsafe { libc::socket(domain, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(seed_failure("Could not create seed transport."));
    }
    let stream = unsafe { std::net::TcpStream::from_raw_fd(fd) };
    stream
        .set_nonblocking(true)
        .map_err(|_| seed_failure("Could not configure seed transport."))?;
    let result = unsafe {
        libc::connect(
            fd,
            (&storage as *const libc::sockaddr_storage).cast(),
            length,
        )
    };
    if result == 0 {
        return Ok(stream);
    }
    let error = std::io::Error::last_os_error();
    if !matches!(
        error.raw_os_error(),
        Some(libc::EINPROGRESS | libc::EWOULDBLOCK | libc::EALREADY)
    ) {
        return Err(seed_failure("Could not connect to the seed service."));
    }
    wait(&stream, libc::POLLOUT, processes, phase)?;
    if stream
        .take_error()
        .map_err(|_| seed_failure("Could not inspect seed transport."))?
        .is_some()
    {
        return Err(seed_failure("Could not connect to the seed service."));
    }
    Ok(stream)
}

fn handshake(
    connection: &mut rustls::ClientConnection,
    stream: &std::net::TcpStream,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<(), SetupError> {
    let phase = deadline.min(std::time::Instant::now() + Duration::from_secs(5));
    while connection.is_handshaking() {
        check_deadline(processes, phase)?;
        if connection.wants_write() {
            flush(connection, stream, processes, phase)?;
        }
        if connection.wants_read() {
            feed(connection, stream, processes, phase)?;
        }
    }
    if connection.wants_write() {
        flush(connection, stream, processes, deadline)?;
    }
    check_deadline(processes, deadline)
}
fn flush(
    connection: &mut rustls::ClientConnection,
    stream: &std::net::TcpStream,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<(), SetupError> {
    while connection.wants_write() {
        check_deadline(processes, deadline)?;
        match connection.write_tls(&mut &*stream) {
            Ok(0) => return Err(seed_failure("Seed service closed its TLS connection.")),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                wait(stream, libc::POLLOUT, processes, deadline)?
            }
            Err(_) => return Err(seed_failure("Seed TLS write failed.")),
        }
    }
    Ok(())
}
fn feed(
    connection: &mut rustls::ClientConnection,
    stream: &std::net::TcpStream,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<(), SetupError> {
    loop {
        check_deadline(processes, deadline)?;
        match connection.read_tls(&mut &*stream) {
            Ok(0) => {
                return Err(seed_failure(
                    "Seed service closed its TLS connection early.",
                ));
            }
            Ok(_) => {
                connection.process_new_packets().map_err(|error| {
                    seed_rejected(&format!("Seed TLS validation failed: {error}."))
                })?;
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                wait(stream, libc::POLLIN, processes, deadline)?
            }
            Err(_) => return Err(seed_failure("Seed TLS read failed.")),
        }
    }
}
fn read_line(
    connection: &mut rustls::ClientConnection,
    stream: &std::net::TcpStream,
    limit: usize,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<Vec<u8>, SetupError> {
    let mut line = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        check_deadline(processes, deadline)?;
        match connection.reader().read(&mut buffer) {
            Ok(0) => {
                feed(connection, stream, processes, deadline)?;
            }
            Ok(count) => {
                line.extend_from_slice(&buffer[..count]);
                if line.len() > limit {
                    return Err(seed_rejected("Seed protocol frame exceeds its size limit."));
                }
                if let Some(index) = line.iter().position(|byte| *byte == b'\n') {
                    if index + 1 != line.len() {
                        return Err(seed_rejected("Seed protocol frame has trailing bytes."));
                    }
                    line.pop();
                    return Ok(line);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                feed(connection, stream, processes, deadline)?
            }
            Err(_) => return Err(seed_failure("Seed TLS plaintext read failed.")),
        }
    }
}
fn wait(
    stream: &std::net::TcpStream,
    events: i16,
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<(), SetupError> {
    check_deadline(processes, deadline)?;
    let mut descriptor = libc::pollfd {
        fd: stream.as_raw_fd(),
        events,
        revents: 0,
    };
    let timeout = remaining(deadline).min(Duration::from_millis(50));
    let result = unsafe { libc::poll(&mut descriptor, 1, timeout.as_millis() as i32) };
    if result < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
        return Err(seed_failure("Seed transport poll failed."));
    }
    check_deadline(processes, deadline)
}
fn remaining(deadline: std::time::Instant) -> Duration {
    deadline.saturating_duration_since(std::time::Instant::now())
}
fn check_deadline(
    processes: &crate::process::Processes,
    deadline: std::time::Instant,
) -> Result<(), SetupError> {
    processes.check_cancelled()?;
    if remaining(deadline).is_zero() {
        Err(seed_deadline())
    } else {
        Ok(())
    }
}
fn seed_deadline() -> SetupError {
    SetupError::new(
        ErrorCode::ToolFailed,
        "Seed request exceeded its parent deadline; local work remains available for resume.",
    )
}
fn seed_failure(message: &str) -> SetupError {
    SetupError::new(ErrorCode::ToolFailed, message)
}

// A transport/deadline loss after a mutation is uncertain and may be resolved
// by a fresh Get. A peer shape, TLS trust, challenge, or correlation failure is
// instead an actionable verification failure and must never replay a mutation.
fn seed_rejected(message: &str) -> SetupError {
    SetupError::new(ErrorCode::ToolVerificationFailed, message)
}
fn seed_protocol(error: protocol::ProtocolError) -> SetupError {
    match error {
        protocol::ProtocolError::Deadline => seed_deadline(),
        protocol::ProtocolError::Cancelled => SetupError::interrupted(),
        protocol::ProtocolError::InvalidRequest
        | protocol::ProtocolError::InvalidResponse
        | protocol::ProtocolError::UntrustedService => {
            seed_rejected(&format!("Seed service response was not accepted: {error}."))
        }
    }
}

fn invalid_duration() -> SetupError {
    SetupError::new(
        ErrorCode::InvalidInput,
        "Timeout must be a positive unsigned duration with one suffix: ms, s, m or h.",
    )
}

fn invalid_config(message: &str) -> SetupError {
    SetupError::new(ErrorCode::InvalidInput, message)
}

fn read_capped(path: &Path, limit: usize, label: &str) -> Result<Vec<u8>, SetupError> {
    let file = fs::File::open(path).map_err(|error| {
        SetupError::new(
            ErrorCode::MissingPrerequisite,
            format!("{label} cannot be read: {error}."),
        )
    })?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            SetupError::new(
                ErrorCode::MissingPrerequisite,
                format!("{label} cannot be read: {error}."),
            )
        })?;
    if bytes.len() > limit {
        return Err(invalid_config(&format!("{label} exceeds its size limit.")));
    }
    Ok(bytes)
}

fn normalize_server_name(value: &str) -> Result<String, SetupError> {
    if value.is_empty()
        || value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(invalid_config(
            "Seed service server_name must be a DNS name or IP identity.",
        ));
    }
    if value.parse::<IpAddr>().is_ok() {
        return Ok(value.to_owned());
    }
    if value.len() > 253
        || value.starts_with('.')
        || value.ends_with('.')
        || value.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(invalid_config(
            "Seed service server_name must be a DNS name or IP identity.",
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn valid_nid(value: &str) -> bool {
    let Ok(did) = ::radicle::identity::Did::from_str(&format!("did:key:{value}")) else {
        return false;
    };
    did.to_string() == format!("did:key:{value}")
}

fn pem_certificates(bytes: &[u8]) -> Result<Vec<Vec<u8>>, SetupError> {
    let mut roots = RootCertStore::empty();
    let mut result = Vec::new();
    for item in <(SectionKind, Vec<u8>)>::pem_slice_iter(bytes) {
        let (kind, der) =
            item.map_err(|_| invalid_config("Seed service CA file contains malformed PEM data."))?;
        if kind != SectionKind::Certificate {
            return Err(invalid_config(
                "Seed service CA file contains a non-certificate PEM section.",
            ));
        }
        let certificate = CertificateDer::from(der);
        roots.add(certificate.clone()).map_err(|_| {
            invalid_config("Seed service CA file contains malformed certificate data.")
        })?;
        result.push(certificate.as_ref().to_vec());
    }
    Ok(result)
}

fn normalized_certificates(
    mut certificates: Vec<Vec<u8>>,
) -> Result<(Vec<Vec<u8>>, Vec<String>), SetupError> {
    certificates.sort();
    certificates.dedup();
    if certificates.is_empty() {
        return Err(invalid_config(
            "Seed service CA file contains no valid certificates.",
        ));
    }
    let mut hashes: Vec<_> = certificates
        .iter()
        .map(|der| format!("{:x}", Sha256::digest(der)))
        .collect();
    hashes.sort();
    Ok((certificates, hashes))
}

#[cfg(test)]
mod tests {
    use super::normalized_certificates;

    #[test]
    fn normalized_certificates_orders_hashes_independently_of_der_order() {
        let certificates = (0u8..=255).map(|byte| vec![byte]).collect();
        let (_, hashes) = normalized_certificates(certificates).unwrap();
        assert!(hashes.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
