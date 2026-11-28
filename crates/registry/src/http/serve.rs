//! `registry serve`: serve the registry's HTTP interface on a loopback
//! address behind the host's TLS proxy.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::Arc;

use conventions::{Exit, Stop, output};
use registry_core::{ErrorCode, ExplorerUrl, Host, Registry};
use serde::Serialize;
use serde_json::json;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::http::api::{self, Config, Limits, StatusUrl, Stderr};

/// `serve`'s options, with the program's `--ledger` and `--rad-home`.
pub struct Options {
    pub listen: SocketAddr,
    pub ledger: PathBuf,
    pub rad_home: PathBuf,
    pub public_host: String,
    pub explorer_url: Option<String>,
    pub pages_status_url: Option<String>,
    pub releases_status_url: Option<String>,
}

/// `url`, given to `--<service>-status-url`, as a status address; a refusal
/// names the service.
fn status_url(service: &str, url: Option<&str>) -> Result<Option<StatusUrl>, String> {
    url.map(StatusUrl::from_str)
        .transpose()
        .map_err(|error| format!("{service} {error}"))
}

fn config(options: Options) -> Result<(SocketAddr, Config), String> {
    let public_host = Host::from_str(&options.public_host).map_err(|error| error.to_string())?;
    let explorer_url = options
        .explorer_url
        .as_deref()
        .map(ExplorerUrl::from_str)
        .transpose()
        .map_err(|error| error.to_string())?;
    let pages_status_url = status_url("pages", options.pages_status_url.as_deref())?;
    let releases_status_url = status_url("releases", options.releases_status_url.as_deref())?;
    // A ledger awaiting migration is the one error the service starts through:
    // add, remove, status and the service endpoint answer 503 migration-pending
    // until the operator migrates it.
    match Registry::open_existing(&options.ledger) {
        Ok(_) => {}
        Err(error) if error.code() == ErrorCode::MigrationPending => {}
        Err(error) => return Err(error.to_string()),
    }
    let config = Config {
        ledger: options.ledger,
        rad_home: options.rad_home,
        public_host,
        explorer_url,
        pages_status_url,
        releases_status_url,
    };
    api::open_profile(&config)
        .map_err(|error| error.to_string())?
        .require_home()
        .map_err(|error| error.to_string())?;
    Ok((options.listen, config))
}

fn failed(error: &str) -> Exit {
    let _ = output::event(&json!({"event": "registry-failed", "error": error}));
    Exit::Failed
}

/// Resolve on SIGTERM or SIGINT, or at once when `startup` saw either
/// before the runtime's own handling existed.
async fn shutdown(startup: Stop, mut interrupt: Signal, mut terminate: Signal) {
    if startup.is_requested() {
        return;
    }
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
}

/// The event a service writes once it listens: where, and the build it runs.
#[derive(Serialize)]
struct Listening {
    event: &'static str,
    address: String,
    version: &'static str,
    commit: Option<String>,
}

/// Serve until a signal asks the service to stop. From here the runtime
/// owns the shutdown; `startup` holds a stop requested before it could.
async fn run(options: Options, startup: Stop) -> Exit {
    let signals = signal(SignalKind::interrupt())
        .and_then(|interrupt| Ok((interrupt, signal(SignalKind::terminate())?)));
    let (interrupt, terminate) = match signals {
        Ok(signals) => signals,
        Err(error) => return failed(&format!("cannot handle signals: {error}")),
    };
    let (listen, config) = match config(options) {
        Ok(values) => values,
        Err(error) => return failed(&error),
    };
    let listener = match tokio::net::TcpListener::bind(listen).await {
        Ok(listener) => listener,
        Err(error) => return failed(&format!("cannot listen on {listen}: {error}")),
    };
    match listener.local_addr() {
        Ok(address) => {
            let version = conventions::version!();
            let _ = output::event(&Listening {
                event: "registry-listening",
                address: address.to_string(),
                version: version.version(),
                commit: version.commit(),
            });
        }
        Err(error) => return failed(&format!("cannot read the listening address: {error}")),
    }
    let app = api::router(config, Limits::default(), Arc::new(Stderr));
    match axum::serve(listener, app)
        .with_graceful_shutdown(shutdown(startup, interrupt, terminate))
        .await
    {
        Ok(()) => Exit::Done,
        Err(error) => failed(&format!("server failed: {error}")),
    }
}

/// Serve until SIGTERM or SIGINT and return the exit: done after a signal,
/// and failed after any failure, which writes one `registry-failed` line.
#[must_use]
pub fn serve(options: Options) -> Exit {
    // The stop is observed before anything can fail, the runtime's
    // construction included, so that a signal which follows a failure does
    // not end the service before it has reported the failure.
    let startup = match Stop::observe() {
        Ok(stop) => stop,
        Err(error) => return failed(&format!("cannot handle signals: {error}")),
    };
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(run(options, startup)),
        Err(error) => failed(&format!("cannot start the runtime: {error}")),
    }
}
