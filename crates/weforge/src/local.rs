//! The local environment `weforge init` needs: the tools, a Radicle
//! identity, a running node and its startup at login, and the artifact
//! daemon. Each run observes and repairs it.

use crate::{
    cli::validate_alias,
    node::{self, NodeAction, NodeState, ServiceAdapter as _},
    platform::Platform,
    process::Processes,
    radicle::{self, ProfileInfo, ProfileState, SignerState},
    report::{ArtifactDownloads, Error, ErrorCode},
    setup::{self, Environment},
    state, toolchain, tools,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PROTECTED_STARTUP: &str = "Automatic startup is registered, but this protected profile requires you to start the node with its passphrase at each login. Supply RAD_PASSPHRASE only to that invocation of weforge node-runner --profile; it is never persisted.";

/// What the run asks of the local environment.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes-or-no choices, each its own flag"
)]
pub struct LocalRequest {
    /// The alias of a new identity; ignored, with a warning, when one exists.
    pub alias: Option<String>,
    /// Protect a new identity's key; ignored, with a warning, when one exists.
    pub protect_key: bool,
    pub no_install: bool,
    pub no_startup: bool,
    pub external_node: bool,
    /// JSON output: never prompt.
    pub json: bool,
}

/// The environment as this run left it.
#[derive(Debug)]
pub struct Local {
    pub tools: BTreeMap<String, PathBuf>,
    pub profile: PathBuf,
    pub did: String,
    pub encrypted: bool,
    /// Whether the key can sign now: unprotected, or unlocked by
    /// `RAD_PASSPHRASE` or an agent.
    pub signer: SignerState,
    pub warnings: Vec<String>,
    pub artifact_downloads: ArtifactDownloads,
}

/// Make sure of the tools, a Radicle identity, a running node and, unless
/// `no_startup` or `external_node`, its startup at login.
///
/// # Errors
///
/// Returns `invalid-input` when a new identity has no alias in automation,
/// `credential-required` when a new protected identity has no passphrase in
/// automation, `startup-unavailable` when the user's service manager cannot
/// start the node, `unlock-required` when the protected node needs its
/// passphrase, and `node-unavailable` when the node does not become healthy.
/// Passes through toolchain, profile and process errors.
pub fn ensure(request: &LocalRequest, env: &mut Environment) -> Result<Local, Error> {
    let mut warnings = Vec::new();
    ensure_with_warnings(request, env, &mut warnings).map_err(|mut error| {
        error.warnings.extend(warnings);
        error
    })
}

fn ensure_with_warnings(
    request: &LocalRequest,
    env: &mut Environment,
    warnings: &mut Vec<String>,
) -> Result<Local, Error> {
    let home = fs::canonicalize(&env.home).map_err(|e| state::io_error(&e))?;
    let path = setup::profile_path(env);
    let existing = radicle::inspect_profile_with(&path, env.passphrase.as_deref(), &env.processes)?;
    let alias = match &existing {
        ProfileState::Ready(_) => {
            if let Some(alias) = &request.alias {
                warnings.push(format!("re-init: ignored --alias={alias}"));
            }
            if request.protect_key {
                warnings.push("re-init: ignored --protect-key".into());
            }
            None
        }
        ProfileState::Absent => Some(new_identity_alias(request, env)?),
    };
    let mut toolchain = toolchain::Toolchain::default();
    let selected = toolchain::ensure(env, &home, !request.no_install, &mut toolchain);
    warnings.extend(toolchain.warnings);
    let selected = selected?;
    tools::configure_execution(&home, &selected, &mut env.processes)?;
    let identity = match existing {
        ProfileState::Ready(info) => info,
        ProfileState::Absent => create_identity(
            &selected,
            &path,
            alias.as_deref().unwrap_or_default(),
            request.protect_key,
            env,
        )?,
    };
    let no_startup = request.no_startup || request.external_node;
    ensure_node(
        &home,
        &selected,
        &identity,
        no_startup,
        request.external_node,
        env,
    )?;
    if identity.encrypted && !no_startup {
        warnings.push(PROTECTED_STARTUP.into());
    }
    let (artifact_downloads, warning) =
        artifact_downloads(&selected, &identity, no_startup, request.external_node, env)?;
    warnings.extend(warning);
    Ok(Local {
        tools: selected,
        profile: identity.path.clone(),
        did: identity.did.clone(),
        encrypted: identity.encrypted,
        signer: identity.signer,
        warnings: std::mem::take(warnings),
        artifact_downloads,
    })
}

/// The alias of the identity this run creates, and its passphrase when
/// `--protect-key` asks for one; asked at a terminal, required in automation.
fn new_identity_alias(request: &LocalRequest, env: &mut Environment) -> Result<String, Error> {
    let prompt = env.interactive && !request.json;
    let alias = match &request.alias {
        Some(alias) => alias.clone(),
        None if prompt => {
            let suggestion = std::env::var("USER")
                .ok()
                .filter(|user| validate_alias(user).is_ok())
                .unwrap_or_default();
            let answer = setup::prompt(env, &format!("Radicle identity alias [{suggestion}]: "))?;
            if answer.is_empty() {
                suggestion
            } else {
                answer
            }
        }
        None => {
            return Err(Error::new(
                ErrorCode::InvalidInput,
                "Creating a Radicle identity without a terminal needs --alias ALIAS.",
            ));
        }
    };
    validate_alias(&alias)?;
    if request.protect_key && env.passphrase.is_none() {
        if !prompt {
            return Err(Error::new(
                ErrorCode::CredentialRequired,
                "--protect-key needs a nonempty RAD_PASSPHRASE when there is no terminal.",
            ));
        }
        env.passphrase = Some(setup::prompt_confirmed_passphrase(env)?);
        env.passphrase_present = true;
    }
    Ok(alias)
}

fn create_identity(
    tools: &BTreeMap<String, PathBuf>,
    path: &Path,
    alias: &str,
    protect: bool,
    env: &Environment,
) -> Result<ProfileInfo, Error> {
    let rad = tools
        .get("rad")
        .ok_or_else(|| state::conflict("The rad command is missing from the selected tools."))?;
    radicle::authenticate_new(
        &env.processes,
        rad,
        path,
        alias,
        protect.then(|| env.passphrase.as_deref().unwrap_or_default()),
    )
}

fn ensure_node(
    home: &Path,
    tools: &BTreeMap<String, PathBuf>,
    identity: &ProfileInfo,
    no_startup: bool,
    external_node: bool,
    env: &Environment,
) -> Result<(), Error> {
    let rad = tools
        .get("rad")
        .ok_or_else(|| state::conflict("The rad command is missing from the selected tools."))?;
    let (profile, did) = (&identity.path, &identity.did);
    let mut observed = node::probe(&env.processes, rad, profile, did)?;
    if !no_startup {
        let executable = std::env::current_exe().map_err(|e| state::io_error(&e))?;
        let platform = setup::detect_host(home, env)?.platform;
        let registration = if platform == Platform::MacOs {
            node::StartupService::launchd(home, &executable, profile)?
        } else {
            node::StartupService::systemd(home, &executable, profile)?
        };
        node::save_runner_tools(home, profile, tools)?;
        let mut services = node::NativeServices {
            processes: &env.processes,
        };
        if !services.available(platform)? {
            return Err(Error::new(
                ErrorCode::StartupUnavailable,
                "The user service manager is unavailable. Enable it and run weforge init again, or run it with --no-startup or --external-node.",
            ));
        }
        node::ensure_startup_with(&mut services, platform, &registration, !identity.encrypted)?;
        if !node::startup_ready_with(&mut services, platform, &registration, !identity.encrypted)? {
            return Err(Error::new(
                ErrorCode::StartupUnavailable,
                "The startup supervisor could not be read back after activation.",
            ));
        }
        observed = poll_node(
            &env.processes,
            rad,
            profile,
            did,
            if identity.encrypted {
                SignerState::Locked
            } else {
                identity.signer
            },
        )?;
    }
    let signer = if identity.encrypted && env.passphrase.is_none() {
        SignerState::Locked
    } else {
        identity.signer
    };
    match node::decide_node(observed, signer, external_node)? {
        NodeAction::Reuse => Ok(()),
        NodeAction::WaitForUnlock => Err(Error::new(
            ErrorCode::UnlockRequired,
            "The protected node needs its passphrase. Supply RAD_PASSPHRASE for this invocation and run weforge init again; each login requires you to start the node with the passphrase.",
        )),
        NodeAction::Start => {
            if !no_startup && env.passphrase.is_none() {
                return Err(Error::new(
                    ErrorCode::NodeUnavailable,
                    "The node supervisor is registered, but the Radicle node did not become healthy; inspect the supervisor before starting another process.",
                ));
            }
            if let Some(passphrase) = &env.passphrase {
                let radicle_node = tools.get("radicle-node").ok_or_else(|| {
                    state::conflict("The radicle-node command is missing from the selected tools.")
                })?;
                node::start_protected(&env.processes, radicle_node, rad, profile, did, passphrase)?;
            } else {
                node::start(&env.processes, rad, profile, None)?;
            }
            if node::probe(&env.processes, rad, profile, did)? != NodeState::Healthy {
                return Err(Error::new(
                    ErrorCode::NodeUnavailable,
                    "The Radicle node is not healthy after start.",
                ));
            }
            Ok(())
        }
    }
}

/// Make artifact downloads available where `init` manages the node, and say
/// whether they are. Never fails the run: downloads serve the user, not the
/// project.
fn artifact_downloads(
    tools: &BTreeMap<String, PathBuf>,
    identity: &ProfileInfo,
    no_startup: bool,
    external_node: bool,
    env: &Environment,
) -> Result<(ArtifactDownloads, Option<String>), Error> {
    let profile = &identity.path;
    let protected = identity.encrypted;
    let running = (|| {
        let cli = tools.get("rad-artifact").ok_or_else(|| {
            state::conflict("The rad-artifact command is missing from the selected tools.")
        })?;
        let deadline = Instant::now() + env.artifact_wait;
        if artifact_status_before_deadline(env, cli, profile, deadline)?.unwrap_or(false) {
            return Ok(true);
        }
        if external_node || (protected && env.passphrase.is_none()) {
            return Ok(false);
        }
        // The runner starts the daemon beside the node it starts; `init`
        // starts it only when the runner has not.
        if !no_startup && !protected && wait_for_artifact_daemon(env, cli, profile, deadline)? {
            return Ok(true);
        }
        node::start_artifact_daemon(
            &env.processes,
            tools,
            profile,
            env.passphrase.as_deref(),
            env.artifact_wait,
        )
    })();
    let running = match running {
        Ok(running) => running,
        Err(error) if error.code == ErrorCode::Interrupted => return Err(error),
        Err(_) => false,
    };
    if running {
        return Ok((ArtifactDownloads::Ready, None));
    }
    let log = profile.join("artifacts/node.log");
    let warning = if external_node {
        format!(
            "Artifact downloads need the rad-artifact daemon, which is not running. WeForge does not start daemons with --external-node; start it with rad artifact node start. Its log is {}.",
            log.display()
        )
    } else if protected && env.passphrase.is_none() {
        "Artifact downloads need the rad-artifact daemon, which is not running. This protected profile needs its passphrase: start it with rad artifact node start, supplying RAD_PASSPHRASE only to that command.".into()
    } else {
        format!(
            "Artifact downloads need the rad-artifact daemon, which is not running. Start it with rad artifact node start; its log is {}.",
            log.display()
        )
    };
    Ok((ArtifactDownloads::NotRunning, Some(warning)))
}

pub(crate) fn artifact_status_before_deadline(
    env: &Environment,
    cli: &Path,
    profile: &Path,
    deadline: std::time::Instant,
) -> Result<Option<bool>, Error> {
    env.processes.check_cancelled()?;
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Ok(None);
    }
    let timeout = remaining.min(Duration::from_secs(10));
    let probe_deadline = std::time::Instant::now() + timeout;
    match crate::node::artifact_running_with_timeout(&env.processes, cli, profile, timeout) {
        Ok(running) => Ok(Some(running)),
        Err(error) if error.code == "interrupted" => Err(error),
        Err(_) if std::time::Instant::now() >= deadline => Ok(None),
        Err(_) if std::time::Instant::now() >= probe_deadline => Ok(Some(false)),
        Err(error) => Err(error),
    }
}

pub(crate) fn wait_for_artifact_daemon(
    env: &Environment,
    cli: &Path,
    profile: &Path,
    deadline: std::time::Instant,
) -> Result<bool, Error> {
    loop {
        env.processes.check_cancelled()?;
        match artifact_status_before_deadline(env, cli, profile, deadline)? {
            Some(true) => return Ok(true),
            Some(false) => {}
            None => return Ok(false),
        }
        std::thread::sleep(
            Duration::from_millis(250)
                .min(deadline.saturating_duration_since(std::time::Instant::now())),
        );
    }
}

pub(crate) fn poll_node(
    processes: &Processes,
    rad: &Path,
    profile: &Path,
    did: &str,
    signer: SignerState,
) -> Result<crate::node::NodeState, Error> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let state = crate::node::probe(processes, rad, profile, did)?;
        if state != crate::node::NodeState::Stopped || signer == SignerState::Locked {
            return Ok(state);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(state);
        }
        std::thread::sleep(
            std::time::Duration::from_millis(50).min(deadline.saturating_duration_since(now)),
        );
    }
}
