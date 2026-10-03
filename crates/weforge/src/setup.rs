use crate::{
    cli::{SetupRequest, validate_alias, validate_name},
    process::Processes,
    radicle::{self, ProfileState, SignerState},
    registry::{self, config::RegistryConfig},
    report::{Error, Report},
    state::{self, Choices, FileIdentity, Locks, MARKER, Origin, POINTER, Setup, Transition},
};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    IntentSaved,
    AdoptionIntentSaved,
    AdoptionPointerWritten,
    DirectoryPrepared,
    DirectoryPublished,
    PublicationSaved,
    GitCreated,
    PointerInstalled,
    MarkerRemoved,
    ScaffoldIntent,
    BeforeScaffoldAppend,
    ScaffoldWritten,
    ScaffoldComplete,
    AttributionIntent,
    AttributionWritten,
    BeforeIndexLock,
    IndexLocked,
    BeforeCommitScratch,
    CommitScratchCreated,
    BeforeIndexRename,
    CommitIntent,
    CommitCreated,
    CommitPrepared,
    RefPublished,
    IndexPublished,
    DocumentRecorded,
    NativeDirectoryPrepared,
    NativeIdentityInitialized,
    ScratchInitialized,
    StorageRenamed,
    RemoteLinked,
    PolicySet,
    SeedConfigIntent,
    SeedConfigComplete,
    SeedConfirmed,
    ReadySaved,
}
pub(crate) type FaultHook = Box<dyn FnMut(Boundary, &Setup) -> Result<(), Error> + Send>;
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes-or-no choices, each its own flag"
)]
pub struct Environment {
    pub cwd: PathBuf,
    pub(crate) home: PathBuf,
    pub processes: Processes,
    pub interactive: bool,
    pub(crate) automated: bool,
    pub passphrase_present: bool,
    pub passphrase: Option<String>,
    pub host: Option<crate::platform::Host>,
    pub fault_hook: Option<FaultHook>,
    /// Inline registry configuration; it takes precedence over the file.
    pub registry: Option<RegistryConfig>,
    /// The `WEFORGE_REGISTRY_CONFIG` override file.
    pub registry_config_path: Option<PathBuf>,
    /// Whether the retired `WEFORGE_DEV_SEED_CONFIG` is set.
    pub retired_seed_config: bool,
    pub seed_timeout: Duration,
    /// How long a toolchain change waits for another `WeForge` process's.
    pub toolchain_wait: Duration,
    /// How long setup waits for the artifact daemon to answer.
    pub artifact_wait: Duration,
}
impl Environment {
    /// Explicit HOME and child environment keep library callers/test fixtures isolated.
    #[must_use]
    pub fn new(cwd: PathBuf, home: PathBuf) -> Self {
        Self {
            processes: Processes::new(&home),
            cwd,
            home,
            interactive: false,
            automated: true,
            passphrase_present: false,
            passphrase: None,
            host: None,
            fault_hook: None,
            registry: None,
            registry_config_path: None,
            retired_seed_config: false,
            seed_timeout: registry::config::DEFAULT_TIMEOUT,
            toolchain_wait: Duration::from_secs(600),
            artifact_wait: Duration::from_secs(20),
        }
    }
    pub(crate) fn checkpoint(&mut self, b: Boundary, setup: &Setup) -> Result<(), Error> {
        self.processes.check_cancelled()?;
        if let Some(hook) = &mut self.fault_hook {
            hook(b, setup)?;
        }
        self.processes.check_cancelled()
    }
}
/// Run or resume project creation or adoption.
///
/// # Errors
///
/// Returns `invalid-input` for a missing or unsupported project name or missing
/// automated alias, `choice-conflict` when requested identity choices disagree with
/// an existing profile, `existing-path` for an unowned creation target,
/// `credential-required` when automated key protection lacks a passphrase, and
/// `state-conflict` for filesystem failures or inconsistent recorded origin, HOME,
/// paths or adoption pointers. Passes through input, host, adoption, registry,
/// profile, prompt, lock, journal, checkpoint and reconciliation errors.
#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
pub fn run(mut request: SetupRequest, env: &mut Environment) -> Result<Report, Error> {
    env.automated = request.json || !env.interactive;
    env.seed_timeout = request
        .timeout
        .as_deref()
        .map(registry::config::parse_timeout)
        .transpose()?
        .unwrap_or(registry::config::DEFAULT_TIMEOUT);
    if let Some(name) = &request.name {
        validate_name(name)?;
    }
    if let Some(alias) = &request.alias {
        validate_alias(alias)?;
    }
    state::plain_path(&env.cwd)?;
    let cwd = fs::canonicalize(&env.cwd).map_err(|e| state::io_error(&e))?;
    let home = fs::canonicalize(&env.home).map_err(|e| state::io_error(&e))?;
    validate_environment(&cwd, env)?;
    let (target, journal) = if let Some(name) = &request.name {
        let target = cwd.join(name);
        let journal = state::journal_path(&home, &target);
        (target, journal)
    } else {
        discover(&cwd, &home, env)?
    };
    let recorded = state::exists(&journal)?;
    if recorded && request.name.is_some() {
        let setup = state::load(&journal)?;
        if setup.origin == Origin::Adopted {
            return Err(state::conflict("This setup adopts an existing project; resume with weforge init from the project directory.").owned(&setup));
        }
    }
    let mut adoption = None;
    if !recorded {
        if request.private.is_none() {
            request.private = Some(if env.interactive && !request.json {
                prompt(env,"Visibility [Public]: Public — accessible to anyone; Private — creator controls authorized peers. Enter Public or Private: ")?.eq_ignore_ascii_case("private")
            } else {
                false
            });
        }
        if request.private == Some(false) {
            env.registry = Some(effective_registry(env)?);
        }
        if request.name.is_none() {
            let (branch, head) = adoption_topology(&target, env)?;
            validate_name(target.file_name().and_then(|s| s.to_str()).unwrap_or("")).map_err(|_| {
                Error::new(crate::report::ErrorCode::InvalidInput,
                    "The project basename is not a supported native project name. Move the project to a directory with a compatible name before adoption.")
            })?;
            adoption = Some(Setup::adopt(
                &target,
                home.clone(),
                Choices::from_request(&request),
                branch,
                head,
            )?);
        }
        let native = radicle::inspect_profile_with(
            &profile_path(env),
            env.passphrase.as_deref(),
            &env.processes,
        )?;
        let native_absent = matches!(&native, ProfileState::Absent);
        if let ProfileState::Ready(profile) = &native {
            if request
                .alias
                .as_ref()
                .is_some_and(|alias| alias != &profile.alias)
            {
                return Err(Error::new(
                    crate::report::ErrorCode::ChoiceConflict,
                    format!(
                        "Explicit alias conflicts with existing native alias {:?}; omit --alias to reuse it.",
                        profile.alias
                    ),
                ));
            }
            if request
                .protect_key
                .is_some_and(|protect| protect != profile.encrypted)
            {
                return Err(Error::new(
                    crate::report::ErrorCode::ChoiceConflict,
                    "Existing native identity protection is preserved and cannot be changed by this setup.",
                ));
            }
            request.alias = Some(profile.alias.clone());
            request.protect_key = Some(profile.encrypted);
        }
        if request.name.is_some() && state::exists(&target)? {
            return Err(Error::new(
                crate::report::ErrorCode::ExistingPath,
                format!(
                    "{} already exists and is not owned by this setup. Choose another project name.",
                    target.display()
                ),
            ));
        }
        if native_absent && request.alias.is_none() && env.interactive && !request.json {
            let suggestion = std::env::var("USER")
                .ok()
                .filter(|u| validate_alias(u).is_ok())
                .unwrap_or_default();
            let answer = prompt(env, &format!("Native identity alias [{suggestion}]: "))?;
            request.alias = Some(if answer.is_empty() {
                suggestion
            } else {
                answer
            });
        }
        let alias = request.alias.as_deref().ok_or_else(|| {
            Error::new(
                crate::report::ErrorCode::InvalidInput,
                "Automated creation without a native identity requires --alias <alias>.",
            )
        })?;
        validate_alias(alias)?;
        if native_absent && request.protect_key == Some(true) && !env.passphrase_present {
            if env.interactive && !request.json {
                env.passphrase = Some(prompt_confirmed_passphrase(env)?);
                env.passphrase_present = true;
            } else {
                return Err(Error::new(
                    crate::report::ErrorCode::CredentialRequired,
                    "--protect-key requires a nonempty RAD_PASSPHRASE in automation.",
                ));
            }
        }
    }
    env.processes.check_cancelled()?;
    let _locks = acquire_locks(&home, &target)?;
    // Re-read only after acquiring both locks; a prior invocation may have finished.
    let mut setup = if state::exists(&journal)? {
        state::load(&journal)?
    } else if let Some(mut setup) = adoption {
        validate_adoption(&setup, env)?;
        if read_pointer(&setup.path, env)?.is_some() {
            return Err(state::conflict(
                "A setup pointer appeared before adoption; inspect it and restore the original configuration.",
            ));
        }
        reject_native_start(&setup.path, env)?;
        setup.choices = Choices::from_request(&request);
        if !setup.choices.private {
            // The binding is part of the adopted operation's first durable
            // representation. A pre-pointer interruption must therefore resume
            // as public rather than leave a schema-1/2 operation to reinterpret.
            setup.set_public_seed(public_seed_state(env)?);
        }
        setup.save()?;
        env.checkpoint(Boundary::AdoptionIntentSaved, &setup)
            .map_err(|e| e.owned(&setup))?;
        setup
    } else {
        if state::exists(&target)? {
            return Err(Error::new(
                crate::report::ErrorCode::ExistingPath,
                "Target appeared before setup began; choose another name.",
            ));
        }
        let mut setup = Setup::new(
            cwd,
            request.name.clone().ok_or_else(|| {
                Error::new(
                    crate::report::ErrorCode::InvalidInput,
                    "A project name is required.",
                )
            })?,
            home.clone(),
            Choices::from_request(&request),
        )?;
        if !setup.choices.private {
            setup.set_public_seed(public_seed_state(env)?);
        }
        setup
            .transitions
            .insert("publication".into(), Transition::Intent);
        setup.save()?;
        env.checkpoint(Boundary::IntentSaved, &setup)
            .map_err(|e| e.owned(&setup))?;
        setup
    };
    if request.name.is_some() && setup.origin == Origin::Adopted {
        return Err(state::conflict("This setup adopts an existing project; resume with weforge init from the project directory.").owned(&setup));
    }
    if setup.home != home || setup.path != target {
        return Err(state::conflict(
            "Recorded HOME or project path changed; restore the original location.",
        )
        .owned(&setup));
    }
    if setup.origin == Origin::Adopted {
        validate_adoption(&setup, env).map_err(|e| e.owned(&setup))?;
        validate_adoption_pointer(&setup, env).map_err(|e| e.owned(&setup))?;
        radicle::reject_unrelated_setup(&setup, env).map_err(|e| e.owned(&setup))?;
    }
    setup.choices.check(&request).map_err(|e| e.owned(&setup))?;
    bind_registry(&setup, env).map_err(|e| e.owned(&setup))?;
    inspect_recorded_profile(&setup, env).map_err(|e| e.owned(&setup))?;
    setup
        .update_node_policy(&request)
        .map_err(|e| e.owned(&setup))?;
    reconcile_locked(&mut setup, env).map_err(|e| e.owned(&setup))
}
fn effective_registry(env: &Environment) -> Result<RegistryConfig, Error> {
    registry::config::effective(
        env.registry.as_ref(),
        env.registry_config_path.as_deref(),
        env.retired_seed_config,
    )
}

/// The first public record of an operation: the endpoint resolved for this
/// fresh public request, before any effect.
fn public_seed_state(env: &Environment) -> Result<state::PublicSeedState, Error> {
    let config = env.registry.as_ref().ok_or_else(|| {
        state::conflict("A fresh public setup has no resolved registry configuration.")
    })?;
    Ok(state::PublicSeedState {
        registry: config.binding().clone(),
        target: None,
        confirmation: None,
    })
}

/// A public operation still waiting for its confirmation must finish against
/// the registry it began with. A confirmed operation resolves nothing: its
/// rerun is offline.
fn bind_registry(setup: &Setup, env: &mut Environment) -> Result<(), Error> {
    let Some(seed) = setup
        .public_seed
        .as_ref()
        .filter(|_| !setup.choices.private)
    else {
        return Ok(());
    };
    if seed.confirmation.is_some() {
        return Ok(());
    }
    let config = effective_registry(env)?;
    if config.binding() != &seed.registry {
        return Err(Error::new(
            crate::report::ErrorCode::ChoiceConflict,
            format!(
                "The registry configuration differs from the one recorded for this public setup ({}); restore the original {} setting or start a new project.",
                seed.registry.url,
                registry::config::CONFIG_ENV
            ),
        ));
    }
    env.registry = Some(config);
    Ok(())
}

fn acquire_locks(home: &Path, target: &Path) -> Result<Locks, Error> {
    Locks::acquire(home, target).map_err(|error| {
        // Atomic replacement permits a secure, read-only snapshot on contention.
        // If no valid matching record is readable, do not claim ownership.
        if error.code == "busy"
            && let Ok(setup) = state::load(&state::journal_path(home, target))
            && setup.home == home
            && setup.path == target
        {
            return error.owned(&setup);
        }
        error
    })
}
fn validate_environment(cwd: &Path, env: &Environment) -> Result<(), Error> {
    detect_host(cwd, env).map(|_| ())
}

pub(crate) fn detect_host(cwd: &Path, env: &Environment) -> Result<crate::platform::Host, Error> {
    if let Some(host) = &env.host {
        return Ok(host.clone());
    }
    let proc_version = fs::read_to_string("/proc/version").unwrap_or_default();
    let lower = proc_version.to_ascii_lowercase();
    let is_wsl = lower.contains("microsoft");
    let os_release = if cfg!(target_os = "macos") {
        let output = env.processes.execute(
            cwd,
            "sw_vers",
            &["-productVersion"],
            std::time::Duration::from_secs(10),
        )?;
        output.stdout
    } else {
        fs::read_to_string("/etc/os-release").unwrap_or_default()
    };
    let wsl_version = is_wsl
        .then(|| {
            env.processes.execute(
                cwd,
                "wsl.exe",
                &["--version"],
                std::time::Duration::from_secs(10),
            )
        })
        .and_then(Result::ok)
        .filter(|output| output.status.success())
        .map(|output| output.stdout);
    let filesystem = if is_wsl {
        env.processes
            .execute(
                cwd,
                "stat",
                &["-f", "-c", "%T", "--", "."],
                std::time::Duration::from_secs(10),
            )
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout.trim().to_ascii_lowercase())
            .unwrap_or_default()
    } else {
        "native".into()
    };
    let systemd_version = if !is_wsl {
        Some("not-wsl".into())
    } else if Path::new("/run/systemd/system").is_dir() {
        env.processes
            .execute(
                cwd,
                "systemctl",
                &["--version"],
                std::time::Duration::from_secs(10),
            )
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
    } else {
        None
    };
    let facts = crate::platform::Facts {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        os_release,
        proc_version,
        wsl_version,
        filesystem,
        systemd_version,
    };
    crate::platform::detect(&facts)
}

/// Resume a durable setup after acquiring its locks and reading its journal.
///
/// # Errors
///
/// Returns `state-conflict` for filesystem failures or a changed setup identity or
/// HOME. Passes through lock errors (`busy`, `state-conflict`,
/// `unsupported-environment`), journal, registry binding, profile inspection and
/// reconciliation errors.
pub fn reconcile(setup: &mut Setup, env: &mut Environment) -> Result<Report, Error> {
    let home = fs::canonicalize(&env.home).map_err(|e| state::io_error(&e))?;
    let _locks = acquire_locks(&home, &setup.path)?;
    let mut durable = state::load(&setup.journal())?;
    if durable.id != setup.id
        || durable.home != fs::canonicalize(&env.home).map_err(|e| state::io_error(&e))?
    {
        return Err(state::conflict(
            "Setup or HOME changed; restore the recorded state.",
        ));
    }
    bind_registry(&durable, env).map_err(|e| e.owned(&durable))?;
    inspect_recorded_profile(&durable, env).map_err(|e| e.owned(&durable))?;
    let result = reconcile_locked(&mut durable, env).map_err(|e| e.owned(&durable));
    *setup = durable;
    result
}
fn reconcile_locked(setup: &mut Setup, env: &mut Environment) -> Result<Report, Error> {
    env.processes.check_cancelled()?;
    validate_parent(setup)?;
    if setup.origin == Origin::Adopted {
        reconcile_adoption(setup, env)?;
    } else {
        publish_directory(setup, env)?;
    }
    let mut observations = Observations {
        warnings: ensure_tools(setup, env)?,
        artifact_downloads: None,
    };
    crate::tools::configure_execution(&setup.home, &setup.tools, &mut env.processes)?;
    ensure_identity(setup, env)?;
    if setup.origin == Origin::Created {
        initialize_git(setup, env)?;
    }
    radicle::reject_unrelated_setup(setup, env)?;
    ensure_node(setup, env)?;
    if !setup.complete("ready") && !setup.complete("local_ready") {
        crate::scaffold::ensure(setup, env)?;
    }
    crate::git::ensure_commit(setup, env)?;
    radicle::ensure_repository(setup, env)?;
    // Read back all readiness prerequisites after the last native mutation.
    verify_git(setup, env)?;
    crate::git::ensure_commit(setup, env)?;
    inspect_recorded_profile(setup, env)?;
    ensure_node(setup, env)?;
    radicle::verify_repository(setup, env)?;
    ensure_artifact_downloads(setup, env, &mut observations)?;
    if setup.choices.protect_key && !setup.choices.no_startup {
        let warning = "Automatic startup is registered, but this protected profile requires you to start the node with its passphrase at each login. Supply RAD_PASSPHRASE only to that invocation of weforge node-runner --profile; it is never persisted.";
        if !setup.warnings.iter().any(|w| w == warning) {
            setup.warnings.push(warning.into());
        }
    }
    if !setup.choices.private {
        let preparation = ensure_public_local_ready(setup, env)?;
        return confirm_public_seed(setup, env, preparation, &observations);
    }
    setup.transition("ready", Transition::Complete)?;
    env.checkpoint(Boundary::ReadySaved, setup)?;
    let mut next_steps = vec![
        format!(
            "cd {}",
            crate::report::shell_quote(&setup.path.to_string_lossy())
        ),
        "rad .".into(),
    ];
    if setup
        .scaffold
        .get("CONTRIBUTING.md")
        .is_some_and(|record| !record.skipped)
    {
        next_steps.push("Read CONTRIBUTING.md for the contribution workflow.".into());
    }
    next_steps.push("Run rad inspect --identity to inspect private access.".into());
    next_steps.push(if setup.origin == Origin::Adopted {
        let destination = format!(
            "refs/heads/{}",
            setup
                .branch
                .as_deref()
                .ok_or_else(|| state::conflict("Missing recorded branch."))?
        );
        format!(
            "git push rad HEAD:{}",
            crate::report::shell_quote(&destination)
        )
    } else {
        "Commit your changes and run git push rad to update local Radicle storage.".into()
    });
    Ok(Report {
        schema_version: 1,
        status: "ready".into(),
        path: Some(setup.path.clone()),
        rid: setup.rid.clone(),
        visibility: Some("private".into()),
        initial_commit: setup.initial_commit.clone(),
        warnings: setup
            .warnings
            .iter()
            .chain(&observations.warnings)
            .cloned()
            .collect(),
        error: None,
        resume: None,
        next_steps,
        tools: vec![],
        artifact_downloads: observations.artifact_downloads,
    })
}

/// Everything the deadline-bound public phase needs, prepared locally first.
struct PublicPreparation {
    signer: radicle::NativeSigner,
    connection: crate::node::PreparedSeedConnection,
    client: registry::transport::Client,
    target: state::SeedTarget,
}

/// What this run observed for the report only; never journaled.
#[derive(Default)]
struct Observations {
    warnings: Vec<String>,
    artifact_downloads: Option<crate::report::ArtifactDownloads>,
}

/// Fix the immutable target and finish all local public preparation. Returns
/// `None` when the seed's confirmation is already recorded.
fn ensure_public_local_ready(
    setup: &mut Setup,
    env: &mut Environment,
) -> Result<Option<PublicPreparation>, Error> {
    env.processes.check_cancelled()?;
    let rid = setup
        .rid
        .as_deref()
        .ok_or_else(|| state::conflict("Public readiness requires a recorded RID."))?;
    let did = setup
        .did
        .as_deref()
        .and_then(|value| value.strip_prefix("did:key:"))
        .ok_or_else(|| state::conflict("Public readiness requires a canonical creator DID."))?;
    let branch = setup
        .branch
        .as_deref()
        .ok_or_else(|| state::conflict("Public readiness requires a recorded branch."))?;
    let initial_commit = setup
        .initial_commit
        .as_deref()
        .ok_or_else(|| state::conflict("Public readiness requires a recorded initial commit."))?;
    let target = state::SeedTarget {
        rid: rid.to_owned(),
        creator_nid: did.to_owned(),
        branch: format!("refs/heads/{branch}"),
        initial_commit: initial_commit.to_owned(),
    };
    let seed = setup
        .public_seed
        .as_ref()
        .ok_or_else(|| state::conflict("Public setup has no recorded seed state."))?;
    if let Some(recorded) = &seed.target
        && recorded != &target
    {
        return Err(state::conflict(
            "The immutable public initial target changed; restore the original project before resuming.",
        ));
    }
    if seed.confirmation.is_some() {
        return Ok(None);
    }
    let config = env
        .registry
        .clone()
        .filter(|config| config.binding() == &seed.registry)
        .ok_or_else(|| {
            state::conflict("Public seed confirmation has no resolved registry configuration.")
        })?;

    // These checks can block on the native policy SQLite store, key unlock, or
    // config filesystem. They must finish before the seed deadline exists.
    let signer = radicle::prepare_seed_signer(setup, env)?;
    env.processes.check_cancelled()?;
    if !setup.complete("seed_config") {
        setup.transition("seed_config", Transition::Intent)?;
        env.checkpoint(Boundary::SeedConfigIntent, setup)?;
    }
    let connection = crate::node::prepare_seed(
        setup
            .profile
            .as_deref()
            .ok_or_else(|| state::conflict("Missing recorded native profile."))?,
        &target.rid,
        &target.creator_nid,
        config.seed_nid(),
        config.seed_address(),
        &env.processes,
    )?;
    env.processes.check_cancelled()?;
    if !setup.complete("seed_config") {
        setup.transition("seed_config", Transition::Complete)?;
        env.checkpoint(Boundary::SeedConfigComplete, setup)?;
    }

    let seed = setup
        .public_seed
        .as_mut()
        .ok_or_else(|| state::conflict("Public setup has no recorded seed state."))?;
    if seed.target.is_none() {
        seed.target = Some(target.clone());
    }
    if !setup.complete("local_ready") {
        setup.transition("local_ready", Transition::Complete)?;
        env.checkpoint(Boundary::ReadySaved, setup)?;
    }
    // Building the HTTP client is local work: do it before taking the
    // deadline so the deadline describes only the remote phase.
    let client = registry::transport::Client::new(&config)?;
    env.processes.check_cancelled()?;
    Ok(Some(PublicPreparation {
        signer,
        connection,
        client,
        target,
    }))
}

/// The public phase is intentionally foreground and single-operation. Local
/// readiness (including signer preparation) happens before this deadline; every
/// request, native control exchange, signature and wait thereafter shares it.
fn confirm_public_seed(
    setup: &mut Setup,
    env: &mut Environment,
    preparation: Option<PublicPreparation>,
    observations: &Observations,
) -> Result<Report, Error> {
    let Some(mut preparation) = preparation else {
        if !setup.complete("ready") {
            setup.transition("ready", Transition::Complete)?;
            env.checkpoint(Boundary::ReadySaved, setup)?;
        }
        return public_ready(setup, false, observations);
    };
    let deadline = std::time::Instant::now()
        .checked_add(env.seed_timeout)
        .ok_or_else(|| {
            Error::new(
                crate::report::ErrorCode::InvalidInput,
                "Seed confirmation timeout is too large.",
            )
        })?;
    let confirmed = registry::flow::confirm_add(
        &preparation.client,
        &preparation.signer,
        &preparation.target,
        &mut preparation.connection,
        &env.processes,
        deadline,
    )
    .map_err(|error| seed_incomplete(setup, error))?;
    if !state::valid_confirmation_url(&confirmed.url) {
        return Err(Error::new(
            crate::report::ErrorCode::ToolVerificationFailed,
            format!(
                "The WeForge registry's status url is empty or longer than {} bytes; nothing was recorded.",
                state::MAX_CONFIRMATION_URL_BYTES
            ),
        ));
    }
    let confirmed_at = time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .ok()
        .and_then(|now| {
            now.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .ok_or_else(|| state::conflict("The confirmation time cannot be recorded."))?;
    setup
        .public_seed
        .as_mut()
        .ok_or_else(|| state::conflict("Public setup has no recorded seed state."))?
        .confirmation = Some(state::SeedConfirmation {
        confirmed_at,
        url: confirmed.url,
    });
    setup.transition("seed_verified", Transition::Complete)?;
    env.checkpoint(Boundary::SeedConfirmed, setup)?;
    setup.transition("ready", Transition::Complete)?;
    env.checkpoint(Boundary::ReadySaved, setup)?;
    public_ready(setup, true, observations)
}

/// Timeouts and final refusals keep local work usable: say how to resume.
fn seed_incomplete(setup: &Setup, mut error: Error) -> Error {
    if !matches!(
        error.code,
        crate::report::ErrorCode::ToolFailed | crate::report::ErrorCode::PublicUnavailable
    ) {
        return error;
    }
    let resume = match setup.origin {
        Origin::Created => {
            "Resume with weforge new from the original parent or weforge init inside the owned project."
        }
        Origin::Adopted => "Resume with weforge init inside the adopted project.",
    };
    error.message = format!("{} {resume}", error.message);
    error
}

fn public_ready(setup: &Setup, fresh: bool, observations: &Observations) -> Result<Report, Error> {
    let confirmation = setup
        .public_seed
        .as_ref()
        .and_then(|seed| seed.confirmation.as_ref())
        .ok_or_else(|| state::conflict("Public readiness has no recorded seed confirmation."))?;
    let next_steps = vec![
        format!(
            "cd {}",
            crate::report::shell_quote(&setup.path.to_string_lossy())
        ),
        "rad .".into(),
        if fresh {
            "The WeForge seed verified the initial commit and registered this repository.".into()
        } else {
            format!(
                "The WeForge seed confirmed the initial state on {}.",
                confirmation.confirmed_at
            )
        },
        format!("View it at {}.", confirmation.url),
    ];
    Ok(Report {
        schema_version: 1,
        status: "ready".into(),
        path: Some(setup.path.clone()),
        rid: setup.rid.clone(),
        visibility: Some("public".into()),
        initial_commit: setup.initial_commit.clone(),
        warnings: setup
            .warnings
            .iter()
            .chain(&observations.warnings)
            .cloned()
            .collect(),
        error: None,
        resume: None,
        next_steps,
        tools: vec![],
        artifact_downloads: observations.artifact_downloads,
    })
}

pub(crate) fn profile_path(env: &Environment) -> PathBuf {
    env.processes
        .variables
        .get(std::ffi::OsStr::new("RAD_HOME"))
        .map_or_else(|| env.home.join(".radicle"), PathBuf::from)
}

fn inspect_recorded_profile(setup: &Setup, env: &Environment) -> Result<(), Error> {
    match radicle::inspect_profile_with(
        &profile_path(env),
        env.passphrase.as_deref(),
        &env.processes,
    )? {
        ProfileState::Absent if setup.complete("identity") => Err(state::conflict(
            "The recorded native identity disappeared; restore it before resuming.",
        )),
        ProfileState::Absent => Ok(()),
        ProfileState::Ready(info) => {
            if info.alias != setup.choices.alias {
                return Err(state::conflict(
                    "Native identity alias differs from the recorded choice; restore it before resuming.",
                ));
            }
            if info.encrypted != setup.choices.protect_key {
                return Err(state::conflict(
                    "Native identity protection differs from its recorded state.",
                ));
            }
            if setup.did.as_ref().is_some_and(|did| did != &info.did) {
                return Err(state::conflict(
                    "Native identity DID differs from the recorded identity.",
                ));
            }
            if setup
                .profile
                .as_ref()
                .is_some_and(|path| path != &info.path)
            {
                return Err(state::conflict(
                    "Native profile path differs from the recorded identity.",
                ));
            }
            Ok(())
        }
    }
}

/// Ensure the per-user toolchain and record the paths this setup uses. The
/// toolchain's own progress is on the filesystem, not in this record.
fn ensure_tools(setup: &mut Setup, env: &mut Environment) -> Result<Vec<String>, Error> {
    let mut toolchain = crate::toolchain::Toolchain::default();
    setup.tools =
        crate::toolchain::ensure(env, &setup.home, !setup.choices.no_install, &mut toolchain)?;
    setup.transition("tools", Transition::Complete)?;
    Ok(toolchain.warnings)
}

fn ensure_identity(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    let path = profile_path(env);
    let observed = radicle::inspect_profile_with(&path, env.passphrase.as_deref(), &env.processes)?;
    let info = match observed {
        ProfileState::Ready(info) => info,
        ProfileState::Absent => {
            if setup.complete("identity") {
                return Err(state::conflict(
                    "The recorded native identity disappeared; restore it before resuming.",
                ));
            }
            if matches!(
                setup.transitions.get("identity"),
                Some(Transition::Intent | Transition::Uncertain)
            ) {
                return Err(state::conflict(
                    "Native identity creation has no trustworthy readback and will not be replayed automatically.",
                ));
            }
            if setup.choices.protect_key && env.passphrase.is_none() {
                if env.interactive {
                    env.passphrase = Some(prompt_confirmed_passphrase(env)?);
                    env.passphrase_present = true;
                } else {
                    return Err(Error::new(
                        crate::report::ErrorCode::CredentialRequired,
                        "Protected identity creation requires RAD_PASSPHRASE in automation.",
                    ));
                }
            }
            let rad = setup.tools.get("rad").cloned().ok_or_else(|| {
                state::conflict("Identity creation requires the recorded rad command.")
            })?;
            setup.transition("identity", Transition::Intent)?;
            setup.transition("identity", Transition::Uncertain)?;
            let creation = radicle::authenticate_new(
                &env.processes,
                &rad,
                &path,
                &setup.choices.alias,
                setup
                    .choices
                    .protect_key
                    .then_some(env.passphrase.as_deref().unwrap_or_default()),
            );
            match radicle::inspect_profile_with(&path, env.passphrase.as_deref(), &env.processes) {
                Ok(ProfileState::Ready(info)) => info,
                Ok(ProfileState::Absent) => {
                    return Err(creation.err().unwrap_or_else(|| {
                        state::conflict(
                            "Native authentication returned success without creating a readable profile.",
                        )
                    }));
                }
                Err(readback) => return Err(readback),
            }
        }
    };
    if info.alias != setup.choices.alias {
        return Err(state::conflict(
            "Native identity alias differs from the recorded choice; restore it before resuming.",
        ));
    }
    if info.encrypted != setup.choices.protect_key {
        return Err(state::conflict(
            "Native identity protection differs from its recorded state.",
        ));
    }
    if setup.did.as_ref().is_some_and(|did| did != &info.did) {
        return Err(state::conflict(
            "Native identity DID differs from the recorded identity.",
        ));
    }
    setup.profile = Some(info.path);
    setup.did = Some(info.did);
    setup.transition("identity", Transition::Complete)
}

#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
fn ensure_node(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    let rad = setup
        .tools
        .get("rad")
        .cloned()
        .ok_or_else(|| state::conflict("Recorded Radicle command is missing."))?;
    let did = setup
        .did
        .clone()
        .ok_or_else(|| state::conflict("Node stage requires the recorded native DID."))?;
    let profile = setup
        .profile
        .clone()
        .ok_or_else(|| state::conflict("Node stage requires the recorded native profile."))?;
    let identity =
        radicle::inspect_profile_with(&profile, env.passphrase.as_deref(), &env.processes)?
            .ready()
            .ok_or_else(|| state::conflict("Native profile disappeared before node setup."))?;
    let mut observed = crate::node::probe(&env.processes, &rad, &profile, &did)?;
    let mut startup_pending = false;

    if setup.choices.no_startup {
        setup.transition("startup", Transition::Complete)?;
    } else {
        let executable = std::env::current_exe().map_err(|e| state::io_error(&e))?;
        let platform = detect_host(&setup.path, env)?.platform;
        let registration = if platform == crate::platform::Platform::MacOs {
            crate::node::StartupService::launchd(&setup.home, &executable, &profile)?
        } else {
            crate::node::StartupService::systemd(&setup.home, &executable, &profile)?
        };
        crate::node::save_runner_tools(&setup.home, &profile, &setup.tools)?;
        let mut services = crate::node::NativeServices {
            processes: &env.processes,
        };
        if setup.complete("startup") {
            if !crate::node::startup_ready_with(
                &mut services,
                platform,
                &registration,
                !identity.encrypted,
            )? {
                return Err(state::conflict(
                    "The recorded startup registration is missing or inactive; inspect the user service before resuming.",
                ));
            }
        } else {
            use crate::node::ServiceAdapter;
            if !services.available(platform)? {
                return Err(Error::new(
                    crate::report::ErrorCode::StartupUnavailable,
                    "The user service manager is unavailable; enable it and resume, or explicitly resume with --no-startup or --external-node to journal that policy change.",
                ));
            }
            setup.transition("startup", Transition::Intent)?;
            setup.transition("startup", Transition::Uncertain)?;
            crate::node::ensure_startup_with(
                &mut services,
                platform,
                &registration,
                !identity.encrypted,
            )?;
            if !crate::node::startup_ready_with(
                &mut services,
                platform,
                &registration,
                !identity.encrypted,
            )? {
                return Err(Error::new(
                    crate::report::ErrorCode::StartupUnavailable,
                    "The startup supervisor could not be read back after activation.",
                ));
            }
            startup_pending = true;
        }
        observed = poll_node(
            &env.processes,
            &rad,
            &profile,
            &did,
            if identity.encrypted {
                SignerState::Locked
            } else {
                identity.signer
            },
        )?;
        if startup_pending && observed == crate::node::NodeState::Healthy {
            setup.transition("startup", Transition::Complete)?;
            startup_pending = false;
        }
    }

    let node_signer = if identity.encrypted && env.passphrase.is_none() {
        SignerState::Locked
    } else {
        identity.signer
    };
    let action = crate::node::decide_node(observed, node_signer, setup.choices.external_node)?;
    match action {
        crate::node::NodeAction::Reuse => {
            if matches!(
                setup.transitions.get("node_start"),
                Some(Transition::Intent | Transition::Uncertain)
            ) {
                setup.transition("node_start", Transition::Complete)?;
            }
        }
        crate::node::NodeAction::WaitForUnlock => {
            return Err(Error::new(
                crate::report::ErrorCode::UnlockRequired,
                "The protected node needs its passphrase. Supply RAD_PASSPHRASE for this invocation and resume; each login requires you to start the node with the passphrase.",
            ));
        }
        crate::node::NodeAction::Start => {
            if !setup.choices.no_startup && env.passphrase.is_none() {
                return Err(Error::new(
                    crate::report::ErrorCode::NodeUnavailable,
                    "The activated node supervisor is registered, but the native node did not become healthy; inspect the supervisor before starting another process.",
                ));
            }
            if matches!(
                setup.transitions.get("node_start"),
                Some(Transition::Intent | Transition::Uncertain)
            ) {
                return Err(state::conflict(
                    "Node start has no trustworthy completion evidence; inspect node status before resuming.",
                ));
            }
            setup.transition("node_start", Transition::Intent)?;
            setup.transition("node_start", Transition::Uncertain)?;
            if let Some(passphrase) = &env.passphrase {
                let node = setup
                    .tools
                    .get("radicle-node")
                    .ok_or_else(|| state::conflict("Missing recorded node executable."))?;
                crate::node::start_protected(
                    &env.processes,
                    node,
                    &rad,
                    &profile,
                    &did,
                    passphrase,
                )?;
            } else {
                crate::node::start(&env.processes, &rad, &profile, None)?;
            }
            if crate::node::probe(&env.processes, &rad, &profile, &did)?
                != crate::node::NodeState::Healthy
            {
                return Err(Error::new(
                    crate::report::ErrorCode::NodeUnavailable,
                    "The native Radicle node is not healthy after start.",
                ));
            }
            setup.transition("node_start", Transition::Complete)?;
            if startup_pending {
                setup.transition("startup", Transition::Complete)?;
            }
        }
    }
    setup.transition("node", Transition::Complete)
}

/// Make artifact downloads available where setup manages the node, and
/// report whether they are. Never fails setup: downloads serve the user,
/// not the project this setup completes.
fn ensure_artifact_downloads(
    setup: &Setup,
    env: &Environment,
    observations: &mut Observations,
) -> Result<(), Error> {
    use crate::report::ArtifactDownloads;
    let profile = setup.profile.clone().ok_or_else(|| {
        state::conflict("Artifact downloads require the recorded native profile.")
    })?;
    let protected = setup.choices.protect_key;
    let running = (|| {
        let cli = setup
            .tools
            .get("rad-artifact")
            .ok_or_else(|| state::conflict("Recorded artifact tools are missing."))?;
        let deadline = std::time::Instant::now() + env.artifact_wait;
        if artifact_status_before_deadline(env, cli, &profile, deadline)?.unwrap_or(false) {
            return Ok(true);
        }
        if setup.choices.external_node || (protected && env.passphrase.is_none()) {
            return Ok(false);
        }
        // The runner starts the daemon beside the node it starts; setup
        // starts it only when the runner has not.
        if !setup.choices.no_startup
            && !protected
            && wait_for_artifact_daemon(env, cli, &profile, deadline)?
        {
            return Ok(true);
        }
        crate::node::start_artifact_daemon(
            &env.processes,
            &setup.tools,
            &profile,
            env.passphrase.as_deref(),
            env.artifact_wait,
        )
    })();
    let running = match running {
        Ok(running) => running,
        Err(error) if error.code == "interrupted" => return Err(error),
        Err(_) => false,
    };
    observations.artifact_downloads = Some(if running {
        ArtifactDownloads::Ready
    } else {
        ArtifactDownloads::NotRunning
    });
    if !running {
        let log = profile.join("artifacts/node.log");
        observations.warnings.push(if setup.choices.external_node {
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
        });
    }
    Ok(())
}

fn artifact_status_before_deadline(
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

fn wait_for_artifact_daemon(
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

fn poll_node(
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
fn validate_parent(setup: &Setup) -> Result<(), Error> {
    state::plain_path(&setup.parent)?;
    if fs::canonicalize(&setup.parent).map_err(|e| state::io_error(&e))? != setup.parent
        || FileIdentity::read(&setup.parent)? != setup.parent_identity
    {
        return Err(state::conflict(
            "Canonical parent was moved or replaced; restore the original directory.",
        ));
    }
    Ok(())
}
fn marker_matches(path: &Path, setup: &Setup) -> Result<(), Error> {
    let mut file = state::secure_file(&path.join(MARKER))?;
    let mut marker = String::new();
    file.read_to_string(&mut marker)
        .map_err(|e| state::io_error(&e))?;
    if marker != setup.id {
        return Err(state::conflict(
            "Ownership marker differs; restore the original project directory.",
        ));
    }
    Ok(())
}
fn check_root(setup: &Setup) -> Result<(), Error> {
    validate_parent(setup)?;
    state::plain_path(&setup.path)?;
    let actual = FileIdentity::read(&setup.path)?;
    if setup
        .directory
        .as_ref()
        .or(setup.prepared_directory.as_ref())
        != Some(&actual)
    {
        return Err(state::conflict(
            "Project device/inode changed; restore the original project directory.",
        ));
    }
    Ok(())
}
fn publish_directory(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    if state::exists(&setup.path)? {
        check_root(setup)?;
        if setup.directory.is_none() {
            marker_matches(&setup.path, setup)?;
            setup.directory = Some(FileIdentity::read(&setup.path)?);
            setup.transition("publication", Transition::Complete)?;
        }
        return Ok(());
    }
    if setup.directory.is_some() {
        return Err(state::conflict(
            "Recorded project directory is missing; restore it before resuming.",
        ));
    }
    if !state::exists(&setup.temporary)? {
        if setup.prepared_directory.is_some() {
            return Err(state::conflict(
                "Prepared directory disappeared; restore it before resuming.",
            ));
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&setup.temporary)
            .map_err(|e| state::io_error(&e))?;
        let marker = setup.temporary.join(MARKER);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(marker)
            .map_err(|e| state::io_error(&e))?;
        file.write_all(setup.id.as_bytes())
            .map_err(|e| state::io_error(&e))?;
        file.sync_all().map_err(|e| state::io_error(&e))?;
        state::sync_dir(&setup.temporary)?;
        state::sync_dir(&setup.parent)?;
    }
    marker_matches(&setup.temporary, setup)?;
    let actual = FileIdentity::read(&setup.temporary)?;
    if setup
        .prepared_directory
        .as_ref()
        .is_some_and(|i| i != &actual)
    {
        return Err(state::conflict(
            "Prepared directory was replaced; restore its original inode.",
        ));
    }
    setup.prepared_directory = Some(actual);
    setup.save()?;
    env.checkpoint(Boundary::DirectoryPrepared, setup)?;
    validate_parent(setup)?;
    state::publish(&setup.temporary, &setup.path)?;
    state::sync_dir(&setup.parent)?;
    env.checkpoint(Boundary::DirectoryPublished, setup)?;
    check_root(setup)?;
    marker_matches(&setup.path, setup)?;
    setup.directory = Some(FileIdentity::read(&setup.path)?);
    setup.transition("publication", Transition::Complete)?;
    env.checkpoint(Boundary::PublicationSaved, setup)
}
fn git_ok(env: &Environment, path: &Path, args: &[&str]) -> Result<String, Error> {
    let output = env.processes.git(path, args)?;
    if !output.status.success() {
        return Err(Error::new(
            crate::report::ErrorCode::ToolFailed,
            "Git failed. Inspect the repository configuration and locks, then resume.",
        ));
    }
    Ok(output.stdout.trim_end_matches('\n').to_owned())
}
fn verify_git(setup: &Setup, env: &Environment) -> Result<(), Error> {
    check_root(setup)?;
    if !fs::symlink_metadata(setup.path.join(".git"))
        .map_err(|e| state::io_error(&e))?
        .is_dir()
    {
        return Err(state::conflict(
            "Setup requires an ordinary .git directory; linked worktrees are not owned.",
        ));
    }
    if setup.git_directory.is_none() {
        return Err(state::conflict(
            "Git intent has no durable directory ownership evidence. Preserve this directory; create a new project with a different name and copy your work there.",
        ));
    }
    if setup.git_directory.as_ref() != Some(&FileIdentity::read(&setup.path.join(".git"))?) {
        return Err(state::conflict(
            "Git directory device/inode changed; restore the original Git directory.",
        ));
    }
    state::plain_path(&setup.path.join(".git/config"))?;
    if git_ok(env, &setup.path, &["rev-parse", "--is-bare-repository"])? != "false"
        || Path::new(&git_ok(
            env,
            &setup.path,
            &["rev-parse", "--show-toplevel"],
        )?) != setup.path
    {
        return Err(state::conflict(
            "Git root or repository mode changed; restore the recorded ordinary worktree.",
        ));
    }
    let branch = env
        .processes
        .git(&setup.path, &["symbolic-ref", "--quiet", "HEAD"])?;
    if !branch.status.success()
        || Some(branch.stdout.trim_end_matches('\n'))
            != setup
                .branch
                .as_ref()
                .map(|b| format!("refs/heads/{b}"))
                .as_deref()
    {
        return Err(state::conflict(
            "Current branch differs from the recorded branch; restore it before resuming.",
        ));
    }
    Ok(())
}
#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
fn initialize_git(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    check_root(setup)?;
    let git_path = setup.path.join(".git");
    if setup.branch.is_none() {
        if state::exists(&git_path)? {
            return Err(state::conflict(
                "An unexpected .git directory appeared before Git initialization intent; preserve it and restore the recorded state.",
            ));
        }
        let output = env
            .processes
            .git(&setup.parent, &["config", "--get", "init.defaultBranch"])?;
        let branch = if output.status.success() {
            output.stdout.trim_end_matches('\n').to_owned()
        } else if output.status.code() == Some(1) {
            "main".into()
        } else {
            return Err(Error::new(
                crate::report::ErrorCode::ToolFailed,
                "Cannot read init.defaultBranch; fix Git configuration and resume.",
            ));
        };
        let valid = env
            .processes
            .git(&setup.parent, &["check-ref-format", "--branch", &branch])?;
        if !valid.status.success() {
            return Err(state::conflict(
                "Configured init.defaultBranch is not a valid branch.",
            ));
        }
        setup.branch = Some(branch);
        setup.transition("git", Transition::Intent)?;
    }
    if matches!(setup.transitions.get("git"), Some(Transition::Uncertain))
        && setup.git_directory.is_none()
    {
        return Err(state::conflict(
            "Git initialization has no durable directory ownership evidence. Preserve this directory and its contents; create a new project with a different name and copy your work there. This setup cannot safely adopt an unproven Git directory.",
        ));
    }
    if !state::exists(&git_path)? {
        if setup.complete("git") {
            return Err(state::conflict(
                "Recorded Git directory disappeared; restore it before resuming.",
            ));
        }
        marker_matches(&setup.path, setup)?;
        // Persist before launch so even SIGKILL or a failed readback leaves a
        // conservative record. Only verified, durable readback clears uncertainty.
        setup.transition("git", Transition::Uncertain)?;
        git_ok(
            env,
            &setup.path,
            &[
                "init",
                "--template=",
                "--initial-branch",
                setup
                    .branch
                    .as_deref()
                    .ok_or_else(|| state::conflict("Missing recorded branch."))?,
                ".",
            ],
        )?;
        state::sync_file(&git_path.join("HEAD"))?;
        state::sync_file(&git_path.join("config"))?;
        state::sync_dir(&git_path)?;
        state::sync_dir(&setup.path)?;
        setup.git_directory = Some(FileIdentity::read(&git_path)?);
        verify_git(setup, env)?;
        setup.transition("git", Transition::Complete)?;
        env.checkpoint(Boundary::GitCreated, setup)?;
    }
    verify_git(setup, env)?;
    setup.transition("git", Transition::Complete)?;
    let pointer = env
        .processes
        .git(&setup.path, &["config", "--local", "--get-all", POINTER])?;
    let expected = setup.journal();
    let expected = expected
        .to_str()
        .ok_or_else(|| state::conflict("Journal path is not UTF-8."))?;
    if pointer.status.code() == Some(1) {
        if setup.complete("pointer") {
            return Err(state::conflict(
                "Git-local setup pointer disappeared; restore it before resuming.",
            ));
        }
        marker_matches(&setup.path, setup)?;
        setup.transition("pointer", Transition::Intent)?;
        setup.transition("pointer", Transition::Uncertain)?;
        git_ok(env, &setup.path, &["config", "--local", POINTER, expected])?;
        state::sync_file(&git_path.join("config"))?;
        state::sync_dir(&git_path)?;
    } else if !pointer.status.success() || pointer.stdout.trim_end_matches('\n') != expected {
        return Err(state::conflict(
            "Git-local setup pointer conflicts with the recorded setup.",
        ));
    }
    verify_git(setup, env)?;
    if git_ok(
        env,
        &setup.path,
        &["config", "--local", "--get-all", POINTER],
    )? != expected
    {
        return Err(state::conflict(
            "Setup pointer changed during installation.",
        ));
    }
    setup.transition("pointer", Transition::Complete)?;
    env.checkpoint(Boundary::PointerInstalled, setup)?;
    check_root(setup)?;
    if state::exists(&setup.path.join(MARKER))? {
        marker_matches(&setup.path, setup)?;
        setup.transition("marker_removal", Transition::Intent)?;
        fs::remove_file(setup.path.join(MARKER)).map_err(|e| state::io_error(&e))?;
        state::sync_dir(&setup.path)?;
    }
    setup.transition("marker_removal", Transition::Complete)?;
    env.checkpoint(Boundary::MarkerRemoved, setup)
}
// A missing config key (exit 1) is distinct from failed or ambiguous readback.
fn read_pointer(root: &Path, env: &Environment) -> Result<Option<String>, Error> {
    let out = env
        .processes
        .git(root, &["config", "--local", "--null", "--get-all", POINTER])?;
    if out.status.code() == Some(1) && out.stdout.is_empty() {
        return Ok(None);
    }
    if out.status.success()
        && let Some(value) = out.stdout.strip_suffix('\0')
        && !value.is_empty()
        && !value.contains('\0')
    {
        return Ok(Some(value.to_owned()));
    }
    Err(state::conflict(
        "Cannot read one valid Git-local setup pointer; inspect weforge.operation and restore its single original value.",
    ))
}

fn adoption_topology(root: &Path, env: &Environment) -> Result<(String, Option<String>), Error> {
    let unsupported = || {
        Error::new(
            crate::report::ErrorCode::UnownedRepository,
            "Adoption requires an ordinary non-bare worktree with its own .git directory and named branch. Use an ordinary checkout on a named branch, then retry init.",
        )
    };
    state::plain_path(root)?;
    if !fs::symlink_metadata(root.join(".git"))
        .map_err(|e| state::io_error(&e))?
        .is_dir()
        || state::exists(&root.join(".git/commondir"))?
    {
        return Err(unsupported());
    }
    state::plain_path(&root.join(".git/config"))?;
    if git_ok(env, root, &["rev-parse", "--is-bare-repository"])? != "false"
        || Path::new(&git_ok(env, root, &["rev-parse", "--show-toplevel"])?) != root
    {
        return Err(unsupported());
    }
    for flag in ["--git-dir", "--git-common-dir"] {
        let path = git_ok(env, root, &["rev-parse", "--path-format=absolute", flag])?;
        if Path::new(&path) != root.join(".git") {
            return Err(unsupported());
        }
    }
    let out = env
        .processes
        .git(root, &["symbolic-ref", "--quiet", "HEAD"])?;
    let branch = out
        .stdout
        .trim_end_matches('\n')
        .strip_prefix("refs/heads/")
        .filter(|b| !b.is_empty())
        .ok_or_else(unsupported)?;
    if !out.status.success() {
        return Err(unsupported());
    }
    let head = env
        .processes
        .git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    let head = if head.status.success() {
        Some(head.stdout.trim_end_matches('\n').to_owned())
    } else if head.status.code() == Some(1) {
        let reference = format!("refs/heads/{branch}");
        let exists = env
            .processes
            .git(root, &["show-ref", "--verify", "--quiet", &reference])?;
        if exists.status.code() != Some(1) {
            return Err(state::conflict(
                "Cannot resolve the branch commit; restore a valid branch before adoption.",
            ));
        }
        None
    } else {
        return Err(state::conflict(
            "Cannot inspect starting HEAD; restore a valid branch before adoption.",
        ));
    };
    Ok((branch.into(), head))
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "the suffixes are Git configuration variable names, which git config prints in lowercase, not file extensions"
)]
fn reject_native_start(root: &Path, env: &Environment) -> Result<(), Error> {
    let out = env
        .processes
        .git(root, &["config", "--null", "--get-regexp", "^remote\\."])?;
    if out.status.code() == Some(1) && out.stdout.is_empty() {
        return Ok(());
    }
    if !out.status.success() {
        return Err(state::conflict(
            "Cannot inspect remote configuration; repair Git configuration before adoption.",
        ));
    }
    for entry in out.stdout.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').ok_or_else(|| {
            state::conflict(
                "Cannot parse remote configuration; inspect Git configuration before adoption.",
            )
        })?;
        if key.starts_with("remote.rad.")
            || ((key.ends_with(".url") || key.ends_with(".pushurl")) && value.starts_with("rad:"))
        {
            return Err(Error::new(
                crate::report::ErrorCode::UnownedRadicleRepository,
                "This worktree already has unrelated Radicle configuration. Preserve it and use its native workflow, or restore the intended non-Radicle configuration before adoption.",
            ));
        }
    }
    Ok(())
}

fn validate_adoption(setup: &Setup, env: &Environment) -> Result<(), Error> {
    verify_git(setup, env)?;
    adoption_topology(&setup.path, env).map_err(|error| {
        if error.code == crate::report::ErrorCode::UnownedRepository {
            state::conflict(
                "Adopted worktree topology changed; restore the recorded ordinary checkout and branch.",
            )
        } else {
            error
        }
    })?;
    crate::git::verify_starting_head(setup, env)
}

fn validate_adoption_pointer(setup: &Setup, env: &Environment) -> Result<Option<String>, Error> {
    let pointer = read_pointer(&setup.path, env)?;
    if pointer
        .as_deref()
        .is_some_and(|p| Some(p) != setup.journal().to_str())
        || (pointer.is_none() && setup.complete("pointer"))
    {
        return Err(state::conflict(
            "Git-local setup pointer changed or disappeared; restore weforge.operation to the recorded journal path before resuming init.",
        ));
    }
    Ok(pointer)
}

fn reconcile_adoption(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    validate_adoption(setup, env)?;
    radicle::reject_unrelated_setup(setup, env)?;
    if validate_adoption_pointer(setup, env)?.is_none() {
        setup.transition("pointer", Transition::Intent)?;
        let journal = setup.journal();
        let expected = journal
            .to_str()
            .ok_or_else(|| state::conflict("Journal path is not UTF-8."))?;
        git_ok(env, &setup.path, &["config", "--local", POINTER, expected])?;
        state::sync_file(&setup.path.join(".git/config"))?;
        state::sync_dir(&setup.path.join(".git"))?;
        env.checkpoint(Boundary::AdoptionPointerWritten, setup)?;
    }
    validate_adoption(setup, env)?;
    if read_pointer(&setup.path, env)?.as_deref() != setup.journal().to_str() {
        return Err(state::conflict(
            "Setup pointer changed during installation; restore its recorded journal path.",
        ));
    }
    setup.transition("pointer", Transition::Complete)?;
    setup.transition("adoption", Transition::Complete)?;
    env.checkpoint(Boundary::PointerInstalled, setup)
}

fn discover(cwd: &Path, home: &Path, env: &Environment) -> Result<(PathBuf, PathBuf), Error> {
    let inside = env
        .processes
        .git(cwd, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() || inside.stdout.trim() != "true" {
        return Err(Error::new(
            crate::report::ErrorCode::NotGit,
            "init requires a non-bare Git worktree. Use weforge new <name> --private to create one.",
        ));
    }
    let root = PathBuf::from(git_ok(env, cwd, &["rev-parse", "--show-toplevel"])?);
    state::plain_path(&root)?;
    let pointer = read_pointer(&root, env)?;
    let expected = state::journal_path(home, &root);
    if let Some(pointer) = &pointer {
        if Path::new(pointer) != expected {
            return Err(state::conflict(
                "Git-local pointer does not match this HOME and project path; restore the original location.",
            ));
        }
        if !state::exists(&expected)? {
            return Err(state::conflict(
                "Git-local pointer references a missing journal; restore the local recovery record.",
            ));
        }
    }
    if state::exists(&expected)? {
        let setup = state::load(&expected)?;
        if setup.home != home || setup.path != root {
            return Err(state::conflict(
                "Journal does not match this HOME and project path; restore the original record.",
            ));
        }
        if pointer.is_none() && setup.origin == Origin::Created {
            return Err(Error::new(
                crate::report::ErrorCode::UnownedRepository,
                "Created project has no local setup pointer; resume with weforge new from its recorded parent.",
            ));
        }
    } else {
        reject_native_start(&root, env)?;
    }

    Ok((root, expected))
}
pub(crate) fn prompt(env: &Environment, message: &str) -> Result<String, Error> {
    prompt_raw(env, message).map(|answer| answer.trim().to_owned())
}

fn prompt_raw(env: &Environment, message: &str) -> Result<String, Error> {
    conventions::output::stderr(message).map_err(|e| state::io_error(&e))?;
    let mut answer = Vec::new();
    loop {
        env.processes.check_cancelled()?;
        let stdin = std::io::stdin();
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        match rustix::event::poll(
            &mut [rustix::event::PollFd::new(
                &stdin,
                rustix::event::PollFlags::IN,
            )],
            Some(&timeout),
        ) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            Err(e) => return Err(state::errno_error(e)),
        }
        let mut byte = [0];
        // Read the descriptor directly: Stdin buffers ahead, which would make
        // poll miss an alias line already buffered after the visibility answer.
        let count = match rustix::io::read(&stdin, &mut byte) {
            Ok(count) => count,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(state::errno_error(e)),
        };
        if count == 0 {
            return Err(Error::new(
                crate::report::ErrorCode::InvalidInput,
                "Terminal input ended before a choice was supplied.",
            ));
        }
        if byte[0] == b'\n' {
            break;
        }
        answer.push(byte[0]);
    }
    String::from_utf8(answer).map_err(|_| {
        Error::new(
            crate::report::ErrorCode::InvalidInput,
            "Terminal input is not UTF-8.",
        )
    })
}

fn prompt_confirmed_passphrase(env: &Environment) -> Result<String, Error> {
    let first = hidden_prompt(env, "Enter key passphrase: ")?;
    let second = hidden_prompt(env, "Confirm key passphrase: ")?;
    if first.is_empty() {
        return Err(Error::new(
            crate::report::ErrorCode::CredentialRequired,
            "Protected identity creation requires a nonempty passphrase.",
        ));
    }
    if first != second {
        return Err(Error::new(
            crate::report::ErrorCode::CredentialRequired,
            "The key passphrase confirmation did not match.",
        ));
    }
    Ok(first)
}

fn hidden_prompt(env: &Environment, message: &str) -> Result<String, Error> {
    let stdin = std::io::stdin();
    let original = rustix::termios::tcgetattr(&stdin).map_err(state::errno_error)?;
    let mut hidden = original.clone();
    hidden.local_modes.remove(rustix::termios::LocalModes::ECHO);
    rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &hidden)
        .map_err(state::errno_error)?;
    let answer = prompt_raw(env, message);
    let restore =
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &original);
    let _ = conventions::output::stderr("\n");
    restore.map_err(state::errno_error)?;
    answer
}
