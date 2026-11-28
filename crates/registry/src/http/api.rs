//! The registry's HTTP interface: routes, error mapping, concurrency limits
//! and audit lines. The wire types are the `registry-api` crate's.

use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, USER_AGENT, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use registry_api::{
    Action, Authorization, CONTRACT, ChallengeReply, DISCOVERY_PATH, Discovery, ErrorCode,
    ErrorReply, PAGES, PREFIX, RELEASES, ServiceAddresses, signed_text,
};
use registry_core::{Error, ExplorerUrl, Host, PublicUrl, Registry, Service, parse_rid};
use seed_radicle::{CancellationToken, Nid, Profile, Rid};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::audit::{Request, Via};
use crate::http::challenge::{self, IssueError, Store};
use crate::translate::{self, StatusParts};

/// The longest path RID an audit line records as given, in bytes; a longer
/// one is recorded as null, so a client cannot make audit lines large.
pub const MAX_AUDIT_RID_BYTES: usize = 128;

/// The longest `User-Agent` an audit line records, in bytes; a longer one
/// is recorded as null, as a long RID is.
pub const MAX_AUDIT_USER_AGENT_BYTES: usize = 128;

/// The service never runs `rad`: status and remove only read the profile, and
/// an action against this path would fail.
const NO_RAD: &str = "/dev/null";

/// Where the service finds its ledger and profile, the host it signs for,
/// the Explorer its status links to (without one, `https://<public_host>`),
/// and the Pages and releases status addresses its discovery document
/// advertises, if any.
#[derive(Clone, Debug)]
pub struct Config {
    pub ledger: PathBuf,
    pub rad_home: PathBuf,
    pub public_host: Host,
    pub explorer_url: Option<ExplorerUrl>,
    pub pages_status_url: Option<StatusUrl>,
    pub releases_status_url: Option<StatusUrl>,
}

/// A service's status address, as the discovery document advertises it:
/// exactly `https://`, a lowercase hostname and a path that starts and ends
/// in `/`, with no port, userinfo, query or fragment. Documents are named
/// under it, so it ends in `/`. A refusal's message begins `status URL`, and
/// the flag that took the value names its service before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusUrl(String);

impl StatusUrl {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for StatusUrl {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let segment = |segment: &str| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
        };
        let valid = value.strip_prefix("https://").is_some_and(|rest| {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            host.parse::<Host>().is_ok()
                && path.strip_prefix('/').is_some_and(|path| {
                    path.is_empty()
                        || path
                            .strip_suffix('/')
                            .is_some_and(|path| path.split('/').all(segment))
                })
        });
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(
                "status URL must be https://, a lowercase hostname and a path of \
                 letters, digits, -, ., _ and ~ segments ending in /, without port, userinfo, \
                 query or fragment"
                    .to_owned(),
            )
        }
    }
}

/// Bounds on concurrent work and outstanding challenges.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Concurrent add or remove calls.
    pub writes: usize,
    /// Concurrent status calls.
    pub statuses: usize,
    pub challenge_capacity: usize,
    pub challenge_lifetime: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            writes: 4,
            statuses: 32,
            challenge_capacity: challenge::CAPACITY,
            challenge_lifetime: challenge::LIFETIME,
        }
    }
}

/// Where audit lines go. The service writes them to stderr, which reaches
/// journald.
pub trait AuditSink: Send + Sync {
    fn record(&self, line: &str);
}

/// Writes each audit line to stderr.
pub struct Stderr;

impl AuditSink for Stderr {
    fn record(&self, line: &str) {
        // Nothing can report an audit line that cannot be written.
        let _ = conventions::output::stderr(&format!("{line}\n"));
    }
}

pub(crate) struct Shared {
    pub(crate) config: Config,
    pub(crate) challenges: Store,
    pub(crate) writes: Arc<Semaphore>,
    pub(crate) statuses: Arc<Semaphore>,
    pub(crate) audit: Arc<dyn AuditSink>,
}

/// The registry's routes: the discovery document and the routes under
/// [`PREFIX`], with every other path answering `404` and every other method
/// `405`, both as `invalid-request`.
pub fn router(config: Config, limits: Limits, audit: Arc<dyn AuditSink>) -> Router {
    let shared = Arc::new(Shared {
        config,
        challenges: Store::new(limits.challenge_lifetime, limits.challenge_capacity),
        writes: Arc::new(Semaphore::new(limits.writes)),
        statuses: Arc::new(Semaphore::new(limits.statuses)),
        audit,
    });
    Router::new()
        .route(DISCOVERY_PATH, get(discovery))
        .route(&registry_api::challenges_path(), post(issue_challenge))
        .route(
            &format!("{PREFIX}/repositories/{{rid}}"),
            get(status).put(add).delete(remove),
        )
        .route(
            &format!("{PREFIX}/services/{{service}}"),
            get(service_status),
        )
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(1024))
        .with_state(shared)
}

#[derive(Debug)]
pub(crate) enum ApiError {
    Library(Error),
    InvalidRequest(String),
    Unrouted(StatusCode),
    InvalidChallenge,
    BadSignature(String),
    Busy(&'static str),
}

impl ApiError {
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::Library(error) => translate::error_code(error.code()),
            Self::InvalidRequest(_) | Self::Unrouted(_) => ErrorCode::InvalidRequest,
            Self::InvalidChallenge => ErrorCode::InvalidChallenge,
            Self::BadSignature(_) => ErrorCode::BadSignature,
            Self::Busy(_) => ErrorCode::Busy,
        }
    }

    /// The HTTP status and the reply: the code's own status, except for an
    /// unrouted path or method.
    pub(crate) fn parts(&self) -> (StatusCode, ErrorReply) {
        let code = self.code();
        let status = match self {
            Self::Unrouted(status) => *status,
            _ => StatusCode::from_u16(code.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        };
        let message = match self {
            Self::Library(error) => error.to_string(),
            Self::InvalidRequest(message) | Self::BadSignature(message) => message.clone(),
            Self::Unrouted(_) => "no such registry resource or method".to_owned(),
            Self::InvalidChallenge => "challenge is unknown, spent or expired".to_owned(),
            Self::Busy(message) => (*message).to_owned(),
        };
        (status, ErrorReply::new(code, message))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, reply) = self.parts();
        let mut response = ok(status, reply);
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("WeForge-SSHSIG"));
        }
        response
    }
}

/// A JSON response that no cache may store.
pub(crate) fn ok<T: Serialize>(status: StatusCode, body: T) -> Response {
    (status, [(CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

pub(crate) fn empty_body(body: Result<Bytes, BytesRejection>) -> Result<(), ApiError> {
    match body {
        Ok(bytes) if bytes.is_empty() => Ok(()),
        _ => Err(ApiError::InvalidRequest(
            "request body must be empty".to_owned(),
        )),
    }
}

pub(crate) fn path_rid(rid: Result<Path<String>, PathRejection>) -> Result<Rid, ApiError> {
    let Path(rid) =
        rid.map_err(|_| ApiError::InvalidRequest("repository path is not valid".to_owned()))?;
    parse_rid(&rid).map_err(ApiError::Library)
}

pub(crate) fn acquire(
    pool: &Arc<Semaphore>,
    message: &'static str,
) -> Result<OwnedSemaphorePermit, ApiError> {
    Arc::clone(pool)
        .try_acquire_owned()
        .map_err(|_| ApiError::Busy(message))
}

/// Cancels a request's library call if the request is dropped, for example
/// because the client disconnected.
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Run a blocking library call off the async workers, holding `permit` until
/// it finishes.
pub(crate) async fn blocking<T: Send + 'static>(
    permit: OwnedSemaphorePermit,
    work: impl FnOnce(&CancellationToken) -> Result<T, Error> + Send + 'static,
) -> Result<T, ApiError> {
    let cancellation = CancellationToken::new();
    let _guard = CancelOnDrop(cancellation.clone());
    let joined = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&cancellation)
    })
    .await;
    match joined {
        Ok(result) => result.map_err(ApiError::Library),
        Err(error) => Err(ApiError::Library(Error::OperationFailed(format!(
            "request worker failed: {error}"
        )))),
    }
}

pub(crate) fn open_profile(config: &Config) -> Result<Profile, Error> {
    Profile::open(&config.rad_home, NO_RAD)
        .map_err(|error| Error::OperationFailed(format!("cannot open Radicle profile: {error}")))
}

#[allow(clippy::unused_async, reason = "axum handlers are async functions")]
async fn issue_challenge(
    State(shared): State<Arc<Shared>>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(error) = empty_body(body) {
        return error.into_response();
    }
    match shared.challenges.issue() {
        Ok(challenge) => ok(
            StatusCode::CREATED,
            ChallengeReply {
                challenge,
                expires_in: shared.challenges.lifetime().as_secs(),
            },
        ),
        Err(IssueError::Full) => {
            ApiError::Busy("too many challenges are outstanding").into_response()
        }
        Err(IssueError::Randomness(message)) => {
            ApiError::Library(Error::OperationFailed(message)).into_response()
        }
    }
}

/// `GET /registry`: the service, its build, the wire contracts it serves
/// and the `WeForge` services its configuration advertises. It reads neither
/// ledger nor profile, so it answers while they cannot be read.
#[allow(clippy::unused_async, reason = "axum handlers are async functions")]
async fn discovery(
    State(shared): State<Arc<Shared>>,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let valid = no_query(query.as_deref(), "the discovery document takes no query")
        .and_then(|()| empty_body(body));
    if let Err(error) = valid {
        return error.into_response();
    }
    let version = conventions::version!();
    ok(
        StatusCode::OK,
        Discovery {
            service: "registry".to_owned(),
            version: version.version().to_owned(),
            commit: version.commit(),
            contracts: vec![CONTRACT.to_owned()],
            services: [
                (PAGES, &shared.config.pages_status_url),
                (RELEASES, &shared.config.releases_status_url),
            ]
            .into_iter()
            .filter_map(|(service, url)| {
                url.as_ref().map(|url| {
                    (
                        service.to_owned(),
                        ServiceAddresses {
                            status: Some(url.as_str().to_owned()),
                        },
                    )
                })
            })
            .collect(),
        },
    )
}

/// A request that takes no query refuses a non-empty one with `message`.
fn no_query(query: Option<&str>, message: &'static str) -> Result<(), ApiError> {
    match query {
        None | Some("") => Ok(()),
        Some(_) => Err(ApiError::InvalidRequest(message.to_owned())),
    }
}

async fn status(
    State(shared): State<Arc<Shared>>,
    rid: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Response {
    match status_response(&shared, rid, query).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn status_response(
    shared: &Arc<Shared>,
    rid: Result<Path<String>, PathRejection>,
    query: Option<String>,
) -> Result<Response, ApiError> {
    let rid = path_rid(rid)?;
    let config = shared.config.clone();
    let url =
        PublicUrl::new(config.public_host.clone(), config.explorer_url.clone()).repository(&rid);
    no_query(query.as_deref(), "status takes no query")?;
    let permit = acquire(
        &shared.statuses,
        "too many status and service requests are running",
    )?;
    let status = blocking(permit, move |cancellation| {
        let registry = Registry::open_existing(&config.ledger)?;
        let profile = open_profile(&config)?;
        registry.status(&rid, &profile, None, cancellation)
    })
    .await?;
    Ok(ok(StatusCode::OK, StatusParts::from(status).with_url(url)))
}

async fn service_status(
    State(shared): State<Arc<Shared>>,
    service: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Response {
    match service_response(&shared, service, query).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn service_response(
    shared: &Arc<Shared>,
    service: Result<Path<String>, PathRejection>,
    query: Option<String>,
) -> Result<Response, ApiError> {
    let Path(service) = service.map_err(|_| ApiError::Unrouted(StatusCode::NOT_FOUND))?;
    let service =
        Service::from_str(&service).map_err(|_| ApiError::Unrouted(StatusCode::NOT_FOUND))?;
    no_query(query.as_deref(), "a service takes no query")?;
    let permit = acquire(
        &shared.statuses,
        "too many status and service requests are running",
    )?;
    let config = shared.config.clone();
    let status = blocking(permit, move |_| {
        Registry::open_existing(&config.ledger)?.service(service)
    })
    .await?;
    Ok(ok(StatusCode::OK, translate::service(service, status)))
}

/// The client address Caddy recorded. Caddy replaces any client-supplied
/// `X-Forwarded-For`, so exactly one address is expected; anything else is
/// not recorded.
pub(crate) fn forwarded_client(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all("x-forwarded-for").iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    value
        .to_str()
        .ok()?
        .trim()
        .parse::<IpAddr>()
        .ok()
        .map(|address| address.to_string())
}

/// The request's `User-Agent` when it is one header of 1 to 128 bytes of
/// printable ASCII, so the journal shows which client release made the
/// request and a client cannot make the line large.
pub(crate) fn user_agent(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(USER_AGENT).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    let bytes = value.as_bytes();
    let printable = bytes.iter().all(|byte| (0x20..=0x7e).contains(byte));
    ((1..=MAX_AUDIT_USER_AGENT_BYTES).contains(&bytes.len()) && printable)
        .then(|| String::from_utf8_lossy(bytes).into_owned())
}

fn authorization(headers: &HeaderMap) -> Result<Authorization, ApiError> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return Err(ApiError::InvalidRequest(
            "exactly one Authorization header is required".to_owned(),
        ));
    };
    Authorization::parse(value.as_bytes())
        .map_err(|error| ApiError::InvalidRequest(error.to_string()))
}

/// Run the signed-request flow on its own task, detached from the request
/// future. If the client disconnects, axum drops the handler's future; a
/// write that already reached the ledger must still be audited, so the
/// audit-writing `signed` call runs on a task that a dropped connection
/// cannot cancel, and this handler just awaits its result.
async fn add(
    State(shared): State<Arc<Shared>>,
    rid: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let joined =
        tokio::spawn(async move { signed(&shared, Action::Add, rid, &headers, body).await }).await;
    joined.unwrap_or_else(|error| spawn_failed(&error))
}

/// See [`add`]: the same detachment applies to remove.
async fn remove(
    State(shared): State<Arc<Shared>>,
    rid: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let joined =
        tokio::spawn(async move { signed(&shared, Action::Remove, rid, &headers, body).await })
            .await;
    joined.unwrap_or_else(|error| spawn_failed(&error))
}

/// The signed-request task itself panicked or was cancelled (never simply by
/// the client disconnecting: nothing but this handler awaits its `JoinHandle`).
fn spawn_failed(error: &tokio::task::JoinError) -> Response {
    ApiError::Library(Error::OperationFailed(format!(
        "signed-request worker failed: {error}"
    )))
    .into_response()
}

/// Authenticate and apply one signed request, then write its audit line.
async fn signed(
    shared: &Arc<Shared>,
    action: Action,
    rid: Result<Path<String>, PathRejection>,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let raw_rid = rid
        .as_ref()
        .ok()
        .map(|path| path.0.clone())
        .filter(|rid| rid.len() <= MAX_AUDIT_RID_BYTES);
    let mut signer = None;
    let result = apply(shared, action, rid, headers, body, &mut signer).await;
    let signer_nid = signer.map(|nid: Nid| nid.to_string());
    let client = forwarded_client(headers);
    let agent = user_agent(headers);
    let line = Request {
        via: Via::Http,
        action: action.as_str(),
        rid: raw_rid.as_deref(),
        signer_nid: signer_nid.as_deref(),
        ok: result.is_ok(),
        error_code: result.as_ref().err().map(|error| error.code().as_str()),
        client: client.as_deref(),
        user_agent: agent.as_deref(),
    }
    .line();
    shared.audit.record(&line);
    result.unwrap_or_else(IntoResponse::into_response)
}

/// The spec's order: validate, reserve a slot, spend the challenge, verify,
/// then call the library with the authenticated signer.
async fn apply(
    shared: &Arc<Shared>,
    action: Action,
    rid: Result<Path<String>, PathRejection>,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    signer: &mut Option<Nid>,
) -> Result<Response, ApiError> {
    empty_body(body)?;
    let rid = path_rid(rid)?;
    let authorization = authorization(headers)?;
    let permit = acquire(&shared.writes, "too many changes are in progress")?;
    if !shared.challenges.take(&authorization.challenge) {
        return Err(ApiError::InvalidChallenge);
    }
    let text = signed_text(
        shared.config.public_host.as_str(),
        action,
        &rid,
        &authorization.challenge,
    );
    let nid = registry_api::verify(&text, &authorization.signature)
        .map_err(|error| ApiError::BadSignature(error.to_string()))?;
    *signer = Some(nid);
    let config = shared.config.clone();
    match action {
        Action::Add => {
            let added = blocking(permit, move |cancellation| {
                Registry::open_existing(&config.ledger)?.add(&rid, &nid, cancellation)
            })
            .await?;
            Ok(ok(StatusCode::OK, translate::added(rid, nid, added)))
        }
        Action::Remove => {
            let removed = blocking(permit, move |cancellation| {
                let registry = Registry::open_existing(&config.ledger)?;
                let profile = open_profile(&config)?;
                registry.remove(&rid, &nid, &profile, cancellation)
            })
            .await?;
            Ok(ok(StatusCode::OK, translate::removed(rid, nid, removed)))
        }
    }
}

#[allow(clippy::unused_async, reason = "axum handlers are async functions")]
async fn not_found() -> Response {
    ApiError::Unrouted(StatusCode::NOT_FOUND).into_response()
}

#[allow(clippy::unused_async, reason = "axum handlers are async functions")]
async fn method_not_allowed() -> Response {
    ApiError::Unrouted(StatusCode::METHOD_NOT_ALLOWED).into_response()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
    use registry_api::{Action, Authorization, Challenge, signed_text};
    use registry_core::{ExplorerUrl, Host, Registry};
    use registry_testing::Site;
    use seed_radicle::{CancellationToken, Nid, Rid};
    use serde_json::{Value, json};
    use ssh_key::PrivateKey;
    use tower::ServiceExt as _;

    use super::{AuditSink, Config, Limits, StatusUrl, router, user_agent};
    use crate::keys::{key, nid, sign};

    pub(super) const HOST: &str = "seed.example.com";
    pub(super) const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    pub(super) const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    #[derive(Default)]
    pub(super) struct Recorded(pub(super) Mutex<Vec<String>>);

    impl AuditSink for Recorded {
        fn record(&self, line: &str) {
            self.0.lock().expect("audit lock").push(line.to_owned());
        }
    }

    pub(super) struct Harness {
        pub(super) site: Site,
        pub(super) router: Router,
        pub(super) audit: Arc<Recorded>,
    }

    pub(super) fn harness(limits: Limits) -> Harness {
        harness_with(limits, None)
    }

    pub(super) fn harness_with(limits: Limits, explorer_url: Option<&str>) -> Harness {
        harness_configured(limits, |config| {
            config.explorer_url =
                explorer_url.map(|url| ExplorerUrl::from_str(url).expect("explorer URL"));
        })
    }

    /// A harness whose configuration `configure` adjusts.
    pub(super) fn harness_configured(
        limits: Limits,
        configure: impl FnOnce(&mut Config),
    ) -> Harness {
        let site = Site::new();
        let audit = Arc::new(Recorded::default());
        let mut config = Config {
            ledger: site.ledger.clone(),
            rad_home: site.home.clone(),
            public_host: Host::from_str(HOST).expect("host"),
            explorer_url: None,
            pages_status_url: None,
            releases_status_url: None,
        };
        configure(&mut config);
        let router = router(config, limits, audit.clone());
        Harness {
            site,
            router,
            audit,
        }
    }

    pub(super) async fn send(
        router: &Router,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: &'static str,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::from(body)).expect("request"))
            .await
            .expect("router is infallible");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let value = serde_json::from_slice(&bytes).expect("JSON body");
        (status, headers, value)
    }

    pub(super) fn assert_error(
        status: StatusCode,
        body: &Value,
        expected: StatusCode,
        code: &str,
        retryable: bool,
    ) {
        assert_eq!(status, expected, "{body}");
        assert_eq!(body["error"]["code"], code, "{body}");
        assert_eq!(body["error"]["retryable"], retryable, "{body}");
        assert!(body["error"]["message"].is_string(), "{body}");
        assert_eq!(body.as_object().expect("object").len(), 1, "{body}");
    }

    fn status_uri(query: &str) -> String {
        format!("/registry/v1/repositories/{RID}{query}")
    }

    fn service_uri(query: &str) -> String {
        format!("/registry/v1/services/ci{query}")
    }

    fn fixture(name: &str) -> Value {
        let text = match name {
            "service-ci.json" => include_str!("../../../registry-api/tests/v1/service-ci.json"),
            "service-ci-unset.json" => {
                include_str!("../../../registry-api/tests/v1/service-ci-unset.json")
            }
            _ => panic!("unknown fixture: {name}"),
        };
        serde_json::from_str(text).expect("fixture JSON")
    }

    #[tokio::test]
    async fn the_ci_service_answers_the_v1_fixture_exactly() {
        let harness = harness(Limits::default());
        let last = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
        let now = "2026-09-24T12:00:00Z";
        let did = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
        sqlite::open(&harness.site.ledger)
            .expect("ledger")
            .execute(format!(
                "INSERT INTO repositories VALUES ('{RID}', '{now}'), ('{last}', '{now}');
             INSERT INTO entitlements VALUES ('{RID}', 'ci', '{now}'), ('{last}', 'ci', '{now}');
             INSERT INTO services VALUES ('ci', '{did}')"
            ))
            .expect("service rows");
        let (status, headers, body) =
            send(&harness.router, Method::GET, &service_uri(""), &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, fixture("service-ci.json"));
        assert!(harness.audit.0.lock().expect("audit lock").is_empty());
    }

    #[tokio::test]
    async fn an_unset_service_node_answers_the_unset_fixture() {
        let harness = harness(Limits::default());
        let (status, headers, body) =
            send(&harness.router, Method::GET, &service_uri(""), &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, fixture("service-ci-unset.json"));
    }

    #[tokio::test]
    async fn the_ci_service_lists_only_complete_registrations_in_rid_order() {
        let harness = harness(Limits::default());
        let rid_b = "rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb";
        let restoring = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
        let unverified = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";
        let now = "2026-09-24T12:00:00Z";
        let ledger = sqlite::open(&harness.site.ledger).expect("ledger");
        for rid in [RID, rid_b, restoring, unverified] {
            ledger
                .execute(format!(
                    "INSERT INTO repositories VALUES ('{rid}', '{now}');
                 INSERT INTO entitlements VALUES ('{rid}', 'ci', '{now}')"
                ))
                .expect("entitled repository");
        }
        ledger.execute(format!(
            "INSERT INTO pending VALUES ('{restoring}', NULL, '{now}'), ('{unverified}', '{NID}', '{now}')"
        )).expect("pending registrations");
        let (status, _, body) = send(&harness.router, Method::GET, &service_uri(""), &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut expected: Vec<Rid> = [RID, rid_b, restoring]
            .map(|rid| rid.parse().expect("RID"))
            .into();
        expected.sort();
        assert_eq!(body["repositories"], json!(expected));
    }

    #[tokio::test]
    async fn only_a_known_service_path_answers() {
        let harness = harness(Limits::default());
        for uri in [
            "/registry/v1/services/pages",
            "/registry/v1/services/CI",
            "/registry/v1/services/ci/",
            "/registry/v1/services",
            "/registry/v1/services/%FF",
        ] {
            let (status, _, body) = send(&harness.router, Method::GET, uri, &[], "").await;
            assert_error(
                status,
                &body,
                StatusCode::NOT_FOUND,
                "invalid-request",
                false,
            );
        }
        let (status, _, body) = send(&harness.router, Method::PUT, &service_uri(""), &[], "").await;
        assert_error(
            status,
            &body,
            StatusCode::METHOD_NOT_ALLOWED,
            "invalid-request",
            false,
        );
        for query in ["?x=1", "?="] {
            let (status, _, body) =
                send(&harness.router, Method::GET, &service_uri(query), &[], "").await;
            assert_error(
                status,
                &body,
                StatusCode::BAD_REQUEST,
                "invalid-request",
                false,
            );
        }
        let (status, _, body) =
            send(&harness.router, Method::GET, &service_uri("?"), &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn the_service_shares_the_status_limit() {
        let harness = harness(Limits {
            statuses: 0,
            ..Limits::default()
        });
        let (status, _, body) = send(&harness.router, Method::GET, &service_uri(""), &[], "").await;
        assert_error(status, &body, StatusCode::SERVICE_UNAVAILABLE, "busy", true);
    }

    #[tokio::test]
    async fn a_version_1_ledger_answers_migration_pending_until_migrated() {
        let harness = harness(Limits::default());
        std::fs::remove_file(&harness.site.ledger).expect("remove ledger");
        registry_testing::version1_ledger(&harness.site.ledger);
        for uri in [service_uri(""), status_uri("")] {
            let (status, headers, body) = send(&harness.router, Method::GET, &uri, &[], "").await;
            assert_error(
                status,
                &body,
                StatusCode::SERVICE_UNAVAILABLE,
                "migration-pending",
                true,
            );
            assert_eq!(headers["cache-control"], "no-store");
        }
        let header = harness.header(&key(1), Action::Add, RID).await;
        let (status, _, body) = harness.signed(Method::PUT, &header, &[]).await;
        assert_error(
            status,
            &body,
            StatusCode::SERVICE_UNAVAILABLE,
            "migration-pending",
            true,
        );
        let header = harness.header(&key(1), Action::Remove, RID).await;
        let (status, _, body) = harness.signed(Method::DELETE, &header, &[]).await;
        assert_error(
            status,
            &body,
            StatusCode::SERVICE_UNAVAILABLE,
            "migration-pending",
            true,
        );
        let (status, _, _) = send(&harness.router, Method::GET, "/registry", &[], "").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(
            &harness.router,
            Method::POST,
            "/registry/v1/challenges",
            &[],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        Registry::open_for_migrate(&harness.site.ledger)
            .expect("ledger for migration")
            .migrate(&CancellationToken::new())
            .expect("migrate");
        let (status, _, body) = send(&harness.router, Method::GET, &service_uri(""), &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, fixture("service-ci-unset.json"));
    }

    #[tokio::test]
    async fn challenges_last_sixty_seconds_and_are_never_cached() {
        let harness = harness(Limits::default());
        let (status, headers, body) = send(
            &harness.router,
            Method::POST,
            "/registry/v1/challenges",
            &[],
            "",
        )
        .await;

        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body["expires_in"], 60);
        let challenge = body["challenge"].as_str().expect("challenge");
        assert!(challenge.parse::<Challenge>().is_ok());
        assert_eq!(body.as_object().expect("object").len(), 2);
        assert!(harness.audit.0.lock().expect("audit lock").is_empty());
    }

    #[tokio::test]
    async fn a_challenge_request_with_a_body_is_invalid() {
        let harness = harness(Limits::default());
        let (status, _, body) = send(
            &harness.router,
            Method::POST,
            "/registry/v1/challenges",
            &[],
            "x",
        )
        .await;
        assert_error(
            status,
            &body,
            StatusCode::BAD_REQUEST,
            "invalid-request",
            false,
        );
    }

    #[tokio::test]
    async fn a_full_challenge_store_is_busy() {
        let harness = harness(Limits {
            challenge_capacity: 1,
            ..Limits::default()
        });
        send(
            &harness.router,
            Method::POST,
            "/registry/v1/challenges",
            &[],
            "",
        )
        .await;
        let (status, _, body) = send(
            &harness.router,
            Method::POST,
            "/registry/v1/challenges",
            &[],
            "",
        )
        .await;
        assert_error(status, &body, StatusCode::SERVICE_UNAVAILABLE, "busy", true);
    }

    #[tokio::test]
    async fn status_of_an_unregistered_repository_is_exact() {
        let harness = harness(Limits::default());
        let (status, headers, body) =
            send(&harness.router, Method::GET, &status_uri(""), &[], "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            body,
            json!({
                "registered": false,
                "added_at": null,
                "pending": null,
                "seeding": null,
                "delegates": [],
                "url": format!("https://{HOST}/nodes/{HOST}/{RID}"),
            })
        );
    }

    #[tokio::test]
    async fn status_links_the_repository_page_on_the_configured_explorer() {
        let harness = harness_with(Limits::default(), Some("https://explorer.example.com"));
        let (status, _, body) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["url"],
            format!("https://explorer.example.com/nodes/{HOST}/{RID}")
        );
    }

    #[tokio::test]
    async fn status_reports_pending_work_and_delegate_branches() {
        let harness = harness(Limits::default());
        let commit = harness.site.identity(RID, &[NID]);
        Registry::open(&harness.site.ledger)
            .expect("ledger")
            .add(
                &Rid::from_str(RID).expect("rid"),
                &Nid::from_str(NID).expect("nid"),
                &CancellationToken::new(),
            )
            .expect("add");

        let (status, _, body) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["registered"], false);
        assert_eq!(body["pending"]["unverified"], true);
        assert!(body["pending"]["requested_at"].is_string());
        assert_eq!(
            body["delegates"],
            json!([{"nid": NID, "branches": {"refs/heads/main": commit}}])
        );
    }

    #[tokio::test]
    async fn a_status_query_is_invalid_request() {
        let harness = harness(Limits::default());
        let target = format!(
            "?creator_nid={NID}&branch=refs/heads/main&initial_commit={}",
            "0".repeat(40)
        );
        let long = format!("?other={}", "a".repeat(17 * 1024));
        for query in [target.as_str(), "?other=1", "?=", long.as_str()] {
            let (status, _, body) =
                send(&harness.router, Method::GET, &status_uri(query), &[], "").await;
            assert_error(
                status,
                &body,
                StatusCode::BAD_REQUEST,
                "invalid-request",
                false,
            );
        }
        let (status, _, _) = send(&harness.router, Method::GET, &status_uri("?"), &[], "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn status_beyond_its_limit_is_busy() {
        let harness = harness(Limits {
            statuses: 0,
            ..Limits::default()
        });
        let (status, _, body) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_error(status, &body, StatusCode::SERVICE_UNAVAILABLE, "busy", true);
    }

    #[test]
    fn deployed_limits_bound_every_kind_of_blocking_call() {
        let limits = Limits::default();
        assert_eq!((limits.writes, limits.statuses), (4, 32));
    }

    #[tokio::test]
    async fn paths_are_decoded_once_and_matched_exactly() {
        let harness = harness(Limits::default());
        let encoded = format!("/registry/v1/repositories/{}", RID.replace(':', "%3A"));
        let (status, _, body) = send(&harness.router, Method::GET, &encoded, &[], "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["url"], format!("https://{HOST}/nodes/{HOST}/{RID}"));

        let (status, _, body) = send(
            &harness.router,
            Method::GET,
            "/registry/v1/repositories/not-a-rid",
            &[],
            "",
        )
        .await;
        assert_error(status, &body, StatusCode::BAD_REQUEST, "invalid-rid", false);

        for uri in [
            format!("{}/", status_uri("")),
            "/registry/v1/nothing".to_owned(),
            "/".to_owned(),
        ] {
            let (status, _, body) = send(&harness.router, Method::GET, &uri, &[], "").await;
            assert_error(
                status,
                &body,
                StatusCode::NOT_FOUND,
                "invalid-request",
                false,
            );
        }
        let (status, _, body) =
            send(&harness.router, Method::PATCH, &status_uri(""), &[], "").await;
        assert_error(
            status,
            &body,
            StatusCode::METHOD_NOT_ALLOWED,
            "invalid-request",
            false,
        );
    }

    #[tokio::test]
    async fn a_ledger_removed_while_serving_is_refused_and_not_recreated() {
        let harness = harness(Limits::default());
        std::fs::remove_file(&harness.site.ledger).expect("remove ledger");

        let (status, _, body) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;

        assert_error(
            status,
            &body,
            StatusCode::SERVICE_UNAVAILABLE,
            "ledger-failed",
            true,
        );
        assert!(!harness.site.ledger.exists());
    }

    #[test]
    fn library_errors_map_to_their_http_status() {
        use registry_api::{ErrorCode, ErrorReply};
        use registry_core::Error;

        use super::ApiError;
        for (error, status) in [
            (
                Error::MigrationPending(String::new()),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (Error::InvalidRid(String::new()), StatusCode::BAD_REQUEST),
            (Error::NotDelegate(String::new()), StatusCode::FORBIDDEN),
            (Error::UnverifiedAdd(String::new()), StatusCode::CONFLICT),
            (
                Error::ReconciliationPending(String::new()),
                StatusCode::CONFLICT,
            ),
            (
                Error::LedgerFailed(String::new()),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                Error::InspectionUnavailable(String::new()),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                Error::CorruptState(String::new()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                Error::UnsupportedSchema(String::new()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                Error::UnsafeStorage(String::new()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ] {
            let retryable = error.retryable();
            let (actual, reply) = ApiError::Library(error).parts();
            assert_eq!(actual, status);
            assert_eq!(reply.error.retryable, retryable);
        }
        assert_eq!(
            ApiError::InvalidChallenge.parts(),
            (
                StatusCode::UNAUTHORIZED,
                ErrorReply::new(
                    ErrorCode::InvalidChallenge,
                    "challenge is unknown, spent or expired".to_owned()
                )
            )
        );
        assert_eq!(
            ApiError::BadSignature("no".to_owned()).parts().0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ApiError::Busy("full").parts(),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorReply::new(ErrorCode::Busy, "full".to_owned())
            )
        );
        assert_eq!(
            ApiError::Unrouted(StatusCode::METHOD_NOT_ALLOWED).parts().0,
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    impl Harness {
        async fn challenge(&self) -> Challenge {
            let (status, _, body) = send(
                &self.router,
                Method::POST,
                "/registry/v1/challenges",
                &[],
                "",
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            body["challenge"]
                .as_str()
                .expect("challenge")
                .parse()
                .expect("hex")
        }

        /// A valid header for `action` on `rid`, signed by `signer`.
        async fn header(&self, signer: &PrivateKey, action: Action, rid: &str) -> String {
            let challenge = self.challenge().await;
            let text = signed_text(HOST, action, &Rid::from_str(rid).expect("rid"), &challenge);
            Authorization {
                challenge,
                signature: sign(signer, &text),
            }
            .to_header()
        }

        async fn signed(
            &self,
            method: Method,
            header: &str,
            extra: &[(&str, &str)],
        ) -> (StatusCode, HeaderMap, Value) {
            let mut headers = vec![("authorization", header)];
            headers.extend_from_slice(extra);
            send(&self.router, method, &status_uri(""), &headers, "").await
        }

        /// A header carrying `challenge` over a signature by `signer` of the
        /// text for `host`, `action`, `rid` and `signed_challenge`.
        fn forged(
            signer: &PrivateKey,
            host: &str,
            action: Action,
            rid: &str,
            signed_challenge: &Challenge,
            challenge: Challenge,
        ) -> String {
            let text = signed_text(
                host,
                action,
                &Rid::from_str(rid).expect("rid"),
                signed_challenge,
            );
            Authorization {
                challenge,
                signature: sign(signer, &text),
            }
            .to_header()
        }

        /// Send `header` twice as a `PUT` to `rid`: the first answer must be
        /// `bad-signature`, and the second shows the challenge was spent.
        async fn assert_bad_signature_spends(&self, rid: &str, header: &str) {
            let uri = format!("/registry/v1/repositories/{rid}");
            let headers = [("authorization", header)];
            let (status, _, body) = send(&self.router, Method::PUT, &uri, &headers, "").await;
            assert_error(
                status,
                &body,
                StatusCode::UNAUTHORIZED,
                "bad-signature",
                false,
            );
            let (again, _, body) = send(&self.router, Method::PUT, &uri, &headers, "").await;
            assert_error(
                again,
                &body,
                StatusCode::UNAUTHORIZED,
                "invalid-challenge",
                true,
            );
        }

        fn audit(&self) -> Vec<Value> {
            self.audit
                .0
                .lock()
                .expect("audit lock")
                .iter()
                .map(|line| serde_json::from_str(line).expect("audit JSON"))
                .collect()
        }
    }

    #[tokio::test]
    async fn registered_is_false_until_the_registration_is_complete() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;
        let (_, _, added) = harness.signed(Method::PUT, &header, &[]).await;
        assert_eq!(added["registered"], false);
        assert_eq!(added["added"], true);
        let (_, _, pending) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(pending["registered"], false);
        assert_eq!(pending["pending"]["unverified"], true);
        assert!(pending["added_at"].is_string());

        harness.site.settle(RID);
        let (_, _, complete) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(complete["registered"], true);
        assert_eq!(complete["pending"], Value::Null);
        let again = harness.header(&key(1), Action::Add, RID).await;
        let (_, _, repeated) = harness.signed(Method::PUT, &again, &[]).await;
        assert_eq!(repeated["registered"], true);
        assert_eq!(repeated["added"], false);
    }

    #[tokio::test]
    async fn a_signed_add_records_the_registration_and_audits_it() {
        let harness = harness(Limits::default());
        let signer = key(1);
        let header = harness.header(&signer, Action::Add, RID).await;

        let (status, headers, body) = harness
            .signed(
                Method::PUT,
                &header,
                &[
                    ("x-forwarded-for", "203.0.113.9"),
                    ("user-agent", "weforge/0.1.0-dev"),
                ],
            )
            .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        let signer_nid = nid(&signer).to_string();
        assert_eq!(
            body,
            json!({"rid": RID, "signer": signer_nid, "registered": false, "added": true})
        );
        let lines = harness.audit.0.lock().expect("audit lock").clone();
        assert_eq!(
            lines,
            [format!(
                "{{\"event\":\"registry-request\",\"via\":\"http\",\"action\":\"add\",\"rid\":\"{RID}\",\"signer_nid\":\"{signer_nid}\",\"ok\":true,\"error_code\":null,\"client\":\"203.0.113.9\",\"user_agent\":\"weforge/0.1.0-dev\"}}"
            )]
        );
        let (_, _, status) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(status["pending"]["unverified"], true);
    }

    #[tokio::test]
    async fn repeating_an_add_changes_nothing() {
        let harness = harness(Limits::default());
        let first = harness.header(&key(1), Action::Add, RID).await;
        harness.signed(Method::PUT, &first, &[]).await;
        let (_, _, before) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;

        let repeated = harness.header(&key(1), Action::Add, RID).await;
        let (status, _, body) = harness.signed(Method::PUT, &repeated, &[]).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["added"], false);
        assert_eq!(body["registered"], false);
        let (_, _, after) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(before["pending"], after["pending"]);

        harness.site.settle(RID);
        let other = harness.header(&key(2), Action::Add, RID).await;
        let (status, _, body) = harness.signed(Method::PUT, &other, &[]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], false);
        let (_, _, settled) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(settled["pending"], Value::Null);
    }

    #[tokio::test]
    async fn an_add_waits_for_another_signers_unverified_add() {
        let harness = harness(Limits::default());
        let first = harness.header(&key(1), Action::Add, RID).await;
        harness.signed(Method::PUT, &first, &[]).await;
        let (_, _, before) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;

        let other = harness.header(&key(2), Action::Add, RID).await;
        let (status, _, body) = harness.signed(Method::PUT, &other, &[]).await;

        assert_error(status, &body, StatusCode::CONFLICT, "unverified-add", true);
        let (_, _, after) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(before, after);
        let audit = harness.audit();
        assert_eq!(audit[1]["signer_nid"], nid(&key(2)).to_string());
        assert_eq!(audit[1]["error_code"], "unverified-add");
    }

    #[tokio::test]
    async fn a_replayed_challenge_is_refused() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;
        harness.signed(Method::PUT, &header, &[]).await;

        let (status, headers, body) = harness.signed(Method::PUT, &header, &[]).await;

        assert_error(
            status,
            &body,
            StatusCode::UNAUTHORIZED,
            "invalid-challenge",
            true,
        );
        assert_eq!(headers["www-authenticate"], "WeForge-SSHSIG");
    }

    #[tokio::test]
    async fn a_signature_for_another_action_is_bad_and_spends_the_challenge() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Remove, RID).await;

        let (status, _, body) = harness.signed(Method::PUT, &header, &[]).await;
        assert_error(
            status,
            &body,
            StatusCode::UNAUTHORIZED,
            "bad-signature",
            false,
        );
        let (again, _, body) = harness.signed(Method::PUT, &header, &[]).await;
        assert_error(
            again,
            &body,
            StatusCode::UNAUTHORIZED,
            "invalid-challenge",
            true,
        );

        let audit = harness.audit();
        assert_eq!(audit[0]["signer_nid"], Value::Null);
        assert_eq!(audit[0]["error_code"], "bad-signature");
        assert_eq!(audit[0]["client"], Value::Null);
        assert_eq!(audit[0]["user_agent"], Value::Null);
    }

    const OTHER_RID: &str = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";

    #[tokio::test]
    async fn a_signature_for_another_repository_is_bad_and_spends_the_challenge() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;

        harness
            .assert_bad_signature_spends(OTHER_RID, &header)
            .await;

        let (_, _, status) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(status["registered"], false);
    }

    #[tokio::test]
    async fn a_signature_for_another_host_is_bad_and_spends_the_challenge() {
        let harness = harness(Limits::default());
        let challenge = harness.challenge().await;
        let header = Harness::forged(
            &key(1),
            "seed.other.example",
            Action::Add,
            RID,
            &challenge,
            challenge,
        );

        harness.assert_bad_signature_spends(RID, &header).await;
    }

    #[tokio::test]
    async fn a_signature_over_another_challenge_is_bad_and_spends_the_one_carried() {
        let harness = harness(Limits::default());
        let signed = harness.challenge().await;
        let carried = harness.challenge().await;
        let header = Harness::forged(&key(1), HOST, Action::Add, RID, &signed, carried);

        harness.assert_bad_signature_spends(RID, &header).await;

        let honest = Harness::forged(&key(1), HOST, Action::Add, RID, &signed, signed);
        let (status, _, body) = harness.signed(Method::PUT, &honest, &[]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn a_busy_answer_leaves_the_challenge_unspent() {
        let harness = harness(Limits {
            writes: 1,
            ..Limits::default()
        });
        let first = harness.header(&key(1), Action::Add, RID).await;
        let second = harness.header(&key(1), Action::Add, OTHER_RID).await;
        let second_uri = format!("/registry/v1/repositories/{OTHER_RID}");

        // Hold the ledger's write lock so the first add keeps the only write
        // slot while it waits on SQLite's busy timeout.
        let lock = lock_connection(&harness.site.ledger);
        lock.execute("BEGIN IMMEDIATE").expect("hold write lock");
        let router = harness.router.clone();
        let blocked = tokio::spawn(async move {
            send(
                &router,
                Method::PUT,
                &status_uri(""),
                &[("authorization", first.as_str())],
                "",
            )
            .await
        });

        // A header with a challenge never issued takes a slot when one is
        // free and then fails `invalid-challenge`, spending nothing, so it
        // shows without a race when the first add holds the slot.
        let unissued = Harness::forged(
            &key(1),
            HOST,
            Action::Add,
            OTHER_RID,
            &Challenge::from_bytes([0; 32]),
            Challenge::from_bytes([0; 32]),
        );
        let mut occupied = false;
        for _ in 0..250 {
            let (status, _, _) = send(
                &harness.router,
                Method::PUT,
                &second_uri,
                &[("authorization", unissued.as_str())],
                "",
            )
            .await;
            if status == StatusCode::SERVICE_UNAVAILABLE {
                occupied = true;
                break;
            }
            sleep_ms(10).await;
        }
        assert!(occupied, "the first add never held the write slot");

        let (status, _, body) = send(
            &harness.router,
            Method::PUT,
            &second_uri,
            &[("authorization", second.as_str())],
            "",
        )
        .await;
        assert_error(status, &body, StatusCode::SERVICE_UNAVAILABLE, "busy", true);

        lock.execute("COMMIT").expect("release write lock");
        drop(lock);
        let (status, _, body) = blocked.await.expect("first add");
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, _, body) = send(
            &harness.router,
            Method::PUT,
            &second_uri,
            &[("authorization", second.as_str())],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], true);
    }

    #[tokio::test]
    async fn the_audit_records_a_path_rid_only_up_to_128_bytes() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;
        for length in [128, 129, 4000] {
            let uri = format!("/registry/v1/repositories/{}", "z".repeat(length));
            let (status, _, body) = send(
                &harness.router,
                Method::PUT,
                &uri,
                &[("authorization", header.as_str())],
                "",
            )
            .await;
            assert_error(status, &body, StatusCode::BAD_REQUEST, "invalid-rid", false);
        }

        let audit = harness.audit();
        assert_eq!(audit[0]["rid"], "z".repeat(128));
        assert_eq!(audit[1]["rid"], Value::Null);
        assert_eq!(audit[2]["rid"], Value::Null);
        assert!(audit.iter().all(|line| line["error_code"] == "invalid-rid"));
    }

    #[tokio::test]
    async fn a_malformed_request_is_invalid_and_leaves_the_challenge_unspent() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;
        let put = |headers: Vec<(&'static str, String)>, body: &'static str| {
            let router = harness.router.clone();
            async move {
                let borrowed: Vec<(&str, &str)> = headers
                    .iter()
                    .map(|(name, value)| (*name, value.as_str()))
                    .collect();
                send(&router, Method::PUT, &status_uri(""), &borrowed, body).await
            }
        };

        for (headers, body) in [
            (vec![], ""),
            (vec![("authorization", "Bearer token".to_owned())], ""),
            (
                vec![
                    ("authorization", header.clone()),
                    ("authorization", header.clone()),
                ],
                "",
            ),
            (vec![("authorization", header.clone())], "x"),
        ] {
            let (status, _, body) = put(headers, body).await;
            assert_error(
                status,
                &body,
                StatusCode::BAD_REQUEST,
                "invalid-request",
                false,
            );
        }

        let (status, _, body) = harness.signed(Method::PUT, &header, &[]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn a_delegate_removes_a_settled_repository() {
        let harness = harness(Limits::default());
        let signer = key(1);
        let signer_nid = nid(&signer).to_string();
        harness.site.identity(RID, &[&signer_nid]);
        let add = harness.header(&signer, Action::Add, RID).await;
        harness.signed(Method::PUT, &add, &[]).await;
        harness.site.settle(RID);

        let remove = harness.header(&signer, Action::Remove, RID).await;
        let (status, _, body) = harness.signed(Method::DELETE, &remove, &[]).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({"rid": RID, "signer": signer_nid, "registered": false, "removed": true})
        );
        let (_, _, status) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(status["registered"], false);
        assert_eq!(status["pending"]["unverified"], false);
        assert_eq!(harness.audit()[1]["action"], "remove");
    }

    #[tokio::test]
    async fn only_a_current_delegate_may_remove() {
        let harness = harness(Limits::default());
        let delegate = key(1);
        harness.site.identity(RID, &[&nid(&delegate).to_string()]);
        let add = harness.header(&delegate, Action::Add, RID).await;
        harness.signed(Method::PUT, &add, &[]).await;
        harness.site.settle(RID);

        let remove = harness.header(&key(2), Action::Remove, RID).await;
        let (status, _, body) = harness.signed(Method::DELETE, &remove, &[]).await;

        assert_error(status, &body, StatusCode::FORBIDDEN, "not-delegate", false);
    }

    #[tokio::test]
    async fn removal_waits_for_an_unverified_add() {
        let harness = harness(Limits::default());
        let signer = key(1);
        let add = harness.header(&signer, Action::Add, RID).await;
        harness.signed(Method::PUT, &add, &[]).await;

        let remove = harness.header(&signer, Action::Remove, RID).await;
        let (status, _, body) = harness.signed(Method::DELETE, &remove, &[]).await;

        assert_error(status, &body, StatusCode::CONFLICT, "unverified-add", true);
    }

    #[tokio::test]
    async fn removing_an_unregistered_repository_succeeds_without_change() {
        let harness = harness(Limits::default());
        let remove = harness.header(&key(1), Action::Remove, RID).await;
        let (status, _, body) = harness.signed(Method::DELETE, &remove, &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["registered"], false);
        assert_eq!(body["removed"], false);
    }

    #[tokio::test]
    async fn writes_beyond_their_limit_are_busy() {
        let harness = harness(Limits {
            writes: 0,
            ..Limits::default()
        });
        let header = harness.header(&key(1), Action::Add, RID).await;
        let (status, _, body) = harness.signed(Method::PUT, &header, &[]).await;
        assert_error(status, &body, StatusCode::SERVICE_UNAVAILABLE, "busy", true);
        assert_eq!(harness.audit()[0]["error_code"], "busy");
    }

    #[tokio::test]
    async fn a_removed_ledger_refuses_writes_without_recreating_it() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;
        std::fs::remove_file(&harness.site.ledger).expect("remove ledger");

        let (status, _, body) = harness.signed(Method::PUT, &header, &[]).await;

        assert_error(
            status,
            &body,
            StatusCode::SERVICE_UNAVAILABLE,
            "ledger-failed",
            true,
        );
        assert!(!harness.site.ledger.exists());
    }

    /// Yields to the runtime (rather than blocking its only thread) for
    /// `duration_ms`, so a `#[tokio::test]`'s default single-threaded
    /// executor can keep polling other tasks meanwhile.
    async fn sleep_ms(duration_ms: u64) {
        tokio::task::spawn_blocking(move || {
            std::thread::sleep(std::time::Duration::from_millis(duration_ms));
        })
        .await
        .expect("sleep task");
    }

    /// A second ledger connection for a test to hold the write lock on.
    ///
    /// It needs a busy timeout to release the lock. In rollback-journal
    /// mode, COMMIT takes an exclusive lock even when the transaction wrote
    /// nothing. The blocked request's connection holds a shared lock while
    /// it validates the schema and at each retry of its own BEGIN IMMEDIATE.
    /// Without a timeout, a COMMIT that lands in such a window fails at once
    /// with "database is locked".
    fn lock_connection(ledger: &std::path::Path) -> sqlite::Connection {
        let mut lock = sqlite::open(ledger).expect("open second connection");
        lock.set_busy_timeout(5_000)
            .expect("set second connection's busy timeout");
        lock
    }

    #[tokio::test]
    async fn a_disconnect_after_the_write_starts_still_audits_it() {
        let harness = harness(Limits::default());
        let header = harness.header(&key(1), Action::Add, RID).await;

        // Hold the ledger's write lock on a second connection, so the
        // request's own write blocks on SQLite's busy timeout, the way a
        // slow reconciler or a concurrent request could.
        let lock = lock_connection(&harness.site.ledger);
        lock.execute("BEGIN IMMEDIATE").expect("hold write lock");

        let request = Request::builder()
            .method(Method::PUT)
            .uri(status_uri(""))
            .header("authorization", header.as_str())
            .body(Body::from(""))
            .expect("request");
        let router = harness.router.clone();
        let task = tokio::spawn(async move { router.oneshot(request).await });

        sleep_ms(200).await;
        // Simulate the client disconnecting while the write is still
        // blocked on the lock: axum drops the handler's future here.
        task.abort();

        lock.execute("COMMIT").expect("release write lock");
        drop(lock);

        let mut lines = Vec::new();
        for _ in 0..50 {
            lines = harness.audit.0.lock().expect("audit lock").clone();
            if !lines.is_empty() {
                break;
            }
            sleep_ms(200).await;
        }

        assert_eq!(lines.len(), 1, "{lines:?}");
        let line: Value = serde_json::from_str(&lines[0]).expect("audit JSON");
        assert_eq!(line["via"], "http");
        assert_eq!(line["action"], "add");
        assert_eq!(line["ok"], true);
        let (_, _, status) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(status["registered"], false);
    }

    #[test]
    fn only_a_single_valid_forwarded_address_is_recorded() {
        use super::forwarded_client;
        let mut headers = HeaderMap::new();
        assert_eq!(forwarded_client(&headers), None);
        headers.insert("x-forwarded-for", HeaderValue::from_static(" 2001:db8::1 "));
        assert_eq!(forwarded_client(&headers).as_deref(), Some("2001:db8::1"));
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 198.51.100.2"),
        );
        assert_eq!(forwarded_client(&headers), None);
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("not-an-address"),
        );
        assert_eq!(forwarded_client(&headers), None);
    }

    #[test]
    fn the_user_agent_is_recorded_only_when_short_and_printable() {
        // `from_bytes` admits what `from_str` refuses, such as non-ASCII.
        let headers = |values: &[&str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(
                    axum::http::header::USER_AGENT,
                    HeaderValue::from_bytes(value.as_bytes()).expect("header value"),
                );
            }
            headers
        };
        let (longest, longer) = ("a".repeat(128), "a".repeat(129));
        assert_eq!(
            user_agent(&headers(&["weforge/0.1.0-dev"])).as_deref(),
            Some("weforge/0.1.0-dev")
        );
        assert_eq!(user_agent(&headers(&["a"])).as_deref(), Some("a"));
        assert_eq!(
            user_agent(&headers(&[longest.as_str()])),
            Some(longest.clone())
        );
        assert_eq!(user_agent(&headers(&[longer.as_str()])), None);
        assert_eq!(user_agent(&headers(&[])), None);
        assert_eq!(user_agent(&headers(&[""])), None);
        assert_eq!(user_agent(&headers(&["weforge/é"])), None);
        assert_eq!(user_agent(&headers(&["weforge\t1"])), None);
        assert_eq!(user_agent(&headers(&["a", "b"])), None);
    }

    #[tokio::test]
    async fn discovery_names_the_service_its_build_and_its_contract() {
        let harness = harness(Limits::default());
        let (status, headers, body) =
            send(&harness.router, Method::GET, "/registry", &[], "").await;
        let version = conventions::version!();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            body,
            json!({"service": "registry", "version": version.version(),
                   "commit": version.commit(), "contracts": ["weforge-registry-v1"]})
        );
        assert!(harness.audit.0.lock().expect("audit lock").is_empty());
    }

    #[tokio::test]
    async fn the_discovery_document_advertises_pages_status_when_configured() {
        let harness = harness_configured(Limits::default(), |config| {
            config.pages_status_url =
                Some(StatusUrl::from_str("https://pages.example.com/status/").expect("status URL"));
        });
        let (status, _, body) = send(&harness.router, Method::GET, "/registry", &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["services"],
            json!({"pages": {"status": "https://pages.example.com/status/"}})
        );
        assert_eq!(body["contracts"], json!(["weforge-registry-v1"]));
    }

    #[tokio::test]
    async fn discovery_lists_the_releases_status_address() {
        let harness = harness_configured(Limits::default(), |config| {
            config.pages_status_url =
                Some(StatusUrl::from_str("https://pages.example.com/status/").expect("status URL"));
            config.releases_status_url = Some(
                StatusUrl::from_str("https://releases.example.com/status/").expect("status URL"),
            );
        });
        let (status, _, body) = send(&harness.router, Method::GET, "/registry", &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["services"],
            json!({"pages": {"status": "https://pages.example.com/status/"},
                   "releases": {"status": "https://releases.example.com/status/"}})
        );
    }

    #[tokio::test]
    async fn discovery_without_releases_omits_it() {
        let harness = harness_configured(Limits::default(), |config| {
            config.pages_status_url =
                Some(StatusUrl::from_str("https://pages.example.com/status/").expect("status URL"));
        });
        let (status, _, body) = send(&harness.router, Method::GET, "/registry", &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["services"],
            json!({"pages": {"status": "https://pages.example.com/status/"}})
        );
    }

    #[test]
    fn a_status_url_is_an_https_directory_on_a_lowercase_host() {
        for valid in [
            "https://pages.weforge.build/status/",
            "https://pages.example.com/",
            "https://p.example/a/b-c_d.e~f/",
        ] {
            assert_eq!(
                StatusUrl::from_str(valid).map(|url| url.as_str().to_owned()),
                Ok(valid.to_owned())
            );
        }
        for invalid in [
            "",
            "pages.example.com/status/",
            "http://pages.example.com/status/",
            "https://pages.example.com",
            "https://pages.example.com/status",
            "https://Pages.example.com/status/",
            "https://pages.example.com:8443/status/",
            "https://user@pages.example.com/status/",
            "https://pages.example.com/status/?x=1",
            "https://pages.example.com/status/#top",
            "https://pages.example.com//status/",
            "https://pages.example.com/../status/",
            "https://pages.example.com/st atus/",
            " https://pages.example.com/status/",
        ] {
            assert!(
                StatusUrl::from_str(invalid).is_err(),
                "accepted {invalid:?}"
            );
        }
    }

    #[tokio::test]
    async fn discovery_answers_while_the_ledger_cannot_be_read() {
        let harness = harness(Limits::default());
        std::fs::remove_file(&harness.site.ledger).expect("remove the ledger");
        let (status, _, body) = send(&harness.router, Method::GET, "/registry", &[], "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["contracts"], json!(["weforge-registry-v1"]));
    }

    #[tokio::test]
    async fn only_the_exact_discovery_path_answers_without_a_query_or_body() {
        let harness = harness(Limits::default());
        for (method, uri, body, expected) in [
            (Method::GET, "/registry/", "", StatusCode::NOT_FOUND),
            (
                Method::POST,
                "/registry",
                "",
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (Method::GET, "/registry?x=1", "", StatusCode::BAD_REQUEST),
            (Method::GET, "/registry", "x", StatusCode::BAD_REQUEST),
        ] {
            let (status, _, reply) = send(&harness.router, method, uri, &[], body).await;
            assert_error(status, &reply, expected, "invalid-request", false);
        }
    }

    #[tokio::test]
    async fn the_v1_prefix_itself_is_not_an_endpoint() {
        let harness = harness(Limits::default());
        let (status, _, body) = send(&harness.router, Method::GET, "/registry/v1", &[], "").await;
        assert_error(
            status,
            &body,
            StatusCode::NOT_FOUND,
            "invalid-request",
            false,
        );
    }

    async fn send_raw(
        router: &Router,
        method: Method,
        uri: &str,
    ) -> (StatusCode, HeaderMap, usize) {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router is infallible");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        (status, headers, bytes.len())
    }

    /// The contract's "HEAD on a GET endpoint answers as GET": the same
    /// status and headers, and no body; and on the challenges path, which
    /// has no `GET`, `HEAD` is `405`.
    #[tokio::test]
    async fn head_on_a_get_endpoint_answers_as_get_without_a_body() {
        let harness = harness(Limits::default());
        let repository = format!("/registry/v1/repositories/{RID}");
        for uri in ["/registry", repository.as_str(), "/registry/v1/services/ci"] {
            let (got_status, got_headers, got_body) =
                send_raw(&harness.router, Method::GET, uri).await;
            let (status, headers, body) = send_raw(&harness.router, Method::HEAD, uri).await;
            assert!(got_body > 0, "{uri}: GET has a body");
            assert_eq!(status, got_status, "{uri}");
            assert_eq!(headers, got_headers, "{uri}");
            assert_eq!(body, 0, "{uri}: HEAD has a body");
        }
        let (status, _, _) = send_raw(
            &harness.router,
            Method::HEAD,
            &registry_api::challenges_path(),
        )
        .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    }

    /// The contract's "Every response has … `Cache-Control: no-store`",
    /// which no test held for refusals.
    #[tokio::test]
    async fn every_refusal_is_never_cached() {
        let harness = harness(Limits::default());
        let repository = format!("/registry/v1/repositories/{RID}");
        for (method, uri) in [
            (Method::GET, "/registry/v1/services/pages"),
            (Method::GET, "/elsewhere"),
            (Method::PATCH, "/registry/v1/challenges"),
            (Method::PUT, repository.as_str()),
        ] {
            let (status, headers, body) = send(&harness.router, method, uri, &[], "").await;
            assert!(status.is_client_error(), "{uri}: {status} {body}");
            assert_eq!(headers["cache-control"], "no-store", "{uri}");
        }
    }
}
