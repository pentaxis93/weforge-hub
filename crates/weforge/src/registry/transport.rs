//! One bounded registry HTTP request at a time. Blocking I/O runs on a
//! disposable worker so the caller can observe cancellation promptly.

use std::{
    error::Error as StdError,
    io::Read,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use registry_api::{Discovery, RepoId};
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};

use crate::{
    process::Processes,
    registry::{
        config::RegistryConfig,
        wire::{MAX_BODY_BYTES, MAX_STATUS_BYTES},
    },
    report::{Error, ErrorCode},
};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const REQUEST_CAP: Duration = Duration::from_secs(10);
pub(crate) const USER_AGENT: &str = concat!("weforge/", env!("CARGO_PKG_VERSION"));
const WAIT_STEP: Duration = Duration::from_millis(50);

/// The detail of a failure whose server certificate the system's trust store
/// does not trust.
pub(crate) const UNTRUSTED_CERTIFICATE: &str = "the seed's TLS certificate is not trusted by this system's trust store (install or update the ca-certificates package)";

/// The detail of a request that timed out.
pub(crate) const TIMED_OUT: &str = "the request timed out";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum Failure {
    /// Connection, TLS, protocol or per-request timeout failure; always retryable.
    Unreachable(String),
    /// The caller's absolute deadline passed.
    Deadline,
    /// Cancellation (SIGINT/SIGTERM): the error from `Processes::check_cancelled`.
    Cancelled(Error),
}

pub struct Client {
    http: reqwest::blocking::Client,
    config: RegistryConfig,
    /// The discovery document, once this run has found the seed serving
    /// this client's contract.
    discovery: OnceLock<Discovery>,
}

impl Client {
    /// Prepare the bounded HTTP client for the configured registry.
    ///
    /// # Errors
    ///
    /// Returns `missing-prerequisite` when the HTTPS client cannot be built,
    /// including failures to load the system trust store.
    pub fn new(config: &RegistryConfig) -> Result<Self, Error> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let mut builder = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(USER_AGENT)
            .default_headers(headers);
        if config.is_loopback() {
            builder = builder.no_proxy();
        } else {
            builder = builder.https_only(true);
        }
        let http = builder.build().map_err(|error| Error::new(
            ErrorCode::MissingPrerequisite,
            format!("Could not prepare the HTTPS client for the WeForge registry ({error}). Check that the system trust store is installed (the ca-certificates package)."),
        ))?;
        Ok(Self {
            http,
            config: config.clone(),
            discovery: OnceLock::new(),
        })
    }

    #[must_use]
    pub fn config(&self) -> &RegistryConfig {
        &self.config
    }

    /// Read the seed's discovery document, beside the configured
    /// `/registry/v1`.
    ///
    /// # Errors
    ///
    /// Passes through transport failures as the other requests do. HTTP
    /// error statuses are returned as responses for the caller to classify.
    pub fn discovery(&self, processes: &Processes, deadline: Instant) -> Result<Response, Failure> {
        self.send(
            &Kind::Normal,
            self.http
                .get(self.config.endpoint(registry_api::DISCOVERY_PATH)),
            processes,
            deadline,
        )
    }

    /// Whether this run has found the seed serving this client's contract.
    #[must_use]
    pub fn is_compatible(&self) -> bool {
        self.discovery.get().is_some()
    }

    /// The discovery document of a seed that serves this client's contract,
    /// once this run has read it.
    #[must_use]
    pub fn discovered(&self) -> Option<&Discovery> {
        self.discovery.get()
    }

    pub(crate) fn set_compatible(&self, discovery: Discovery) {
        let _ = self.discovery.set(discovery);
    }

    /// Read a document a `WeForge` service publishes at `url`, an address
    /// the seed's discovery document advertised, under the same bounds as
    /// a registry status. A client for a production registry reaches only
    /// `https://`; a loopback one also plain HTTP.
    ///
    /// # Errors
    ///
    /// Passes through transport failures as [`Client::status`] does. HTTP
    /// error statuses are returned as responses for the caller to classify.
    pub fn service_document(
        &self,
        url: &str,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        self.send(&Kind::Status, self.http.get(url), processes, deadline)
    }

    /// Request a registry signing challenge.
    ///
    /// # Errors
    ///
    /// Passes through transport failures: `Failure::Unreachable` for request
    /// construction, connection, TLS or response I/O failures, `Failure::Deadline`
    /// when the absolute deadline expires, and `Failure::Cancelled` carrying
    /// `interrupted` on cancellation. HTTP error statuses are returned as responses
    /// for the caller to classify.
    pub fn challenge(&self, processes: &Processes, deadline: Instant) -> Result<Response, Failure> {
        self.send(
            &Kind::Normal,
            self.http
                .post(self.config.endpoint(&registry_api::challenges_path()))
                .body(Vec::new()),
            processes,
            deadline,
        )
    }

    /// Send a signed request to add the repository.
    ///
    /// # Errors
    ///
    /// Passes through transport failures: `Failure::Unreachable` for request
    /// construction, connection, TLS or response I/O failures, `Failure::Deadline`
    /// when the absolute deadline expires, and `Failure::Cancelled` carrying
    /// `interrupted` on cancellation. HTTP error statuses are returned as responses
    /// for the caller to classify.
    pub fn add(
        &self,
        rid: &RepoId,
        authorization: &str,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        self.send(
            &Kind::Normal,
            self.http
                .put(self.config.endpoint(&registry_api::repository_path(rid)))
                .header(reqwest::header::AUTHORIZATION, authorization)
                .body(Vec::new()),
            processes,
            deadline,
        )
    }

    /// Send a signed request to remove the repository.
    ///
    /// # Errors
    ///
    /// Passes through transport failures: `Failure::Unreachable` for request
    /// construction, connection, TLS or response I/O failures, `Failure::Deadline`
    /// when the absolute deadline expires, and `Failure::Cancelled` carrying
    /// `interrupted` on cancellation. HTTP error statuses are returned as responses
    /// for the caller to classify.
    pub fn remove(
        &self,
        rid: &RepoId,
        authorization: &str,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        self.send(
            &Kind::Normal,
            self.http
                .delete(self.config.endpoint(&registry_api::repository_path(rid)))
                .header(reqwest::header::AUTHORIZATION, authorization),
            processes,
            deadline,
        )
    }

    /// Read the repository's registry status.
    ///
    /// # Errors
    ///
    /// Passes through transport failures: `Failure::Unreachable` for request
    /// construction, connection, TLS or response I/O failures, `Failure::Deadline`
    /// when the absolute deadline expires, and `Failure::Cancelled` carrying
    /// `interrupted` on cancellation. HTTP error statuses are returned as responses
    /// for the caller to classify.
    pub fn status(
        &self,
        rid: &RepoId,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        self.send(
            &Kind::Status,
            self.http
                .get(self.config.endpoint(&registry_api::repository_path(rid))),
            processes,
            deadline,
        )
    }

    fn send(
        &self,
        kind: &Kind,
        builder: reqwest::blocking::RequestBuilder,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        processes.check_cancelled().map_err(Failure::Cancelled)?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or(Failure::Deadline)?;
        let request = builder
            .timeout(remaining.min(REQUEST_CAP))
            .build()
            .map_err(|error| unreachable(&error))?;
        let http = self.http.clone();
        let limit = if matches!(kind, Kind::Status) {
            MAX_STATUS_BYTES
        } else {
            MAX_BODY_BYTES
        };
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let result = http
                .execute(request)
                .map_err(|error| unreachable(&error))
                .and_then(|response| {
                    let status = response.status().as_u16();
                    let mut body = Vec::new();
                    response
                        .take(limit as u64 + 1)
                        .read_to_end(&mut body)
                        .map_err(|error| unreachable_io(&error))?;
                    Ok(Response { status, body })
                });
            let _ = sender.send(result);
        });
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|duration| !duration.is_zero())
                .ok_or(Failure::Deadline)?;
            match receiver.recv_timeout(remaining.min(WAIT_STEP)) {
                Ok(result) => {
                    processes.check_cancelled().map_err(Failure::Cancelled)?;
                    if Instant::now() >= deadline {
                        return Err(Failure::Deadline);
                    }
                    return result;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    processes.check_cancelled().map_err(Failure::Cancelled)?;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Failure::Unreachable("the connection failed".into()));
                }
            }
        }
    }
}

enum Kind {
    Normal,
    Status,
}

fn unreachable(error: &reqwest::Error) -> Failure {
    Failure::Unreachable(unreachable_detail(error).into())
}

fn unreachable_detail(error: &reqwest::Error) -> &'static str {
    let certificate = has_certificate_source(error);
    if certificate {
        UNTRUSTED_CERTIFICATE
    } else if error.is_timeout() {
        TIMED_OUT
    } else if error.is_connect() {
        "could not connect to the registry"
    } else {
        "the connection failed"
    }
}

fn unreachable_io(error: &std::io::Error) -> Failure {
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(reqwest) = cause.downcast_ref::<reqwest::Error>() {
            return Failure::Unreachable(unreachable_detail(reqwest).into());
        }
        source = cause.source();
    }
    let detail = if has_certificate_source(error) {
        UNTRUSTED_CERTIFICATE
    } else if error.kind() == std::io::ErrorKind::TimedOut {
        TIMED_OUT
    } else {
        "the connection failed"
    };
    Failure::Unreachable(detail.into())
}

fn has_certificate_source(error: &dyn StdError) -> bool {
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if text.contains("certificate") || text.contains("UnknownIssuer") {
            return true;
        }
        source = cause.source();
    }
    false
}
