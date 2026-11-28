use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::time::Duration;

use clap::error::{ContextKind, ContextValue};
use clap::{CommandFactory as _, Parser, Subcommand};
use conventions::{Ending, Exit, Stop, output};
use registry::audit::{Request, Via};
use registry::http::serve;
use registry::translate::{self, StatusParts};
use registry_core::{
    Action, Entitled, Error, ErrorCode, Imported, NodeDid, Outcome, ReconcileReport, Registry,
    ResultKind, Revoked, Service, Status, Timeout, WorkOptions,
};
use seed_radicle::{CancellationToken, Nid, Profile, Rid};
use serde::Serialize;

#[derive(Parser)]
#[command(
    name = "registry",
    version = conventions::version!().to_string(),
    about = "Record which repositories belong to WeForge, have the seed carry out the result, and serve the registry.",
    disable_help_subcommand = true
)]
struct Cli {
    #[arg(long)]
    ledger: PathBuf,
    #[arg(long)]
    rad_home: PathBuf,
    #[arg(long, default_value = "rad")]
    rad: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Add {
        rid: String,
        #[arg(long)]
        signer: String,
        #[arg(long)]
        no_reconcile: bool,
    },
    Remove {
        rid: String,
        #[arg(long)]
        signer: String,
        #[arg(long)]
        no_reconcile: bool,
    },
    Status {
        rid: String,
        #[arg(long)]
        public_host: Option<String>,
        #[arg(long)]
        explorer_url: Option<String>,
    },
    Reconcile {
        #[arg(long, default_value_t = Timeout::DEFAULT.as_secs())]
        timeout: u64,
    },
    Entitle {
        rid: String,
        service: String,
    },
    Revoke {
        rid: String,
        service: String,
    },
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    Migrate,
    Import,
    Restore {
        #[arg(long, default_value_t = Timeout::DEFAULT.as_secs())]
        timeout: u64,
    },
    Work {
        #[arg(long, default_value_t = Timeout::DEFAULT.as_secs())]
        timeout: u64,
    },
    Serve {
        #[arg(long)]
        listen: SocketAddr,
        #[arg(long)]
        public_host: String,
        #[arg(long)]
        explorer_url: Option<String>,
        #[arg(long)]
        pages_status_url: Option<String>,
        #[arg(long)]
        releases_status_url: Option<String>,
    },
}

#[derive(Subcommand)]
enum ServiceCommand {
    Set {
        service: String,
        #[arg(long)]
        node: String,
    },
}

#[derive(Clone, Serialize)]
struct ErrorJson {
    code: ErrorCode,
    message: String,
    retryable: bool,
}

impl From<&Error> for ErrorJson {
    fn from(error: &Error) -> Self {
        Self {
            code: error.code(),
            message: error.to_string(),
            retryable: error.retryable(),
        }
    }
}

#[derive(Serialize)]
struct AddEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    registered: bool,
    added: bool,
    reconcile: Option<ReconcileEnvelope>,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct RemoveEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    registered: bool,
    removed: bool,
    reconcile: Option<ReconcileEnvelope>,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct StatusEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    status: Option<EnvelopeStatus>,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct ReconcileEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    busy: bool,
    outcomes: Vec<OutcomeJson>,
    totals: TotalsJson,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct ImportEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    imported: Vec<String>,
    skipped: Vec<String>,
    pending: Vec<String>,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct EntitleEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    service: Option<String>,
    entitled: bool,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct RevokeEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    service: Option<String>,
    revoked: bool,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct ServiceSetEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    service: Option<String>,
    node: Option<String>,
    set: bool,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct MigrateEnvelope {
    command: &'static str,
    ok: bool,
    rid: Option<String>,
    version: Option<i64>,
    migrated: bool,
    error: Option<ErrorJson>,
}

#[derive(Serialize)]
struct OutcomeJson {
    rid: String,
    action: &'static str,
    result: &'static str,
    error: Option<ErrorJson>,
}

#[derive(Serialize, Default)]
struct TotalsJson {
    selected: usize,
    completed: usize,
    pending: usize,
    rejected: usize,
}

/// The status envelope's `status`: the members the HTTP reply has, from the
/// same translation, and a URL only with `--public-host`.
#[derive(Serialize)]
struct EnvelopeStatus {
    #[serde(flatten)]
    parts: StatusParts,
    url: Option<String>,
}

impl From<Status> for EnvelopeStatus {
    fn from(status: Status) -> Self {
        Self {
            url: status.url.clone(),
            parts: StatusParts::from(status),
        }
    }
}

fn json(value: &impl Serialize) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}

fn add_failure(rid: Option<&str>, error: &Error) -> AddEnvelope {
    AddEnvelope {
        command: "add",
        ok: false,
        rid: rid.map(str::to_owned),
        registered: false,
        added: false,
        reconcile: None,
        error: Some(error.into()),
    }
}

#[cfg(test)]
fn add_failure_json(rid: Option<&str>, error: &Error) -> Result<String, serde_json::Error> {
    json(&add_failure(rid, error))
}

fn remove_failure(rid: Option<&str>, error: &Error) -> RemoveEnvelope {
    RemoveEnvelope {
        command: "remove",
        ok: false,
        rid: rid.map(str::to_owned),
        registered: false,
        removed: false,
        reconcile: None,
        error: Some(error.into()),
    }
}

fn entitle_failure(rid: Option<&str>, service: Option<&str>, error: &Error) -> EntitleEnvelope {
    EntitleEnvelope {
        command: "entitle",
        ok: false,
        rid: rid.map(str::to_owned),
        service: service.map(str::to_owned),
        entitled: false,
        error: Some(error.into()),
    }
}

fn revoke_failure(rid: Option<&str>, service: Option<&str>, error: &Error) -> RevokeEnvelope {
    RevokeEnvelope {
        command: "revoke",
        ok: false,
        rid: rid.map(str::to_owned),
        service: service.map(str::to_owned),
        revoked: false,
        error: Some(error.into()),
    }
}

fn service_set_failure(
    service: Option<&str>,
    node: Option<&str>,
    error: &Error,
) -> ServiceSetEnvelope {
    ServiceSetEnvelope {
        command: "service-set",
        ok: false,
        rid: None,
        service: service.map(str::to_owned),
        node: node.map(str::to_owned),
        set: false,
        error: Some(error.into()),
    }
}

fn migrate_failure(error: &Error) -> MigrateEnvelope {
    MigrateEnvelope {
        command: "migrate",
        ok: false,
        rid: None,
        version: None,
        migrated: false,
        error: Some(error.into()),
    }
}

fn report_envelope(
    command: &'static str,
    report: &ReconcileReport,
    error: Option<&Error>,
) -> ReconcileEnvelope {
    ReconcileEnvelope {
        command,
        ok: error.is_none(),
        rid: None,
        busy: report.busy,
        outcomes: report.outcomes.iter().map(outcome_json).collect(),
        totals: TotalsJson {
            selected: report.totals.selected,
            completed: report.totals.completed,
            pending: report.totals.pending,
            rejected: report.totals.rejected,
        },
        error: error.map(Into::into),
    }
}

fn reconcile_envelope(
    command: &'static str,
    result: Result<ReconcileReport, Error>,
) -> ReconcileEnvelope {
    match result {
        Ok(report) => report_envelope(command, &report, None),
        Err(Error::Stopped { error, report }) => report_envelope(command, &report, Some(&error)),
        Err(error) => ReconcileEnvelope {
            command,
            ok: false,
            rid: None,
            busy: false,
            outcomes: Vec::new(),
            totals: TotalsJson::default(),
            error: Some((&error).into()),
        },
    }
}

fn outcome_json(outcome: &Outcome) -> OutcomeJson {
    OutcomeJson {
        rid: outcome.rid.to_string(),
        action: match outcome.action {
            Action::Add => "add",
            Action::Restore => "restore",
            Action::Remove => "remove",
        },
        result: match outcome.result {
            ResultKind::Verified => "verified",
            ResultKind::PolicySet => "policy-set",
            ResultKind::Removed => "removed",
            ResultKind::Rejected => "rejected",
            ResultKind::Pending => "pending",
        },
        error: outcome.error.as_ref().map(Into::into),
    }
}

fn parse_rid(value: &str) -> Result<Rid, Error> {
    registry_core::parse_rid(value)
}

fn parse_nid(value: &str) -> Result<Nid, Error> {
    registry_core::parse_nid(value)
        .map_err(|_| Error::InvalidNid(format!("invalid signer node identifier: '{value}'")))
}

fn open_profile(home: &Path, rad: &Path) -> Result<Profile, Error> {
    Profile::open(home, rad)
        .map_err(|error| Error::OperationFailed(format!("cannot open Radicle profile: {error}")))
}

/// How often `work` looks again for a reconcile lock held by another process.
const LOCK_RETRY: Duration = Duration::from_millis(200);

/// Work until `cancel` is cancelled, writing each outcome to stdout. An
/// outcome that cannot be written stops the worker: the write's error is
/// returned in the inner result.
fn work_command(
    ledger: &Path,
    home: &Path,
    rad: &Path,
    timeout: u64,
    cancel: &CancellationToken,
) -> Result<std::io::Result<()>, Error> {
    let timeout = Timeout::from_secs(timeout)?;
    // Like the registry, the worker never creates a ledger: a mistyped path
    // is refused before the lock file is created beside it.
    Registry::open_existing(ledger)?;
    let registry = loop {
        if cancel.is_cancelled() {
            return Ok(Ok(()));
        }
        if let Some(registry) = Registry::open_for_reconcile(ledger)? {
            break registry;
        }
        std::thread::sleep(LOCK_RETRY);
    };
    let profile = open_profile(home, rad)?;
    let mut written = Ok(());
    registry.work(&profile, WorkOptions::new(timeout), cancel, |outcome| {
        if written.is_ok() {
            written = output::result(&outcome_json(outcome));
            if written.is_err() {
                cancel.cancel();
            }
        }
    })?;
    Ok(written)
}

/// Run `work` as a service: SIGINT or SIGTERM is the request to stop, and
/// the exit says whether the worker failed, whatever stopped it.
fn work(ledger: &Path, home: &Path, rad: &Path, timeout: u64) -> Exit {
    let failed = |error: &std::io::Error| {
        let _ = output::event(&serde_json::json!({
            "event": "work-failed",
            "error": format!("cannot write to stdout: {error}"),
        }));
        Exit::Failed
    };
    let result = Stop::observe()
        .map_err(|error| Error::OperationFailed(format!("cannot handle signals: {error}")))
        .and_then(|stop| {
            work_command(
                ledger,
                home,
                rad,
                timeout,
                &CancellationToken::from_stop(stop),
            )
        });
    match result {
        Ok(Ok(())) => Exit::Done,
        Ok(Err(error)) => failed(&error),
        Err(error) => {
            let exit = exit_for(&error);
            let envelope = reconcile_envelope("work", Err(error));
            match output::result(&envelope) {
                Ok(()) => exit,
                Err(error) => failed(&error),
            }
        }
    }
}

/// What a command writes and how it exits unless a signal ends it.
struct Output {
    /// The envelope, without its newline.
    stdout: String,
    /// The audit line, without its newline.
    stderr: Option<String>,
    exit: Exit,
}

fn exit_for(error: &Error) -> Exit {
    match error.code() {
        ErrorCode::InvalidOption
        | ErrorCode::InvalidInput
        | ErrorCode::InvalidJson
        | ErrorCode::InvalidSchema
        | ErrorCode::InvalidRid
        | ErrorCode::InvalidNid
        | ErrorCode::InvalidService
        | ErrorCode::InvalidHost => Exit::Usage,
        _ => Exit::Failed,
    }
}

fn finish<T: Serialize>(envelope: &T, error: Option<&Error>, stderr: Option<String>) -> Output {
    Output {
        stdout: json(envelope).unwrap_or_default(),
        stderr,
        exit: error.map_or(Exit::Done, exit_for),
    }
}

fn journal(
    action: &str,
    rid: Option<&str>,
    signer: Option<&str>,
    ok: bool,
    error_code: Option<ErrorCode>,
) -> String {
    Request {
        via: Via::Cli,
        action,
        rid,
        signer_nid: signer,
        ok,
        error_code: error_code.map(ErrorCode::as_str),
        client: None,
        user_agent: None,
    }
    .line()
}

/// Run a command that completes. `work` and `serve` are services, which
/// `main` runs itself.
#[allow(clippy::too_many_lines)]
fn execute(cli: Cli, cancel: &CancellationToken) -> Output {
    match cli.command {
        Command::Add {
            rid,
            signer,
            no_reconcile,
        } => execute_add(
            &cli.ledger,
            &cli.rad_home,
            &cli.rad,
            &rid,
            &signer,
            no_reconcile,
            cancel,
        ),
        Command::Remove {
            rid,
            signer,
            no_reconcile,
        } => execute_remove(
            &cli.ledger,
            &cli.rad_home,
            &cli.rad,
            &rid,
            &signer,
            no_reconcile,
            cancel,
        ),
        Command::Status {
            rid,
            public_host,
            explorer_url,
        } => {
            let result = parse_rid(&rid).and_then(|parsed_rid| {
                let host = public_host
                    .as_deref()
                    .map(registry_core::Host::from_str)
                    .transpose()?;
                let explorer = explorer_url
                    .as_deref()
                    .map(registry_core::ExplorerUrl::from_str)
                    .transpose()?;
                if explorer.is_some() && host.is_none() {
                    return Err(Error::InvalidOption(
                        "--explorer-url requires --public-host".to_owned(),
                    ));
                }
                let public_url = host.map(|host| registry_core::PublicUrl::new(host, explorer));
                let registry = Registry::open_existing(&cli.ledger)?;
                let profile = open_profile(&cli.rad_home, &cli.rad)?;
                registry.status(&parsed_rid, &profile, public_url.as_ref(), cancel)
            });
            match result {
                Ok(status) => finish(
                    &StatusEnvelope {
                        command: "status",
                        ok: true,
                        rid: Some(rid),
                        status: Some(status.into()),
                        error: None,
                    },
                    None,
                    None,
                ),
                Err(error) => finish(
                    &StatusEnvelope {
                        command: "status",
                        ok: false,
                        rid: Some(rid),
                        status: None,
                        error: Some((&error).into()),
                    },
                    Some(&error),
                    None,
                ),
            }
        }
        Command::Reconcile { timeout } => {
            let result =
                reconcile_command(&cli.ledger, &cli.rad_home, &cli.rad, timeout, cancel, false);
            let error = result.as_ref().err().cloned();
            let envelope = reconcile_envelope("reconcile", result);
            finish(&envelope, error.as_ref(), None)
        }
        Command::Entitle { rid, service } => execute_entitle(&cli.ledger, &rid, &service, cancel),
        Command::Revoke { rid, service } => execute_revoke(&cli.ledger, &rid, &service, cancel),
        Command::Service {
            command: ServiceCommand::Set { service, node },
        } => execute_service_set(&cli.ledger, &service, &node, cancel),
        Command::Migrate => execute_migrate(&cli.ledger, cancel),
        Command::Import => {
            let result = Registry::open_for_import(&cli.ledger).and_then(|registry| {
                let profile = open_profile(&cli.rad_home, &cli.rad)?;
                registry.import(&profile, cancel)
            });
            match result {
                Ok(Imported {
                    imported,
                    skipped,
                    pending,
                }) => finish(
                    &ImportEnvelope {
                        command: "import",
                        ok: true,
                        rid: None,
                        imported: imported.into_iter().map(|rid| rid.to_string()).collect(),
                        skipped: skipped.into_iter().map(|rid| rid.to_string()).collect(),
                        pending: pending.into_iter().map(|rid| rid.to_string()).collect(),
                        error: None,
                    },
                    None,
                    None,
                ),
                Err(error) => finish(
                    &ImportEnvelope {
                        command: "import",
                        ok: false,
                        rid: None,
                        imported: Vec::new(),
                        skipped: Vec::new(),
                        pending: Vec::new(),
                        error: Some((&error).into()),
                    },
                    Some(&error),
                    None,
                ),
            }
        }
        Command::Restore { timeout } => {
            let result =
                reconcile_command(&cli.ledger, &cli.rad_home, &cli.rad, timeout, cancel, true);
            let error = result.as_ref().err().cloned();
            let envelope = reconcile_envelope("restore", result);
            finish(&envelope, error.as_ref(), None)
        }
        Command::Work { .. } | Command::Serve { .. } => {
            let error = Error::OperationFailed("a service is not a command".to_owned());
            let envelope = reconcile_envelope("reconcile", Err(error.clone()));
            finish(&envelope, Some(&error), None)
        }
    }
}

fn execute_entitle(ledger: &Path, rid: &str, service: &str, cancel: &CancellationToken) -> Output {
    let mut parsed_service = None;
    let result = parse_rid(rid).and_then(|parsed_rid| {
        let service_id = Service::from_str(service)?;
        parsed_service = Some(service);
        let registry = Registry::open_existing(ledger)?;
        registry.entitle(&parsed_rid, service_id, cancel)
    });
    match result {
        Ok(result) => finish(
            &EntitleEnvelope {
                command: "entitle",
                ok: true,
                rid: Some(rid.to_owned()),
                service: Some(service.to_owned()),
                entitled: result == Entitled::Granted,
                error: None,
            },
            None,
            None,
        ),
        Err(error) => finish(
            &entitle_failure(Some(rid), parsed_service, &error),
            Some(&error),
            None,
        ),
    }
}

fn execute_revoke(ledger: &Path, rid: &str, service: &str, cancel: &CancellationToken) -> Output {
    let mut parsed_service = None;
    let result = parse_rid(rid).and_then(|parsed_rid| {
        let service_id = Service::from_str(service)?;
        parsed_service = Some(service);
        let registry = Registry::open_existing(ledger)?;
        registry.revoke(&parsed_rid, service_id, cancel)
    });
    match result {
        Ok(result) => finish(
            &RevokeEnvelope {
                command: "revoke",
                ok: true,
                rid: Some(rid.to_owned()),
                service: Some(service.to_owned()),
                revoked: result == Revoked::Revoked,
                error: None,
            },
            None,
            None,
        ),
        Err(error) => finish(
            &revoke_failure(Some(rid), parsed_service, &error),
            Some(&error),
            None,
        ),
    }
}

fn execute_service_set(
    ledger: &Path,
    service: &str,
    node: &str,
    cancel: &CancellationToken,
) -> Output {
    let mut parsed_service = None;
    let mut parsed_node = None;
    let result = Service::from_str(service).and_then(|service_id| {
        parsed_service = Some(service);
        let node_id = NodeDid::from_str(node)?;
        parsed_node = Some(node);
        let registry = Registry::open_existing(ledger)?;
        registry.set_service_node(service_id, &node_id, cancel)
    });
    match result {
        Ok(set) => finish(
            &ServiceSetEnvelope {
                command: "service-set",
                ok: true,
                rid: None,
                service: Some(service.to_owned()),
                node: Some(node.to_owned()),
                set,
                error: None,
            },
            None,
            None,
        ),
        Err(error) => finish(
            &service_set_failure(parsed_service, parsed_node, &error),
            Some(&error),
            None,
        ),
    }
}

fn execute_migrate(ledger: &Path, cancel: &CancellationToken) -> Output {
    let result = Registry::open_for_migrate(ledger).and_then(|registry| registry.migrate(cancel));
    match result {
        Ok(migrated) => finish(
            &MigrateEnvelope {
                command: "migrate",
                ok: true,
                rid: None,
                version: Some(2),
                migrated,
                error: None,
            },
            None,
            None,
        ),
        Err(error) => finish(&migrate_failure(&error), Some(&error), None),
    }
}

fn reconcile_command(
    ledger: &Path,
    home: &Path,
    rad: &Path,
    timeout: u64,
    cancel: &CancellationToken,
    restore: bool,
) -> Result<ReconcileReport, Error> {
    let timeout = Timeout::from_secs(timeout)?;
    let registry = if restore {
        Registry::open(ledger)?
    } else {
        let Some(registry) = Registry::open_for_reconcile(ledger)? else {
            return Ok(ReconcileReport {
                busy: true,
                outcomes: Vec::new(),
                totals: registry_core::Totals::default(),
            });
        };
        registry
    };
    let profile = open_profile(home, rad)?;
    if restore {
        registry.restore(&profile, timeout, cancel)
    } else {
        registry.reconcile(&profile, timeout, cancel)
    }
}

/// Whether a reconcile run verified `rid`'s pending add, completing its
/// registration. A run that stopped still counts the outcomes it produced.
fn completed_registration(result: &Result<ReconcileReport, Error>, rid: &Rid) -> bool {
    let (Ok(report) | Err(Error::Stopped { report, .. })) = result else {
        return false;
    };
    report.outcomes.iter().any(|outcome| {
        outcome.rid == *rid
            && outcome.action == Action::Add
            && outcome.result == ResultKind::Verified
    })
}

fn execute_add(
    ledger: &Path,
    home: &Path,
    rad: &Path,
    rid: &str,
    signer: &str,
    no_reconcile: bool,
    cancel: &CancellationToken,
) -> Output {
    let result = parse_rid(rid).and_then(|parsed_rid| {
        let signer_id = parse_nid(signer)?;
        let registry = Registry::open(ledger)?;
        let added = registry.add(&parsed_rid, &signer_id, cancel)?;
        Ok((
            registry,
            parsed_rid,
            translate::added(parsed_rid, signer_id, added),
        ))
    });
    match result {
        Ok((registry, parsed_rid, reply)) => {
            let mut envelope = AddEnvelope {
                command: "add",
                ok: true,
                rid: Some(rid.to_owned()),
                registered: reply.registered,
                added: reply.added,
                reconcile: None,
                error: None,
            };
            if !no_reconcile {
                let result = open_profile(home, rad)
                    .and_then(|profile| registry.reconcile(&profile, Timeout::DEFAULT, cancel));
                if completed_registration(&result, &parsed_rid) {
                    envelope.registered = true;
                }
                let nested = reconcile_envelope("reconcile", result);
                if !nested.ok {
                    envelope.ok = false;
                    envelope.error.clone_from(&nested.error);
                }
                envelope.reconcile = Some(nested);
            }
            let exit = envelope.error.as_ref().map_or(Exit::Done, |_| Exit::Failed);
            let stderr = Some(journal(
                "add",
                Some(rid),
                Some(signer),
                envelope.ok,
                envelope.error.as_ref().map(|error| error.code),
            ));
            Output {
                stdout: json(&envelope).unwrap_or_default(),
                stderr,
                exit,
            }
        }
        Err(error) => {
            let envelope = add_failure(Some(rid), &error);
            finish(
                &envelope,
                Some(&error),
                Some(journal(
                    "add",
                    Some(rid),
                    Some(signer),
                    false,
                    Some(error.code()),
                )),
            )
        }
    }
}

fn execute_remove(
    ledger: &Path,
    home: &Path,
    rad: &Path,
    rid: &str,
    signer: &str,
    no_reconcile: bool,
    cancel: &CancellationToken,
) -> Output {
    let result = parse_rid(rid).and_then(|parsed_rid| {
        let signer_id = parse_nid(signer)?;
        let registry = Registry::open(ledger)?;
        let profile = open_profile(home, rad)?;
        let removed = registry.remove(&parsed_rid, &signer_id, &profile, cancel)?;
        Ok((
            registry,
            profile,
            translate::removed(parsed_rid, signer_id, removed),
        ))
    });
    match result {
        Ok((registry, profile, reply)) => {
            let mut envelope = RemoveEnvelope {
                command: "remove",
                ok: true,
                rid: Some(rid.to_owned()),
                registered: reply.registered,
                removed: reply.removed,
                reconcile: None,
                error: None,
            };
            if !no_reconcile {
                let nested = reconcile_envelope(
                    "reconcile",
                    registry.reconcile(&profile, Timeout::DEFAULT, cancel),
                );
                if !nested.ok {
                    envelope.ok = false;
                    envelope.error.clone_from(&nested.error);
                }
                envelope.reconcile = Some(nested);
            }
            let exit = envelope.error.as_ref().map_or(Exit::Done, |_| Exit::Failed);
            let stderr = Some(journal(
                "remove",
                Some(rid),
                Some(signer),
                envelope.ok,
                envelope.error.as_ref().map(|error| error.code),
            ));
            Output {
                stdout: json(&envelope).unwrap_or_default(),
                stderr,
                exit,
            }
        }
        Err(error) => {
            let envelope = remove_failure(Some(rid), &error);
            finish(
                &envelope,
                Some(&error),
                Some(journal(
                    "remove",
                    Some(rid),
                    Some(signer),
                    false,
                    Some(error.code()),
                )),
            )
        }
    }
}

/// The command a command line names: the first argument that is a command
/// word and is neither an option nor the value of an option that takes one.
/// Which options take a value comes from the definition that parses them. A
/// command line that names no command is answered as `reconcile`.
fn detected_command(arguments: &[String]) -> String {
    let cli = Cli::command();
    let takes_value = |option: &str| {
        cli.get_arguments().find(|argument| {
            let named = match option.strip_prefix("--") {
                Some(long) => argument.get_long() == Some(long),
                None => argument.get_short().is_some_and(|short| {
                    option.strip_prefix('-') == Some(short.to_string().as_str())
                }),
            };
            named && argument.get_action().takes_values()
        })
    };
    let mut arguments = arguments.iter().peekable();
    while let Some(argument) = arguments.next() {
        if argument.starts_with('-') {
            if let Some(option) = takes_value(argument)
                && arguments.peek().is_some_and(|value| {
                    !value.starts_with('-')
                        || value.as_str() == "-"
                        || option.is_allow_hyphen_values_set()
                })
            {
                arguments.next();
            }
        } else if let Some(command) = cli.find_subcommand(argument) {
            return command.get_name().to_owned();
        }
    }
    "reconcile".to_owned()
}

/// The arguments a parse error reports as required and not given, as the
/// usage line writes them: `--signer <SIGNER>`, `<RID>`.
fn missing_arguments(error: &clap::Error) -> Vec<&str> {
    match error.get(ContextKind::InvalidArg) {
        Some(ContextValue::Strings(arguments)) => arguments.iter().map(String::as_str).collect(),
        Some(ContextValue::String(argument)) => vec![argument.as_str()],
        _ => Vec::new(),
    }
}

fn parser_error_message(arguments: &[String], error: &clap::Error) -> String {
    if error.kind() == clap::error::ErrorKind::MissingRequiredArgument {
        let command = detected_command(arguments);
        if matches!(command.as_str(), "add" | "remove")
            && missing_arguments(error)
                .iter()
                .any(|argument| argument.starts_with("--signer"))
        {
            return "the following arguments are required: --signer".to_owned();
        }
        if command == "status" {
            return "the following arguments are required: rid".to_owned();
        }
    }
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or("invalid command line")
        .strip_prefix("error: ")
        .unwrap_or("invalid command line")
        .to_owned()
}

fn parse_failure(arguments: &[String], message: String) -> Output {
    let error = Error::InvalidOption(message);
    let command = detected_command(arguments);
    let stdout = match command.as_str() {
        "add" => json(&add_failure(None, &error)),
        "remove" => json(&remove_failure(None, &error)),
        "entitle" => json(&entitle_failure(None, None, &error)),
        "revoke" => json(&revoke_failure(None, None, &error)),
        "service" => json(&service_set_failure(None, None, &error)),
        "migrate" => json(&migrate_failure(&error)),
        "status" => json(&StatusEnvelope {
            command: "status",
            ok: false,
            rid: None,
            status: None,
            error: Some((&error).into()),
        }),
        "import" => json(&ImportEnvelope {
            command: "import",
            ok: false,
            rid: None,
            imported: Vec::new(),
            skipped: Vec::new(),
            pending: Vec::new(),
            error: Some((&error).into()),
        }),
        "restore" => json(&reconcile_envelope("restore", Err(error.clone()))),
        "work" => json(&reconcile_envelope("work", Err(error.clone()))),
        _ => json(&reconcile_envelope("reconcile", Err(error.clone()))),
    }
    .unwrap_or_default();
    let stderr = if matches!(command.as_str(), "add" | "remove") {
        Some(journal(&command, None, None, false, Some(error.code())))
    } else {
        None
    };
    Output {
        stdout,
        stderr,
        exit: Exit::Usage,
    }
}

/// Write a command's envelope and audit line. A command whose envelope
/// cannot be written has failed; the audit line is not a result.
fn deliver(output: Output) -> Exit {
    let written = output::stdout(&format!("{}\n", output.stdout));
    if let Some(line) = output.stderr {
        let _ = output::stderr(&format!("{line}\n"));
    }
    output::finish("registry", written, output.exit)
}

fn main() -> Exit {
    let arguments = std::env::args().collect::<Vec<_>>();
    let cli = match Cli::try_parse_from(&arguments) {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            error.exit()
        }
        Err(error) if detected_command(&arguments[1..]) == "serve" => error.exit(),
        Err(error) => {
            return deliver(parse_failure(
                &arguments[1..],
                parser_error_message(&arguments[1..], &error),
            ));
        }
    };
    match cli.command {
        Command::Serve {
            listen,
            public_host,
            explorer_url,
            pages_status_url,
            releases_status_url,
        } => serve::serve(serve::Options {
            listen,
            ledger: cli.ledger,
            rad_home: cli.rad_home,
            public_host,
            explorer_url,
            pages_status_url,
            releases_status_url,
        }),
        Command::Work { timeout } => work(&cli.ledger, &cli.rad_home, &cli.rad, timeout),
        _ => {
            let ending = match Ending::install() {
                Ok(ending) => ending,
                Err(error) => {
                    let error = Error::OperationFailed(format!("cannot handle signals: {error}"));
                    let envelope = reconcile_envelope("reconcile", Err(error.clone()));
                    return deliver(finish(&envelope, Some(&error), None));
                }
            };
            let cancel = CancellationToken::from_stop(ending.stop().clone());
            let exit = deliver(execute(cli, &cancel));
            ending.end(exit)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use registry_core::Error;

    use super::*;

    #[test]
    fn add_failure_has_exact_field_order_and_neutral_values() {
        let json = add_failure_json(
            Some("not-a-rid"),
            &Error::InvalidRid("invalid repository identifier: 'not-a-rid'".to_owned()),
        )
        .unwrap();
        assert_eq!(
            json,
            "{\"command\":\"add\",\"ok\":false,\"rid\":\"not-a-rid\",\"registered\":false,\"added\":false,\"reconcile\":null,\"error\":{\"code\":\"invalid-rid\",\"message\":\"invalid repository identifier: 'not-a-rid'\",\"retryable\":false}}"
        );
    }

    #[test]
    fn missing_signer_uses_the_argparse_message() {
        let arguments = [
            "registry",
            "--ledger",
            "registry.sqlite3",
            "--rad-home",
            "profile",
            "add",
            "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c",
        ];
        let Err(error) = Cli::try_parse_from(arguments) else {
            panic!("missing signer was accepted");
        };
        assert_eq!(
            parser_error_message(
                &arguments[1..]
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                &error,
            ),
            "the following arguments are required: --signer"
        );
    }

    fn strings(arguments: &[&str]) -> Vec<String> {
        arguments.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn the_command_is_the_first_command_word_that_is_not_an_option_value() {
        for (arguments, command) in [
            (
                &["--ledger", "add", "--rad-home", "p", "status"][..],
                "status",
            ),
            (
                &["--ledger", "l", "--rad-home", "remove", "import"],
                "import",
            ),
            (
                &["--rad", "work", "--ledger", "serve", "restore"],
                "restore",
            ),
            (
                &["--ledger", "--rad", "status", "--rad-home", "p", "restore"],
                "restore",
            ),
            (&["service", "set", "ci", "--node", "add"], "service"),
            (&["--ledger", "l", "migrate"], "migrate"),
            (&["--ledger=add", "status"], "status"),
            (&["status", "RID", "--public-host", "add"], "status"),
            (&["--ledger", "l", "add", "remove"], "add"),
            (&["--unknown", "add"], "add"),
            (&["stray", "remove"], "remove"),
            (&["--ledger", "add"], "reconcile"),
            (&["--ledger"], "reconcile"),
            (&["help"], "reconcile"),
            (&[], "reconcile"),
        ] {
            assert_eq!(
                detected_command(&strings(arguments)),
                command,
                "{arguments:?}"
            );
        }
    }

    #[test]
    fn a_signer_given_with_an_equals_sign_is_not_reported_missing() {
        let arguments = [
            "registry",
            "--ledger",
            "registry.sqlite3",
            "--rad-home",
            "profile",
            "add",
            "--signer=z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t",
        ];
        let Err(error) = Cli::try_parse_from(arguments) else {
            panic!("a missing RID was accepted");
        };
        assert_eq!(missing_arguments(&error), ["<RID>"]);
        assert_eq!(
            parser_error_message(&strings(&arguments[1..]), &error),
            "the following required arguments were not provided:"
        );
    }

    #[test]
    fn every_failure_envelope_has_exact_field_order_and_neutral_values() {
        let error = Error::LedgerFailed("ledger unavailable".to_owned());
        assert_eq!(
            json(&entitle_failure(Some("rid"), None, &error)).unwrap(),
            "{\"command\":\"entitle\",\"ok\":false,\"rid\":\"rid\",\"service\":null,\"entitled\":false,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&revoke_failure(Some("rid"), Some("ci"), &error)).unwrap(),
            "{\"command\":\"revoke\",\"ok\":false,\"rid\":\"rid\",\"service\":\"ci\",\"revoked\":false,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&service_set_failure(Some("ci"), None, &error)).unwrap(),
            "{\"command\":\"service-set\",\"ok\":false,\"rid\":null,\"service\":\"ci\",\"node\":null,\"set\":false,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&migrate_failure(&error)).unwrap(),
            "{\"command\":\"migrate\",\"ok\":false,\"rid\":null,\"version\":null,\"migrated\":false,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&remove_failure(Some("rid"), &error)).unwrap(),
            "{\"command\":\"remove\",\"ok\":false,\"rid\":\"rid\",\"registered\":false,\"removed\":false,\"reconcile\":null,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&StatusEnvelope {
                command: "status",
                ok: false,
                rid: Some("rid".to_owned()),
                status: None,
                error: Some((&error).into()),
            })
            .unwrap(),
            "{\"command\":\"status\",\"ok\":false,\"rid\":\"rid\",\"status\":null,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&reconcile_envelope("reconcile", Err(error.clone()))).unwrap(),
            "{\"command\":\"reconcile\",\"ok\":false,\"rid\":null,\"busy\":false,\"outcomes\":[],\"totals\":{\"selected\":0,\"completed\":0,\"pending\":0,\"rejected\":0},\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&reconcile_envelope("restore", Err(error.clone()))).unwrap(),
            "{\"command\":\"restore\",\"ok\":false,\"rid\":null,\"busy\":false,\"outcomes\":[],\"totals\":{\"selected\":0,\"completed\":0,\"pending\":0,\"rejected\":0},\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&ImportEnvelope {
                command: "import",
                ok: false,
                rid: None,
                imported: Vec::new(),
                skipped: Vec::new(),
                pending: Vec::new(),
                error: Some((&error).into()),
            })
            .unwrap(),
            "{\"command\":\"import\",\"ok\":false,\"rid\":null,\"imported\":[],\"skipped\":[],\"pending\":[],\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}"
        );
    }

    #[test]
    fn status_and_outcome_nested_shapes_are_exact() {
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let status = EnvelopeStatus::from(Status {
            registration: registry_core::Registration::Registered {
                added_at: "2020-01-02T03:04:05Z".parse().unwrap(),
                restore_requested_at: None,
            },
            seeding: None,
            delegates: Vec::new(),
            url: None,
        });
        assert_eq!(
            json(&StatusEnvelope {
                command: "status",
                ok: true,
                rid: Some(rid.to_string()),
                status: Some(status),
                error: None,
            })
            .unwrap(),
            format!(
                "{{\"command\":\"status\",\"ok\":true,\"rid\":\"{rid}\",\"status\":{{\"registered\":true,\"added_at\":\"2020-01-02T03:04:05Z\",\"pending\":null,\"seeding\":null,\"delegates\":[],\"url\":null}},\"error\":null}}"
            )
        );
        let envelope = reconcile_envelope(
            "reconcile",
            Ok(ReconcileReport {
                busy: false,
                outcomes: vec![Outcome {
                    rid,
                    action: Action::Add,
                    result: ResultKind::Pending,
                    error: Some(Error::FetchIncomplete("fetch failed".to_owned())),
                }],
                totals: registry_core::Totals {
                    selected: 1,
                    completed: 0,
                    pending: 1,
                    rejected: 0,
                },
            }),
        );
        assert_eq!(
            json(&envelope).unwrap(),
            format!(
                "{{\"command\":\"reconcile\",\"ok\":true,\"rid\":null,\"busy\":false,\"outcomes\":[{{\"rid\":\"{rid}\",\"action\":\"add\",\"result\":\"pending\",\"error\":{{\"code\":\"fetch-incomplete\",\"message\":\"fetch failed\",\"retryable\":true}}}}],\"totals\":{{\"selected\":1,\"completed\":0,\"pending\":1,\"rejected\":0}},\"error\":null}}"
            )
        );
    }

    #[test]
    fn exit_statuses_are_owned_by_the_cli() {
        assert_eq!(
            exit_for(&Error::InvalidService("pages".to_owned())),
            Exit::Usage
        );
        assert_eq!(
            exit_for(&Error::Unregistered("absent".to_owned())),
            Exit::Failed
        );
        assert_eq!(
            exit_for(&Error::MigrationPending("version 1".to_owned())),
            Exit::Failed
        );
        assert_eq!(
            exit_for(&Error::InvalidOption("bad option".to_owned())),
            Exit::Usage
        );
        assert_eq!(
            exit_for(&Error::Interrupted("signal".to_owned())),
            Exit::Failed
        );
        assert_eq!(
            exit_for(&Error::LedgerFailed("disk".to_owned())),
            Exit::Failed
        );
        assert_eq!(
            exit_for(&Error::NotDelegate("denied".to_owned())),
            Exit::Failed
        );
    }

    #[test]
    fn only_a_verified_add_of_the_rid_completes_its_registration() {
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let other = Rid::from_str("rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap();
        let outcome = |rid, action, result| Outcome {
            rid,
            action,
            result,
            error: None,
        };
        let report = |outcomes| ReconcileReport {
            busy: false,
            outcomes,
            totals: registry_core::Totals::default(),
        };
        let verified = report(vec![outcome(rid, Action::Add, ResultKind::Verified)]);

        assert!(completed_registration(&Ok(verified.clone()), &rid));
        assert!(completed_registration(
            &Err(Error::Stopped {
                error: Box::new(Error::StorageFailed("disk".to_owned())),
                report: verified,
            }),
            &rid
        ));
        for outcomes in [
            vec![outcome(other, Action::Add, ResultKind::Verified)],
            vec![outcome(rid, Action::Add, ResultKind::Pending)],
            vec![outcome(rid, Action::Restore, ResultKind::PolicySet)],
            vec![],
        ] {
            assert!(!completed_registration(&Ok(report(outcomes)), &rid));
        }
        assert!(!completed_registration(
            &Err(Error::LedgerFailed("down".to_owned())),
            &rid
        ));
    }

    #[test]
    fn the_example_units_run_registry_against_the_registry_ledger() {
        let ledger = "--ledger /var/lib/weforge-seed/ledger/registry.sqlite3";
        for unit in [
            include_str!("../../../examples/systemd/weforge-seed-worker.service"),
            include_str!("../../../examples/systemd/weforge-seed-registry.service"),
        ] {
            let command = unit
                .lines()
                .find_map(|line| line.strip_prefix("ExecStart="))
                .unwrap();
            let words = command.split_whitespace().collect::<Vec<_>>();
            assert_eq!(words[0], "/usr/local/libexec/weforge-seed/registry");
            assert!(Cli::try_parse_from(&words).is_ok(), "{command}");
            assert!(command.contains(ledger), "{command}");
        }
        let observatory =
            include_str!("../../../examples/systemd/weforge-seed-observatory@.service");
        assert!(observatory.contains(ledger));
        assert!(
            include_str!("../../../examples/systemd/weforge-seed-worker.service")
                .contains("Description=Work through pending WeForge registry changes\n")
        );
    }
}
