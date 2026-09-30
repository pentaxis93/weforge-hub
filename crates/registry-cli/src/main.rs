use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::error::{ContextKind, ContextValue};
use clap::{CommandFactory as _, Parser, Subcommand};
use registry::{
    Action, Added, DeregistrationCause, Error, ErrorCode, Imported, NativePolicy, NativeScope,
    Outcome, ReconcileReport, Registration, Registry, Removed, ResultKind, Status, StatusQuery,
    Target, Timeout, Verification, WorkOptions,
};
use registry_cli::audit::{Request, Via};
use registry_cli::http::serve;
use seed_radicle::{CancellationToken, Nid, Profile, Rid};
use serde::Serialize;

#[derive(Parser)]
#[command(
    name = "registry",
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
        target: Option<PathBuf>,
        #[arg(long)]
        public_host: Option<String>,
        #[arg(long)]
        explorer_url: Option<String>,
    },
    Reconcile {
        #[arg(long, default_value_t = Timeout::DEFAULT.as_secs())]
        timeout: u64,
    },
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
    status: Option<StatusJson>,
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

fn json(value: &impl Serialize) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}

/// An add's `registered` and `added` members.
fn added_members(added: Added) -> (bool, bool) {
    match added {
        Added::Requested => (false, true),
        Added::AlreadyPending => (false, false),
        Added::AlreadyRegistered => (true, false),
    }
}

/// A remove's `registered` and `removed` members.
fn removed_members(removed: Removed) -> (bool, bool) {
    match removed {
        Removed::Deregistering => (false, true),
        Removed::NotRegistered => (false, false),
    }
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

fn parse_rid(value: &str) -> Result<Rid, Error> {
    registry::parse_rid(value)
}

fn parse_nid(value: &str) -> Result<Nid, Error> {
    registry::parse_nid(value)
        .map_err(|_| Error::InvalidNid(format!("invalid signer node identifier: '{value}'")))
}

fn open_profile(home: &Path, rad: &Path) -> Result<Profile, Error> {
    Profile::open(home, rad)
        .map_err(|error| Error::OperationFailed(format!("cannot open Radicle profile: {error}")))
}

/// Read at most one byte past the document limit, so that an endless file
/// such as `/dev/zero` or a FIFO is refused as oversized.
fn load_target(path: &Path) -> Result<Target, Error> {
    let limit = u64::try_from(Target::MAX_BYTES + 1).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit).read_to_end(&mut bytes))
        .map_err(|error| {
            Error::InvalidTarget(format!("cannot read target {}: {error}", path.display()))
        })?;
    Target::from_json(&bytes)
}

/// Return a token that SIGINT cancels directly from its handler, and the flag
/// behind it, so that `work` can let SIGTERM set it too.
fn install_interrupt() -> Result<(CancellationToken, Arc<AtomicBool>), Error> {
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted)).map_err(
        |error| Error::OperationFailed(format!("cannot install SIGINT handler: {error}")),
    )?;
    Ok((
        CancellationToken::from_flag(Arc::clone(&interrupted)),
        interrupted,
    ))
}

/// Let SIGTERM cancel `work` as SIGINT does, so systemd stops it cleanly.
/// Every other command keeps SIGTERM's default disposition.
fn register_terminate(flag: &Arc<AtomicBool>) -> Result<(), Error> {
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(flag))
        .map(|_| ())
        .map_err(|error| Error::OperationFailed(format!("cannot install SIGTERM handler: {error}")))
}

/// How often `work` looks again for a reconcile lock held by another process.
const LOCK_RETRY: Duration = Duration::from_millis(200);

fn work_command(
    ledger: &Path,
    home: &Path,
    rad: &Path,
    timeout: u64,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let timeout = Timeout::from_secs(timeout)?;
    // Like the registry, the worker never creates a ledger: a mistyped path
    // is refused before the lock file is created beside it.
    Registry::open_existing(ledger)?;
    let registry = loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        if let Some(registry) = Registry::open_for_reconcile(ledger)? {
            break registry;
        }
        std::thread::sleep(LOCK_RETRY);
    };
    let profile = open_profile(home, rad)?;
    registry.work(&profile, WorkOptions::new(timeout), cancel, |outcome| {
        println!("{}", json(&outcome_json(outcome)).unwrap_or_default());
    })
}

struct Output {
    stdout: String,
    stderr: Option<String>,
    code: i32,
}

fn exit_for(error: &Error) -> i32 {
    match error.code() {
        ErrorCode::Interrupted => 130,
        ErrorCode::InvalidOption
        | ErrorCode::InvalidInput
        | ErrorCode::InvalidJson
        | ErrorCode::InvalidSchema
        | ErrorCode::InvalidRid
        | ErrorCode::InvalidNid
        | ErrorCode::InvalidTarget
        | ErrorCode::InvalidHost => 2,
        _ => 1,
    }
}

fn finish<T: Serialize>(envelope: &T, error: Option<&Error>, stderr: Option<String>) -> Output {
    Output {
        stdout: json(envelope).unwrap_or_default(),
        stderr,
        code: error.map_or(0, exit_for),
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
    }
    .line()
}

#[allow(clippy::too_many_lines)]
fn execute(cli: Cli, cancel: &CancellationToken, flag: &Arc<AtomicBool>) -> Output {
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
            target,
            public_host,
            explorer_url,
        } => {
            let result = parse_rid(&rid).and_then(|parsed_rid| {
                let host = public_host
                    .as_deref()
                    .map(registry::Host::from_str)
                    .transpose()?;
                let explorer = explorer_url
                    .as_deref()
                    .map(registry::ExplorerUrl::from_str)
                    .transpose()?;
                if explorer.is_some() && host.is_none() {
                    return Err(Error::InvalidOption(
                        "--explorer-url requires --public-host".to_owned(),
                    ));
                }
                let public_url = host.map(|host| registry::PublicUrl::new(host, explorer));
                let query = match target.as_deref().map(load_target).transpose()? {
                    Some(target) => StatusQuery::with_target(parsed_rid, target)?,
                    None => StatusQuery::of(parsed_rid),
                };
                let registry = Registry::open_existing(&cli.ledger)?;
                let profile = open_profile(&cli.rad_home, &cli.rad)?;
                registry.status(&query, &profile, public_url.as_ref(), cancel)
            });
            match result {
                Ok(status) => finish(
                    &StatusEnvelope {
                        command: "status",
                        ok: true,
                        rid: Some(rid),
                        status: Some(status_json(status)),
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
        Command::Work { timeout } => {
            let result = register_terminate(flag)
                .and_then(|()| work_command(&cli.ledger, &cli.rad_home, &cli.rad, timeout, cancel));
            match result {
                Ok(()) => Output {
                    stdout: String::new(),
                    stderr: None,
                    code: 0,
                },
                Err(error) => {
                    let envelope = reconcile_envelope("work", Err(error.clone()));
                    finish(&envelope, Some(&error), None)
                }
            }
        }
        Command::Serve {
            listen,
            public_host,
            explorer_url,
        } => Output {
            stdout: String::new(),
            stderr: None,
            code: serve::serve(serve::Options {
                listen,
                ledger: cli.ledger,
                rad_home: cli.rad_home,
                public_host,
                explorer_url,
            }),
        },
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
                totals: registry::Totals::default(),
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
        Ok((registry, parsed_rid, added))
    });
    match result {
        Ok((registry, parsed_rid, added)) => {
            let (registered, added) = added_members(added);
            let mut envelope = AddEnvelope {
                command: "add",
                ok: true,
                rid: Some(rid.to_owned()),
                registered,
                added,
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
            let code = envelope.error.as_ref().map_or(0, |error| {
                if error.code == ErrorCode::Interrupted {
                    130
                } else {
                    1
                }
            });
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
                code,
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
        Ok((registry, profile, removed))
    });
    match result {
        Ok((registry, profile, removed)) => {
            let (registered, removed) = removed_members(removed);
            let mut envelope = RemoveEnvelope {
                command: "remove",
                ok: true,
                rid: Some(rid.to_owned()),
                registered,
                removed,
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
            let code = envelope.error.as_ref().map_or(0, |error| {
                if error.code == ErrorCode::Interrupted {
                    130
                } else {
                    1
                }
            });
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
                code,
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
        code: 2,
    }
}

fn main() {
    let arguments = std::env::args().collect::<Vec<_>>();
    let output = match install_interrupt() {
        Ok((cancel, flag)) => match Cli::try_parse_from(&arguments) {
            Ok(cli) => execute(cli, &cancel, &flag),
            Err(error) if error.kind() == clap::error::ErrorKind::DisplayHelp => error.exit(),
            Err(error) if detected_command(&arguments[1..]) == "serve" => error.exit(),
            Err(error) => parse_failure(
                &arguments[1..],
                parser_error_message(&arguments[1..], &error),
            ),
        },
        Err(error) => {
            let envelope = reconcile_envelope("reconcile", Err(error.clone()));
            finish(&envelope, Some(&error), None)
        }
    };
    if !output.stdout.is_empty() {
        println!("{}", output.stdout);
    }
    if let Some(stderr) = output.stderr {
        eprintln!("{stderr}");
    }
    std::process::exit(output.code);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use registry::{Error, Timestamp};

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
            (&["--ledger=add", "status"], "status"),
            (&["status", "RID", "--target", "add"], "status"),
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
    fn add_and_remove_outcomes_keep_their_json_members() {
        assert_eq!(added_members(Added::Requested), (false, true));
        assert_eq!(added_members(Added::AlreadyPending), (false, false));
        assert_eq!(added_members(Added::AlreadyRegistered), (true, false));
        assert_eq!(removed_members(Removed::Deregistering), (false, true));
        assert_eq!(removed_members(Removed::NotRegistered), (false, false));
    }

    #[test]
    fn every_registration_state_keeps_its_status_members() {
        let nid = Nid::from_str("z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t").unwrap();
        let added = "2020-01-02T03:04:05Z";
        let requested = "2020-01-03T00:00:00Z";
        let at = |value: &str| value.parse::<Timestamp>().unwrap();
        let cases = [
            (
                Registration::Unregistered,
                "\"registered\":false,\"added_at\":null,\"pending\":null".to_owned(),
            ),
            (
                Registration::Pending {
                    requested_by: nid,
                    requested_at: at(requested),
                    added_at: at(added),
                },
                format!(
                    "\"registered\":false,\"added_at\":\"{added}\",\"pending\":{{\"requested_at\":\"{requested}\",\"unverified\":true}}"
                ),
            ),
            (
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: None,
                },
                format!("\"registered\":true,\"added_at\":\"{added}\",\"pending\":null"),
            ),
            (
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: Some(at(requested)),
                },
                format!(
                    "\"registered\":true,\"added_at\":\"{added}\",\"pending\":{{\"requested_at\":\"{requested}\",\"unverified\":false}}"
                ),
            ),
            (
                Registration::Deregistering {
                    requested_at: at(requested),
                    cause: DeregistrationCause::Removed,
                },
                format!(
                    "\"registered\":false,\"added_at\":null,\"pending\":{{\"requested_at\":\"{requested}\",\"unverified\":false}}"
                ),
            ),
            (
                Registration::Deregistering {
                    requested_at: at(requested),
                    cause: DeregistrationCause::Rejected,
                },
                format!(
                    "\"registered\":false,\"added_at\":null,\"pending\":{{\"requested_at\":\"{requested}\",\"unverified\":true}}"
                ),
            ),
        ];
        for (registration, members) in cases {
            let status = status_json(Status {
                registration,
                seeding: None,
                delegates: Vec::new(),
                target: None,
                url: None,
            });
            assert_eq!(
                json(&status).unwrap(),
                format!(
                    "{{{members},\"seeding\":null,\"delegates\":[],\"target\":null,\"url\":null}}"
                )
            );
        }
    }

    #[test]
    fn status_and_outcome_nested_shapes_are_exact() {
        let rid = Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").unwrap();
        let status = status_json(Status {
            registration: Registration::Registered {
                added_at: "2020-01-02T03:04:05Z".parse().unwrap(),
                restore_requested_at: None,
            },
            seeding: None,
            delegates: Vec::new(),
            target: None,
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
                "{{\"command\":\"status\",\"ok\":true,\"rid\":\"{rid}\",\"status\":{{\"registered\":true,\"added_at\":\"2020-01-02T03:04:05Z\",\"pending\":null,\"seeding\":null,\"delegates\":[],\"target\":null,\"url\":null}},\"error\":null}}"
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
                totals: registry::Totals {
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
        assert_eq!(exit_for(&Error::InvalidOption("bad option".to_owned())), 2);
        assert_eq!(exit_for(&Error::Interrupted("signal".to_owned())), 130);
        assert_eq!(exit_for(&Error::LedgerFailed("disk".to_owned())), 1);
        assert_eq!(exit_for(&Error::NotDelegate("denied".to_owned())), 1);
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
            totals: registry::Totals::default(),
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
