//! `weforge status`: how `WeForge` sees one repository, read from the seed's
//! registry and from the status document of each `WeForge` service this
//! command knows that the seed advertises, today `WeForge` Pages. It needs no
//! key and changes nothing.

use std::fmt::Write as _;
use std::time::Instant;

use registry_api::PAGES;
use serde::Serialize;
use status_api::{Document, Kind, Name, SCHEMA_VERSION, State};
use time::OffsetDateTime;

use crate::{
    cli::StatusRequest,
    registry::{
        self,
        flow::{self, ServiceAnswer},
        transport::Client,
        wire::{MAX_STATUS_BYTES, Status},
    },
    remove,
    report::{Error, ErrorCode, Report, sanitize},
    setup::Environment,
};

/// What the `pages.toml` steps name.
const PAGES_FILE: &str = ".weforge/pages.toml";

/// What each `WeForge` service this command knows reports for the
/// repository, `WeForge` Pages first. A service the seed does not advertise
/// is absent; one that holds nothing for the repository is null.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Services {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<Option<ServiceStatus>>,
}

/// A service's status document, less the `schema_version` and `rid` the
/// report already carries in its own terms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ServiceStatus {
    #[serde(with = "status_api::rfc3339")]
    pub run: OffsetDateTime,
    #[serde(with = "status_api::rfc3339")]
    pub stale_after: OffsetDateTime,
    pub declared: bool,
    pub names: Vec<Name>,
    pub notes: Vec<String>,
}

impl From<Document> for ServiceStatus {
    fn from(document: Document) -> Self {
        Self {
            run: document.run,
            stale_after: document.stale_after,
            declared: document.declared,
            names: document.names,
            notes: document.notes,
        }
    }
}

/// The text form of a `status` report's own members: whether the
/// repository is registered, then one line for each service, one per name
/// and one per note. Other reports carry neither and write nothing here.
pub(crate) fn write_text(report: &Report, out: &mut String) {
    if let Some(registered) = report.registered {
        let _ = writeln!(out, "Registered: {}", if registered { "yes" } else { "no" });
    }
    if let Some(services) = &report.services {
        services.write_text(out);
    }
}

impl Services {
    fn write_text(&self, out: &mut String) {
        let Some(pages) = &self.pages else {
            return;
        };
        let Some(pages) = pages else {
            out.push_str("WeForge Pages: holds nothing for this repository\n");
            return;
        };
        let _ = writeln!(
            out,
            "WeForge Pages: {}, as of {}",
            if pages.declared {
                "declared"
            } else {
                "not declared"
            },
            status_api::rfc3339::format(&pages.run)
        );
        for name in &pages.names {
            let mut line = format!(
                "  {} ({}): {}",
                name.name,
                kind(name.kind),
                state(name.state)
            );
            if let Some(tip) = &name.tip {
                let _ = write!(line, " at {}", tip.get(..7).unwrap_or(tip));
            }
            if let Some(reason) = &name.reason {
                let _ = write!(line, ": {reason}");
            }
            let _ = writeln!(out, "{}", sanitize(&line));
        }
        for note in &pages.notes {
            let _ = writeln!(out, "  note: {}", sanitize(note));
        }
    }
}

fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Derived => "derived",
        Kind::Label => "label",
        Kind::Domain => "domain",
    }
}

fn state(state: State) -> &'static str {
    match state {
        State::Serving => "serving",
        State::Pending => "pending",
        State::Skipped => "skipped",
        State::Kept => "kept",
        State::Failed => "failed",
    }
}

/// Run `weforge status` for one repository.
///
/// # Errors
///
/// `invalid-input` for a malformed `RID`, timeout or configuration;
/// `not-git` with neither `RID` nor a checkout; the registry reads' errors as
/// `remove` meets them (`incompatible-seed`, `public-unavailable`,
/// `tool-verification-failed`, `tool-failed` at the deadline, `interrupted`);
/// for a status document, `public-unavailable` when the seed or the service
/// answers outside its contract and `tool-failed` at the deadline.
pub fn run(request: &StatusRequest, env: &mut Environment) -> Result<Report, Error> {
    let timeout = request
        .timeout
        .as_deref()
        .map(registry::config::parse_timeout)
        .transpose()?
        .unwrap_or(registry::config::DEFAULT_TIMEOUT);
    let config = registry::config::effective(
        env.registry.as_ref(),
        env.registry_config_path.as_deref(),
        env.retired_seed_config,
    )?;
    let (rid, path) = if let Some(rid) = request.rid.as_deref() {
        (remove::canonical_rid(rid)?, None)
    } else {
        let (rid, path) = remove::checkout_rid(env, "status")?;
        (rid, Some(path))
    };
    let located = |error: Error| {
        let error = error.with_rid(rid.clone());
        match &path {
            Some(path) => error.with_path(path.clone()),
            None => error,
        }
    };
    let deadline = Instant::now() + timeout;
    let client = Client::new(&config).map_err(located)?;
    let status = flow::lookup(&client, &rid, &env.processes, deadline)
        .map_err(|stop| located(stop.into_error()))?;
    let advertised = client
        .discovered()
        .and_then(|discovery| discovery.services.get(PAGES))
        .and_then(|service| service.status.clone());
    let mut warnings = Vec::new();
    let mut next_steps = registration_steps(&rid, &status);
    let mut services = Services::default();
    match advertised {
        None => warnings.push(format!(
            "The WeForge seed at {} advertises no WeForge Pages status, so this report gives registration alone.",
            config.host()
        )),
        Some(address) => {
            let url = document_url(&address, &rid, config.is_loopback()).map_err(located)?;
            let document = read_pages(&client, &url, &rid, env, deadline).map_err(located)?;
            match &document {
                None => next_steps.push(format!(
                    "WeForge Pages holds nothing for {rid}. To publish a site, commit {PAGES_FILE} with enabled = true beside .weforge/config.toml on the default branch; if you just pushed it, allow WeForge Pages one poll and run weforge status again."
                )),
                Some(pages) => {
                    if OffsetDateTime::now_utc() > pages.stale_after {
                        warnings.push(format!(
                            "WeForge Pages has not polled since {}; what it reports may be out of date.",
                            status_api::rfc3339::format(&pages.run)
                        ));
                    }
                    next_steps.extend(pages_steps(&rid, pages));
                }
            }
            services.pages = Some(document);
        }
    }
    Ok(Report {
        schema_version: 1,
        status: if status.registered {
            "ready"
        } else {
            "not_registered"
        }
        .into(),
        path,
        rid: Some(rid),
        registered: Some(status.registered),
        services: Some(services),
        warnings,
        error: None,
        resume: None,
        next_steps,
        tools: vec![],
        artifact_downloads: None,
        outcome: None,
    })
}

/// What an unregistered repository's delegates can do: wait while the seed
/// verifies an add or deletes its copy, or register it.
fn registration_steps(rid: &str, status: &Status) -> Vec<String> {
    if status.registered {
        Vec::new()
    } else if status.pending.is_some() && status.added_at.is_some() {
        vec![format!(
            "The WeForge seed is verifying the registration of {rid}; run weforge status again in a minute."
        )]
    } else if status.pending.is_some() {
        vec![format!(
            "The WeForge seed is deleting its copy of {rid}; a delegate can register it again with weforge init once it has."
        )]
    } else {
        vec![format!(
            "{rid} is not registered with WeForge. A delegate registers it by running weforge init in a checkout of it."
        )]
    }
}

/// What the publisher can do about each name that is not served and each
/// repository-level note.
fn pages_steps(rid: &str, pages: &ServiceStatus) -> Vec<String> {
    let mut steps = Vec::new();
    if !pages.declared {
        steps.push(format!(
            "{rid} does not turn WeForge Pages on; commit {PAGES_FILE} with enabled = true beside .weforge/config.toml on the default branch to publish its site."
        ));
    }
    for name in &pages.names {
        let reason = name
            .reason
            .as_deref()
            .map(|reason| format!(": {reason}"))
            .unwrap_or_default();
        let step = match (name.state, name.kind) {
            (State::Serving, _) => continue,
            (State::Pending, _) => format!(
                "{} is being updated; run weforge status again after WeForge Pages' next poll.",
                name.name
            ),
            (State::Skipped, Kind::Label) => format!(
                "{} is not served{reason}. Choose another label in {PAGES_FILE}.",
                name.name
            ),
            (State::Skipped, Kind::Domain) => format!(
                "{} is not served{reason}. Check its entry in {PAGES_FILE} and its _git-pages-repository TXT record, which names {rid}.",
                name.name
            ),
            (State::Skipped, Kind::Derived) => format!("{} is not served{reason}.", name.name),
            (State::Kept, _) => format!("{} is kept as it was{reason}.", name.name),
            (State::Failed, _) => format!(
                "{} failed{reason}. WeForge Pages tries again on its next poll.",
                name.name
            ),
        };
        steps.push(step);
    }
    steps.extend(
        pages
            .notes
            .iter()
            .map(|note| format!("WeForge Pages: {note}.")),
    );
    steps
}

/// The repository's document under the advertised status address. The
/// address must be an `https://` URL ending in `/`, or, for a loopback
/// registry, `http://127.0.0.1`, with no credentials, query or fragment.
fn document_url(address: &str, rid: &str, loopback: bool) -> Result<String, Error> {
    let parsed = reqwest::Url::parse(address).ok();
    let usable = parsed.as_ref().is_some_and(|url| {
        let scheme = match url.scheme() {
            "https" => true,
            "http" => loopback && url.host_str() == Some("127.0.0.1"),
            _ => false,
        };
        scheme
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path().ends_with('/')
            && address.ends_with('/')
    });
    if let Some(url) = parsed.filter(|_| usable) {
        // The parsed form is normalised and holds no control character.
        Ok(format!("{}{}", url.as_str(), Document::file_name(rid)))
    } else {
        Err(Error::new(
            ErrorCode::PublicUnavailable,
            format!(
                "The WeForge seed advertises WeForge Pages' status at {}, which is not an https:// address ending in /.",
                sanitize(address)
            ),
        ))
    }
}

/// Pages' document for `rid` at `url`: `None` for `404`.
fn read_pages(
    client: &Client,
    url: &str,
    rid: &str,
    env: &Environment,
    deadline: Instant,
) -> Result<Option<ServiceStatus>, Error> {
    let answer = flow::service_document(client, url, &env.processes, deadline, |detail| {
        let mut error = Error::new(
            ErrorCode::ToolFailed,
            format!("WeForge Pages could not report on {rid} before the timeout: {detail}."),
        );
        error.recovery =
            "Run the command again, with a longer --timeout if the connection is slow.".into();
        error
    })?;
    let body = match answer {
        ServiceAnswer::Missing => return Ok(None),
        ServiceAnswer::Unexpected(status) => {
            return Err(outside(url, &format!("it answered HTTP {status}")));
        }
        ServiceAnswer::Document(body) => body,
    };
    if body.len() > MAX_STATUS_BYTES {
        return Err(outside(url, "the document is larger than 1 MiB"));
    }
    let version = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("schema_version")
                .and_then(serde_json::Value::as_u64)
        });
    if let Some(version) = version.filter(|version| *version != u64::from(SCHEMA_VERSION)) {
        let mut error = outside(
            url,
            &format!("its schema_version is {version}, and this weforge reads {SCHEMA_VERSION}"),
        );
        if version > u64::from(SCHEMA_VERSION) {
            error.recovery =
                "This weforge is older than WeForge Pages. Upgrade weforge, then run the command again."
                    .into();
        }
        return Err(error);
    }
    let document: Document = serde_json::from_slice(&body)
        .map_err(|_| outside(url, "it is not a service status document"))?;
    if document.rid != rid {
        return Err(outside(
            url,
            &format!("it reports on {}", sanitize(&document.rid)),
        ));
    }
    Ok(Some(document.into()))
}

/// `WeForge` Pages answered outside the service status contract.
fn outside(url: &str, detail: &str) -> Error {
    let mut error = Error::new(
        ErrorCode::PublicUnavailable,
        format!(
            "WeForge Pages' answer at {url} does not follow the service status contract: {detail}."
        ),
    );
    error.recovery =
        "Run the command again later; if it persists, WeForge Pages needs its operator.".into();
    error
}
