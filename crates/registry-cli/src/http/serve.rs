//! `registry serve`: serve the registry's HTTP interface on a loopback
//! address behind the host's TLS proxy.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::Arc;

use serde_json::json;
use tokio::signal::unix::{Signal, SignalKind, signal};
use weforge_registry::{ExplorerUrl, Host, Registry};

use crate::http::api::{self, Config, Limits, Stderr};

/// `serve`'s options, with the program's `--ledger` and `--rad-home`.
pub struct Options {
    pub listen: SocketAddr,
    pub ledger: PathBuf,
    pub rad_home: PathBuf,
    pub public_host: String,
    pub explorer_url: Option<String>,
}

fn config(options: Options) -> Result<(SocketAddr, Config), String> {
    let public_host = Host::from_str(&options.public_host).map_err(|error| error.to_string())?;
    if public_host.as_str() != public_host.as_str().to_ascii_lowercase() {
        return Err("public host must be lowercase, because it is signed byte for byte".to_owned());
    }
    let explorer_url = options
        .explorer_url
        .as_deref()
        .map(ExplorerUrl::from_str)
        .transpose()
        .map_err(|error| error.to_string())?;
    Registry::open_existing(&options.ledger).map_err(|error| error.to_string())?;
    if !options.rad_home.is_dir() {
        return Err(format!(
            "Radicle home is not a directory: {}",
            options.rad_home.display()
        ));
    }
    Ok((
        options.listen,
        Config {
            ledger: options.ledger,
            rad_home: options.rad_home,
            public_host,
            explorer_url,
        },
    ))
}

fn failed(error: &str) -> i32 {
    eprintln!("{}", json!({"event": "registry-failed", "error": error}));
    1
}

/// Resolve on SIGTERM or SIGINT, through handlers registered before the
/// service reports that it listens.
async fn shutdown(mut interrupt: Signal, mut terminate: Signal) {
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
}

async fn run(listen: SocketAddr, config: Config) -> i32 {
    let listener = match tokio::net::TcpListener::bind(listen).await {
        Ok(listener) => listener,
        Err(error) => return failed(&format!("cannot listen on {listen}: {error}")),
    };
    let signals = signal(SignalKind::interrupt())
        .and_then(|interrupt| Ok((interrupt, signal(SignalKind::terminate())?)));
    let (interrupt, terminate) = match signals {
        Ok(signals) => signals,
        Err(error) => return failed(&format!("cannot handle signals: {error}")),
    };
    match listener.local_addr() {
        Ok(address) => eprintln!(
            "{}",
            json!({"event": "registry-listening", "address": address.to_string()})
        ),
        Err(error) => return failed(&format!("cannot read the listening address: {error}")),
    }
    let app = api::router(config, Limits::default(), Arc::new(Stderr));
    match axum::serve(listener, app)
        .with_graceful_shutdown(shutdown(interrupt, terminate))
        .await
    {
        Ok(()) => 0,
        Err(error) => failed(&format!("server failed: {error}")),
    }
}

/// Serve until SIGTERM or SIGINT and return the exit status: 0 after a
/// signal, and 1 after any failure, which writes one `registry-failed` line.
#[must_use]
pub fn serve(options: Options) -> i32 {
    let (listen, config) = match config(options) {
        Ok(values) => values,
        Err(error) => return failed(&error),
    };
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(run(listen, config)),
        Err(error) => failed(&format!("cannot start the runtime: {error}")),
    }
}
