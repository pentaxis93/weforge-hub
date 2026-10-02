//! One bounded registry HTTP request at a time. Blocking I/O runs on a
//! disposable worker so the caller can observe cancellation promptly.

use std::{
    error::Error as StdError,
    io::Read,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};

use crate::{
    process::Processes,
    registry::{
        config::RegistryConfig,
        wire::{self, MAX_BODY_BYTES, MAX_STATUS_BYTES},
    },
    report::{Error, ErrorCode},
};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const REQUEST_CAP: Duration = Duration::from_secs(10);
pub(crate) const TARGET_STATUS_CAP: Duration = Duration::from_secs(75);
pub(crate) const USER_AGENT: &str = concat!("weforge/", env!("CARGO_PKG_VERSION"));
const WAIT_STEP: Duration = Duration::from_millis(50);

pub struct StatusTarget<'a> {
    pub creator_nid: &'a str,
    pub branch: &'a str,
    pub initial_commit: &'a str,
}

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
}

impl Client {
    /// Prepare the bounded HTTP client for the configured registry.
    ///
    /// # Errors
    ///
    /// Returns `missing_prerequisite` when the HTTPS client cannot be built,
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
        })
    }

    #[must_use]
    pub fn config(&self) -> &RegistryConfig {
        &self.config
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
                .post(format!("{}/challenges", self.config.url()))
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
        rid: &str,
        authorization: &str,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        self.send(
            &Kind::Normal,
            self.http
                .put(format!("{}/repositories/{rid}", self.config.url()))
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
        rid: &str,
        authorization: &str,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        self.send(
            &Kind::Normal,
            self.http
                .delete(format!("{}/repositories/{rid}", self.config.url()))
                .header(reqwest::header::AUTHORIZATION, authorization),
            processes,
            deadline,
        )
    }

    /// Read registry status, optionally including target content evidence.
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
        rid: &str,
        target: Option<&StatusTarget<'_>>,
        processes: &Processes,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        let mut url = format!("{}/repositories/{rid}", self.config.url());
        if let Some(target) = target {
            url.push('?');
            url.push_str(&wire::status_query(
                target.creator_nid,
                target.branch,
                target.initial_commit,
            ));
        }
        self.send(
            if target.is_some() {
                &Kind::TargetStatus
            } else {
                &Kind::Status
            },
            self.http.get(url),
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
        let cap = if matches!(kind, Kind::TargetStatus) {
            TARGET_STATUS_CAP
        } else {
            REQUEST_CAP
        };
        let request = builder
            .timeout(remaining.min(cap))
            .build()
            .map_err(|error| unreachable(&error))?;
        let http = self.http.clone();
        let limit = if matches!(kind, Kind::Status | Kind::TargetStatus) {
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
    TargetStatus,
}

fn unreachable(error: &reqwest::Error) -> Failure {
    Failure::Unreachable(unreachable_detail(error).into())
}

fn unreachable_detail(error: &reqwest::Error) -> &'static str {
    let certificate = has_certificate_source(error);
    if certificate {
        "the seed's TLS certificate is not trusted by this system's trust store (install or update the ca-certificates package)"
    } else if error.is_timeout() {
        "the request timed out"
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
        "the seed's TLS certificate is not trusted by this system's trust store (install or update the ca-certificates package)"
    } else if error.kind() == std::io::ErrorKind::TimedOut {
        "the request timed out"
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
