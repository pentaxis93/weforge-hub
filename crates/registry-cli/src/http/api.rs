//! The registry's HTTP interface: routes, wire types, error mapping,
//! concurrency limits and audit lines.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use registry::{
    Added, DeregistrationCause, Error, ErrorCode, ExplorerUrl, Host, NativePolicy, NativeScope,
    PublicUrl, Registration, Registry, Removed, Status, StatusQuery, Target, Verification,
    parse_rid,
};
use seed_radicle::{CancellationToken, Nid, Profile, Rid};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::audit::{Request, Via};
use crate::http::auth;
use crate::http::challenge::{self, IssueError, Store};
use crate::http::message::{Action, Authorization, signed_text};

/// Every registry path starts with this prefix.
pub const PREFIX: &str = "/registry/v1";

/// The largest status query string accepted, in bytes.
pub const MAX_QUERY_BYTES: usize = 16 * 1024;

/// The longest path RID an audit line records as given, in bytes; a longer
/// one is recorded as null, so a client cannot make audit lines large.
pub const MAX_AUDIT_RID_BYTES: usize = 128;

/// The service never runs `rad`: status and remove only read the profile, and
/// an action against this path would fail.
const NO_RAD: &str = "/dev/null";

/// Where the service finds its ledger and profile, the host it signs for, and
/// the Explorer its status links to; without one, `https://<public_host>`.
#[derive(Clone, Debug)]
pub struct Config {
    pub ledger: PathBuf,
    pub rad_home: PathBuf,
    pub public_host: Host,
    pub explorer_url: Option<ExplorerUrl>,
}

/// Bounds on concurrent work and outstanding challenges.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Concurrent add or remove calls.
    pub writes: usize,
    /// Concurrent status calls that verify a target.
    pub verifications: usize,
    /// Concurrent status calls without a target.
    pub statuses: usize,
    pub challenge_capacity: usize,
    pub challenge_lifetime: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            writes: 4,
            verifications: 2,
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
        eprintln!("{line}");
    }
}

pub(crate) struct Shared {
    pub(crate) config: Config,
    pub(crate) challenges: Store,
    pub(crate) writes: Arc<Semaphore>,
    pub(crate) verifications: Arc<Semaphore>,
    pub(crate) statuses: Arc<Semaphore>,
    pub(crate) audit: Arc<dyn AuditSink>,
}

/// The registry's routes under [`PREFIX`], with every other path answering
/// `404` and every other method `405`, both as `invalid-request`.
pub fn router(config: Config, limits: Limits, audit: Arc<dyn AuditSink>) -> Router {
    let shared = Arc::new(Shared {
        config,
        challenges: Store::new(limits.challenge_lifetime, limits.challenge_capacity),
        writes: Arc::new(Semaphore::new(limits.writes)),
        verifications: Arc::new(Semaphore::new(limits.verifications)),
        statuses: Arc::new(Semaphore::new(limits.statuses)),
        audit,
    });
    Router::new()
        .route(&format!("{PREFIX}/challenges"), post(issue_challenge))
        .route(
            &format!("{PREFIX}/repositories/{{rid}}"),
            get(status).put(add).delete(remove),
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
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Library(error) => error.code().as_str(),
            Self::InvalidRequest(_) | Self::Unrouted(_) => "invalid-request",
            Self::InvalidChallenge => "invalid-challenge",
            Self::BadSignature(_) => "bad-signature",
            Self::Busy(_) => "busy",
        }
    }

    pub(crate) fn parts(&self) -> (StatusCode, &'static str, String, bool) {
        let code = self.code();
        match self {
            Self::Library(error) => (
                library_status(error),
                code,
                error.to_string(),
                error.retryable(),
            ),
            Self::InvalidRequest(message) => {
                (StatusCode::BAD_REQUEST, code, message.clone(), false)
            }
            Self::Unrouted(status) => (
                *status,
                code,
                "no such registry resource or method".to_owned(),
                false,
            ),
            Self::InvalidChallenge => (
                StatusCode::UNAUTHORIZED,
                code,
                "challenge is unknown, spent or expired".to_owned(),
                true,
            ),
            Self::BadSignature(message) => (StatusCode::UNAUTHORIZED, code, message.clone(), false),
            Self::Busy(message) => (
                StatusCode::SERVICE_UNAVAILABLE,
                code,
                (*message).to_owned(),
                true,
            ),
        }
    }
}

fn library_status(error: &Error) -> StatusCode {
    match error.code() {
        ErrorCode::InvalidRid | ErrorCode::InvalidTarget => StatusCode::BAD_REQUEST,
        ErrorCode::NotDelegate => StatusCode::FORBIDDEN,
        ErrorCode::UnverifiedAdd | ErrorCode::ReconciliationPending => StatusCode::CONFLICT,
        _ if error.retryable() => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: ErrorJson,
}

#[derive(Serialize)]
struct ErrorJson {
    code: &'static str,
    message: String,
    retryable: bool,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message, retryable) = self.parts();
        let mut response = ok(
            status,
            ErrorBody {
                error: ErrorJson {
                    code,
                    message,
                    retryable,
                },
            },
        );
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

#[derive(Serialize)]
struct ChallengeJson {
    challenge: String,
    expires_in: u64,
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
            ChallengeJson {
                challenge: challenge.to_string(),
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

/// The members of a status request's query string.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetFields {
    creator_nid: Option<String>,
    branch: Option<String>,
    initial_commit: Option<String>,
}

fn status_query(rid: Rid, query: Option<&str>) -> Result<StatusQuery, ApiError> {
    let query = query.unwrap_or("");
    if query.len() > MAX_QUERY_BYTES {
        return Err(ApiError::InvalidRequest(
            "status query exceeds 16 KiB".to_owned(),
        ));
    }
    let fields: TargetFields = serde_urlencoded::from_str(query)
        .map_err(|error| ApiError::InvalidRequest(format!("invalid status query: {error}")))?;
    match (fields.creator_nid, fields.branch, fields.initial_commit) {
        (None, None, None) => Ok(StatusQuery::of(rid)),
        (Some(creator_nid), Some(branch), Some(initial_commit)) => {
            let document = serde_json::json!({
                "schema_version": 1,
                "rid": rid.to_string(),
                "creator_nid": creator_nid,
                "branch": branch,
                "initial_commit": initial_commit,
            });
            let bytes = serde_json::to_vec(&document)
                .map_err(|error| ApiError::Library(Error::OperationFailed(error.to_string())))?;
            Target::from_json(&bytes)
                .and_then(|target| StatusQuery::with_target(rid, target))
                .map_err(ApiError::Library)
        }
        _ => Err(ApiError::Library(Error::InvalidTarget(
            "creator_nid, branch and initial_commit must be given together".to_owned(),
        ))),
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
    let query = status_query(path_rid(rid)?, query.as_deref())?;
    let permit = match query.target() {
        Some(_) => acquire(
            &shared.verifications,
            "too many status verifications are running",
        )?,
        None => acquire(&shared.statuses, "too many status requests are running")?,
    };
    let config = shared.config.clone();
    let status = blocking(permit, move |cancellation| {
        let registry = Registry::open_existing(&config.ledger)?;
        let profile = open_profile(&config)?;
        let public_url = PublicUrl::new(config.public_host.clone(), config.explorer_url.clone());
        registry.status(&query, &profile, Some(&public_url), cancellation)
    })
    .await?;
    Ok(ok(StatusCode::OK, status_json(status)))
}

#[derive(Serialize)]
struct AddedJson {
    rid: String,
    signer: String,
    registered: bool,
    added: bool,
}

#[derive(Serialize)]
struct RemovedJson {
    rid: String,
    signer: String,
    registered: bool,
    removed: bool,
}

impl AddedJson {
    fn new(rid: &Rid, signer: &Nid, added: Added) -> Self {
        let (registered, added) = match added {
            Added::Requested => (false, true),
            Added::AlreadyPending => (false, false),
            Added::AlreadyRegistered => (true, false),
        };
        Self {
            rid: rid.to_string(),
            signer: signer.to_string(),
            registered,
            added,
        }
    }
}

impl RemovedJson {
    fn new(rid: &Rid, signer: &Nid, removed: Removed) -> Self {
        let (registered, removed) = match removed {
            Removed::Deregistering => (false, true),
            Removed::NotRegistered => (false, false),
        };
        Self {
            rid: rid.to_string(),
            signer: signer.to_string(),
            registered,
            removed,
        }
    }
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
    let line = Request {
        via: Via::Http,
        action: action.as_str(),
        rid: raw_rid.as_deref(),
        signer_nid: signer_nid.as_deref(),
        ok: result.is_ok(),
        error_code: result.as_ref().err().map(ApiError::code),
        client: client.as_deref(),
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
        &shared.config.public_host,
        action,
        &rid,
        &authorization.challenge,
    );
    let nid = auth::verify(&text, &authorization.signature)
        .map_err(|error| ApiError::BadSignature(error.to_string()))?;
    *signer = Some(nid);
    let config = shared.config.clone();
    match action {
        Action::Add => {
            let added = blocking(permit, move |cancellation| {
                Registry::open_existing(&config.ledger)?.add(&rid, &nid, cancellation)
            })
            .await?;
            Ok(ok(StatusCode::OK, AddedJson::new(&rid, &nid, added)))
        }
        Action::Remove => {
            let removed = blocking(permit, move |cancellation| {
                let registry = Registry::open_existing(&config.ledger)?;
                let profile = open_profile(&config)?;
                registry.remove(&rid, &nid, &profile, cancellation)
            })
            .await?;
            Ok(ok(StatusCode::OK, RemovedJson::new(&rid, &nid, removed)))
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

#[derive(Serialize)]
struct StatusJson {
    registered: bool,
    added_at: Option<String>,
    pending: Option<PendingJson>,
    seeding: Option<SeedingJson>,
    delegates: Vec<DelegateJson>,
    target: Option<TargetJson>,
    url: Option<String>,
}

#[derive(Serialize)]
struct PendingJson {
    requested_at: String,
    unverified: bool,
}

#[derive(Serialize)]
struct SeedingJson {
    policy: NativePolicy,
    scope: NativeScope,
}

#[derive(Serialize)]
struct DelegateJson {
    nid: String,
    branches: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct TargetJson {
    verification: Verification,
    error_code: Option<ErrorCode>,
}

/// The status members that say what state the registration is in:
/// `registered`, `added_at` and `pending`.
fn registration_members(registration: Registration) -> (bool, Option<String>, Option<PendingJson>) {
    let registered = registration.is_registered();
    let (added_at, pending) = match registration {
        Registration::Unregistered => (None, None),
        Registration::Pending {
            requested_at,
            added_at,
            ..
        } => (
            Some(added_at.to_string()),
            Some(PendingJson {
                requested_at: requested_at.to_string(),
                unverified: true,
            }),
        ),
        Registration::Registered {
            added_at,
            restore_requested_at,
        } => (
            Some(added_at.to_string()),
            restore_requested_at.map(|requested_at| PendingJson {
                requested_at: requested_at.to_string(),
                unverified: false,
            }),
        ),
        Registration::Deregistering {
            requested_at,
            cause,
        } => (
            None,
            Some(PendingJson {
                requested_at: requested_at.to_string(),
                unverified: cause == DeregistrationCause::Rejected,
            }),
        ),
    };
    (registered, added_at, pending)
}

fn status_json(status: Status) -> StatusJson {
    let (registered, added_at, pending) = registration_members(status.registration);
    StatusJson {
        registered,
        added_at,
        pending,
        seeding: status.seeding.map(|seeding| SeedingJson {
            policy: seeding.policy,
            scope: seeding.scope,
        }),
        delegates: status
            .delegates
            .into_iter()
            .map(|delegate| DelegateJson {
                nid: delegate.nid.to_string(),
                branches: delegate
                    .branches
                    .into_iter()
                    .map(|(name, oid)| (name.to_string(), oid.to_string()))
                    .collect(),
            })
            .collect(),
        target: status.target.map(|target| TargetJson {
            verification: target.verification,
            error_code: target.error_code,
        }),
        url: status.url,
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, Method, Request, StatusCode};
    use registry::{
        Added, DeregistrationCause, ExplorerUrl, Host, Registration, Registry, Removed, Status,
        Timestamp,
    };
    use seed_radicle::{CancellationToken, Nid, Rid};
    use serde_json::{Value, json};
    use tower::ServiceExt as _;

    use ssh_key::PrivateKey;

    use super::{AddedJson, AuditSink, Config, Limits, RemovedJson, router, status_json};
    use crate::http::message::{Action, Authorization, Challenge, signed_text};
    use crate::http::testing::{Site, key, nid, sign};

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
        let site = Site::new();
        let audit = Arc::new(Recorded::default());
        let router = router(
            Config {
                ledger: site.ledger.clone(),
                rad_home: site.home.clone(),
                public_host: Host::from_str(HOST).expect("host"),
                explorer_url: explorer_url
                    .map(|url| ExplorerUrl::from_str(url).expect("explorer URL")),
            },
            limits,
            audit.clone(),
        );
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
        assert!(challenge.parse::<crate::http::message::Challenge>().is_ok());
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
                "target": null,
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
    async fn a_target_needs_all_three_parameters_and_nothing_else() {
        let harness = harness(Limits::default());
        for (query, code) in [
            ("?creator_nid=z6Mk", "invalid-target"),
            ("?creator_nid=&branch=&initial_commit=", "invalid-target"),
            ("?other=1", "invalid-request"),
            (
                "?creator_nid=a&creator_nid=b&branch=c&initial_commit=d",
                "invalid-request",
            ),
        ] {
            let (status, _, body) =
                send(&harness.router, Method::GET, &status_uri(query), &[], "").await;
            assert_error(status, &body, StatusCode::BAD_REQUEST, code, false);
        }
        let oversized = format!("?other={}", "a".repeat(super::MAX_QUERY_BYTES));
        let (status, _, body) = send(
            &harness.router,
            Method::GET,
            &status_uri(&oversized),
            &[],
            "",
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
    async fn a_complete_target_reports_its_verification() {
        let harness = harness(Limits::default());
        let commit = harness.site.identity(RID, &[NID]);
        let query = format!("?creator_nid={NID}&branch=refs/heads/main&initial_commit={commit}");

        let (status, _, body) =
            send(&harness.router, Method::GET, &status_uri(&query), &[], "").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["target"]["verification"], "failed");
        assert!(body["target"]["error_code"].is_string());
    }

    #[tokio::test]
    async fn target_verification_beyond_its_limit_is_busy() {
        let harness = harness(Limits {
            verifications: 0,
            ..Limits::default()
        });
        let query = format!(
            "?creator_nid={NID}&branch=refs/heads/main&initial_commit={}",
            "0".repeat(40)
        );
        let (status, _, body) =
            send(&harness.router, Method::GET, &status_uri(&query), &[], "").await;
        assert_error(status, &body, StatusCode::SERVICE_UNAVAILABLE, "busy", true);
        let (plain, _, _) = send(&harness.router, Method::GET, &status_uri(""), &[], "").await;
        assert_eq!(plain, StatusCode::OK);
    }

    #[tokio::test]
    async fn status_without_a_target_beyond_its_limit_is_busy() {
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
        assert_eq!(
            (limits.writes, limits.verifications, limits.statuses),
            (4, 2, 32)
        );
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
    fn add_and_remove_outcomes_keep_their_json_members() {
        let rid = Rid::from_str(RID).expect("RID");
        let signer = Nid::from_str(NID).expect("NID");
        let added = |outcome| serde_json::to_value(AddedJson::new(&rid, &signer, outcome)).ok();
        let removed = |outcome| serde_json::to_value(RemovedJson::new(&rid, &signer, outcome)).ok();

        assert_eq!(
            added(Added::Requested),
            Some(json!({"rid": RID, "signer": NID, "registered": false, "added": true}))
        );
        assert_eq!(
            added(Added::AlreadyPending),
            Some(json!({"rid": RID, "signer": NID, "registered": false, "added": false}))
        );
        assert_eq!(
            added(Added::AlreadyRegistered),
            Some(json!({"rid": RID, "signer": NID, "registered": true, "added": false}))
        );
        assert_eq!(
            removed(Removed::Deregistering),
            Some(json!({"rid": RID, "signer": NID, "registered": false, "removed": true}))
        );
        assert_eq!(
            removed(Removed::NotRegistered),
            Some(json!({"rid": RID, "signer": NID, "registered": false, "removed": false}))
        );
    }

    #[test]
    fn every_registration_state_keeps_its_status_members() {
        let nid = Nid::from_str("z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t").expect("NID");
        let added = "2020-01-02T03:04:05Z";
        let requested = "2020-01-03T00:00:00Z";
        let at = |value: &str| value.parse::<Timestamp>().expect("timestamp");
        let cases = [
            (
                Registration::Unregistered,
                json!({"registered": false, "added_at": null, "pending": null}),
            ),
            (
                Registration::Pending {
                    requested_by: nid,
                    requested_at: at(requested),
                    added_at: at(added),
                },
                json!({"registered": false, "added_at": added,
                    "pending": {"requested_at": requested, "unverified": true}}),
            ),
            (
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: None,
                },
                json!({"registered": true, "added_at": added, "pending": null}),
            ),
            (
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: Some(at(requested)),
                },
                json!({"registered": true, "added_at": added,
                    "pending": {"requested_at": requested, "unverified": false}}),
            ),
            (
                Registration::Deregistering {
                    requested_at: at(requested),
                    cause: DeregistrationCause::Removed,
                },
                json!({"registered": false, "added_at": null,
                    "pending": {"requested_at": requested, "unverified": false}}),
            ),
            (
                Registration::Deregistering {
                    requested_at: at(requested),
                    cause: DeregistrationCause::Rejected,
                },
                json!({"registered": false, "added_at": null,
                    "pending": {"requested_at": requested, "unverified": true}}),
            ),
        ];
        for (registration, expected) in cases {
            let name = format!("{registration:?}");
            let status = status_json(Status {
                registration,
                seeding: None,
                delegates: Vec::new(),
                target: None,
                url: None,
            });
            let mut body = serde_json::to_value(status).expect("status JSON");
            for member in ["seeding", "delegates", "target", "url"] {
                body.as_object_mut().expect("status object").remove(member);
            }
            assert_eq!(body, expected, "{name}");
        }
    }

    #[test]
    fn library_errors_map_to_their_http_status() {
        use registry::Error;

        use super::ApiError;
        for (error, status) in [
            (Error::InvalidRid(String::new()), StatusCode::BAD_REQUEST),
            (Error::InvalidTarget(String::new()), StatusCode::BAD_REQUEST),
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
            assert_eq!(ApiError::Library(error).parts().0, status);
        }
        assert_eq!(
            ApiError::InvalidChallenge.parts(),
            (
                StatusCode::UNAUTHORIZED,
                "invalid-challenge",
                "challenge is unknown, spent or expired".to_owned(),
                true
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
                "busy",
                "full".to_owned(),
                true
            )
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
            let text = signed_text(
                &Host::from_str(HOST).expect("host"),
                action,
                &Rid::from_str(rid).expect("rid"),
                &challenge,
            );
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
                &Host::from_str(host).expect("host"),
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
            .signed(Method::PUT, &header, &[("x-forwarded-for", "203.0.113.9")])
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
                "{{\"event\":\"registry-request\",\"via\":\"http\",\"action\":\"add\",\"rid\":\"{RID}\",\"signer_nid\":\"{signer_nid}\",\"ok\":true,\"error_code\":null,\"client\":\"203.0.113.9\"}}"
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
        use axum::http::HeaderValue;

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
}
