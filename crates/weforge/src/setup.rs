use crate::{
    cli::{Request, validate_alias, validate_name},
    process::Processes,
    radicle::{self, ProfileState, SignerState},
    report::{Ready, SetupError},
    state::{self, FileIdentity, Locks, MARKER, Operation, Origin, POINTER, Policy, Transition},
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
    SeedReceiptValidated,
    SeedReceiptSaved,
    ReadySaved,
}
pub type FaultHook = Box<dyn FnMut(Boundary, &Operation) -> Result<(), SetupError> + Send>;
pub struct Environment {
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub processes: Processes,
    pub interactive: bool,
    pub automated: bool,
    pub passphrase_present: bool,
    pub passphrase: Option<String>,
    pub host: Option<crate::platform::Host>,
    pub fault_hook: Option<FaultHook>,
    pub seed_config: Option<crate::seed::SeedConfig>,
    pub seed_config_path: Option<PathBuf>,
    pub seed_timeout: Duration,
}
impl Environment {
    /// Explicit HOME and child environment keep library callers/test fixtures isolated.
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
            seed_config: None,
            seed_config_path: None,
            seed_timeout: crate::seed::DEFAULT_TIMEOUT,
        }
    }
    pub(crate) fn checkpoint(&mut self, b: Boundary, op: &Operation) -> Result<(), SetupError> {
        self.processes.check_cancelled()?;
        if let Some(hook) = &mut self.fault_hook {
            hook(b, op)?;
        }
        self.processes.check_cancelled()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Ownership,
    Tools,
    Identity,
    Git,
    Node,
    Scaffold,
    Commit,
    Radicle,
    Verify,
}
/// Ordered setup stages; readiness requires native readback of every prerequisite.
pub const STAGES: &[Stage] = &[
    Stage::Ownership,
    Stage::Tools,
    Stage::Identity,
    Stage::Git,
    Stage::Node,
    Stage::Scaffold,
    Stage::Commit,
    Stage::Radicle,
    Stage::Verify,
];

pub fn run(mut request: Request, env: &mut Environment) -> Result<Ready, SetupError> {
    env.automated = request.json || !env.interactive;
    env.seed_timeout = request
        .timeout
        .as_deref()
        .map(crate::seed::parse_timeout)
        .transpose()?
        .unwrap_or(crate::seed::DEFAULT_TIMEOUT);
    if let Some(name) = &request.name {
        validate_name(name)?;
    }
    if let Some(alias) = &request.alias {
        validate_alias(alias)?;
    }
    state::plain_path(&env.cwd)?;
    let cwd = fs::canonicalize(&env.cwd).map_err(state::io_error)?;
    let home = fs::canonicalize(&env.home).map_err(state::io_error)?;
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
        let op = state::load(&journal)?;
        if op.origin == Origin::Adopted {
            return Err(state::conflict("This operation adopts an existing project; resume with weforge init from the project directory.").owned(&op));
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
            env.seed_config = Some(crate::seed::configured(
                env.seed_config_path.as_deref(),
                env.seed_config.as_ref(),
            )?);
        }
        if request.name.is_none() {
            let (branch, head) = adoption_topology(&target, env)?;
            validate_name(target.file_name().and_then(|s| s.to_str()).unwrap_or("")).map_err(|_| {
                SetupError::new(crate::report::ErrorCode::InvalidInput,
                    "The project basename is not a supported native project name. Move the project to a directory with a compatible name before adoption.")
            })?;
            adoption = Some(Operation::adopt(
                target.clone(),
                home.clone(),
                Policy::from_request(&request),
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
                return Err(SetupError::new(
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
                return Err(SetupError::new(
                    crate::report::ErrorCode::ChoiceConflict,
                    "Existing native identity protection is preserved and cannot be changed by this operation.",
                ));
            }
            request.alias = Some(profile.alias.clone());
            request.protect_key = Some(profile.encrypted);
        }
        if request.name.is_some() && state::exists(&target)? {
            return Err(SetupError::new(
                crate::report::ErrorCode::ExistingPath,
                format!(
                    "{} already exists and is not owned by this operation. Choose another project name.",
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
            SetupError::new(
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
                return Err(SetupError::new(
                    crate::report::ErrorCode::CredentialRequired,
                    "--protect-key requires a nonempty RAD_PASSPHRASE in automation.",
                ));
            }
        }
    }
    env.processes.check_cancelled()?;
    let _locks = acquire_locks(&home, &target)?;
    // Re-read only after acquiring both locks; a prior invocation may have finished.
    let mut op = if state::exists(&journal)? {
        state::load(&journal)?
    } else if let Some(mut op) = adoption {
        validate_adoption(&op, env)?;
        if read_pointer(&op.path, env)?.is_some() {
            return Err(state::conflict(
                "An operation pointer appeared before adoption; inspect it and restore the original configuration.",
            ));
        }
        reject_native_start(&op.path, env)?;
        op.policy = Policy::from_request(&request);
        if !op.policy.private {
            // The binding is part of the adopted operation's first durable
            // representation. A pre-pointer interruption must therefore resume
            // as public rather than leave a schema-1/2 operation to reinterpret.
            let config = env.seed_config.as_ref().ok_or_else(|| {
                SetupError::new(
                    crate::report::ErrorCode::MissingPrerequisite,
                    format!(
                        "{} must name an explicit development seed configuration file.",
                        crate::seed::CONFIG_ENV
                    ),
                )
            })?;
            op.set_public_seed(state::PublicSeedState {
                binding: config.binding.clone(),
                target: None,
                receipt: None,
            });
        }
        op.save()?;
        env.checkpoint(Boundary::AdoptionIntentSaved, &op)
            .map_err(|e| e.owned(&op))?;
        op
    } else {
        if state::exists(&target)? {
            return Err(SetupError::new(
                crate::report::ErrorCode::ExistingPath,
                "Target appeared before operation creation; choose another name.",
            ));
        }
        let mut op = Operation::new(
            cwd,
            request.name.clone().unwrap(),
            home.clone(),
            Policy::from_request(&request),
        )?;
        if !op.policy.private {
            let config = env.seed_config.as_ref().ok_or_else(|| {
                SetupError::new(
                    crate::report::ErrorCode::MissingPrerequisite,
                    format!(
                        "{} must name an explicit development seed configuration file.",
                        crate::seed::CONFIG_ENV
                    ),
                )
            })?;
            op.set_public_seed(state::PublicSeedState {
                binding: config.binding.clone(),
                target: None,
                receipt: None,
            });
        }
        op.transitions
            .insert("publication".into(), Transition::Intent);
        op.save()?;
        env.checkpoint(Boundary::IntentSaved, &op)
            .map_err(|e| e.owned(&op))?;
        op
    };
    if request.name.is_some() && op.origin == Origin::Adopted {
        return Err(state::conflict("This operation adopts an existing project; resume with weforge init from the project directory.").owned(&op));
    }
    if op.home != home || op.path != target {
        return Err(state::conflict(
            "Recorded HOME or project path changed; restore the original location.",
        )
        .owned(&op));
    }
    if op.origin == Origin::Adopted {
        validate_adoption(&op, env).map_err(|e| e.owned(&op))?;
        validate_adoption_pointer(&op, env).map_err(|e| e.owned(&op))?;
        radicle::reject_unrelated_setup(&op, env).map_err(|e| e.owned(&op))?;
    }
    op.policy.check(&request).map_err(|e| e.owned(&op))?;
    if !op.policy.private
        && op
            .public_seed
            .as_ref()
            .is_none_or(|seed| seed.receipt.is_none())
    {
        let config =
            crate::seed::configured(env.seed_config_path.as_deref(), env.seed_config.as_ref())
                .map_err(|e| e.owned(&op))?;
        let recorded = op
            .public_seed
            .as_ref()
            .ok_or_else(|| state::conflict("Public operation has no recorded seed binding."))?;
        if !config.binding_matches(&recorded.binding) {
            return Err(SetupError::new(crate::report::ErrorCode::ChoiceConflict,
                "Development seed configuration conflicts with the recorded public operation; restore the original endpoint or start a new project.").owned(&op));
        }
        env.seed_config = Some(config);
    }
    inspect_recorded_profile(&op, env).map_err(|e| e.owned(&op))?;
    op.update_node_policy(&request).map_err(|e| e.owned(&op))?;
    reconcile_locked(&mut op, env).map_err(|e| e.owned(&op))
}
fn acquire_locks(home: &Path, target: &Path) -> Result<Locks, SetupError> {
    Locks::acquire(home, target).map_err(|error| {
        // Atomic replacement permits a secure, read-only snapshot on contention.
        // If no valid matching record is readable, do not claim ownership.
        if error.code == "busy"
            && let Ok(op) = state::load(&state::journal_path(home, target))
            && op.home == home
            && op.path == target
        {
            return error.owned(&op);
        }
        error
    })
}
fn validate_environment(cwd: &Path, env: &Environment) -> Result<(), SetupError> {
    detect_host(cwd, env).map(|_| ())
}

fn detect_host(cwd: &Path, env: &Environment) -> Result<crate::platform::Host, SetupError> {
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

pub fn reconcile(op: &mut Operation, env: &mut Environment) -> Result<Ready, SetupError> {
    let home = fs::canonicalize(&env.home).map_err(state::io_error)?;
    let _locks = acquire_locks(&home, &op.path)?;
    let mut durable = state::load(&op.journal())?;
    if durable.id != op.id
        || durable.home != fs::canonicalize(&env.home).map_err(state::io_error)?
    {
        return Err(state::conflict(
            "Operation or HOME changed; restore the recorded state.",
        ));
    }
    inspect_recorded_profile(&durable, env).map_err(|e| e.owned(&durable))?;
    let result = reconcile_locked(&mut durable, env).map_err(|e| e.owned(&durable));
    *op = durable;
    result
}
fn reconcile_locked(op: &mut Operation, env: &mut Environment) -> Result<Ready, SetupError> {
    env.processes.check_cancelled()?;
    validate_parent(op)?;
    if op.origin == Origin::Adopted {
        reconcile_adoption(op, env)?;
    } else {
        publish_directory(op, env)?;
    }
    ensure_tools(op, env)?;
    crate::tools::configure_execution(&op.home, &op.tools, &mut env.processes)?;
    ensure_identity(op, env)?;
    if op.origin == Origin::Created {
        initialize_git(op, env)?;
    }
    radicle::reject_unrelated_setup(op, env)?;
    ensure_node(op, env)?;
    if !op.complete("ready") && !op.complete("local_ready") {
        crate::scaffold::ensure(op, env)?;
    }
    crate::git::ensure_commit(op, env)?;
    radicle::ensure_repository(op, env)?;
    // Read back all readiness prerequisites after the last native mutation.
    verify_git(op, env)?;
    crate::git::ensure_commit(op, env)?;
    inspect_recorded_profile(op, env)?;
    ensure_node(op, env)?;
    radicle::verify_repository(op, env)?;
    if op.policy.protect_key && !op.policy.no_startup {
        let warning = "Automatic startup is registered, but this protected profile requires you to start the node with its passphrase at each login. Supply RAD_PASSPHRASE only to that invocation of weforge node-runner --profile; it is never persisted.";
        if !op.warnings.iter().any(|w| w == warning) {
            op.warnings.push(warning.into());
        }
    }
    if !op.policy.private {
        let signer = ensure_public_local_ready(op, env)?;
        return confirm_public_seed(op, env, signer);
    }
    op.transition("ready", Transition::Complete)?;
    env.checkpoint(Boundary::ReadySaved, op)?;
    let mut next_steps = vec![
        format!(
            "cd {}",
            crate::report::shell_quote(&op.path.to_string_lossy())
        ),
        "rad .".into(),
    ];
    if op
        .scaffold
        .get("CONTRIBUTING.md")
        .is_some_and(|record| !record.skipped)
    {
        next_steps.push("Read CONTRIBUTING.md for the contribution workflow.".into());
    }
    next_steps.push("Run rad inspect --identity to inspect private access.".into());
    next_steps.push(if op.origin == Origin::Adopted {
        let destination = format!(
            "refs/heads/{}",
            op.branch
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
    Ok(Ready {
        schema_version: 1,
        status: "ready".into(),
        path: Some(op.path.clone()),
        rid: op.rid.clone(),
        visibility: Some("private".into()),
        initial_commit: op.initial_commit.clone(),
        warnings: op.warnings.clone(),
        error: None,
        resume: None,
        next_steps,
    })
}

struct PublicConfirmationPreparation {
    signer: Option<radicle::NativeSigner>,
    client: Option<crate::seed::PreparedSeedClient>,
    connection: Option<crate::node::PreparedSeedConnection>,
    receipt_evidence: radicle::SeedReceiptEvidence,
}

fn ensure_public_local_ready(
    op: &mut Operation,
    env: &mut Environment,
) -> Result<PublicConfirmationPreparation, SetupError> {
    env.processes.check_cancelled()?;
    let rid = op
        .rid
        .as_deref()
        .ok_or_else(|| state::conflict("Public readiness requires a recorded RID."))?;
    let did = op
        .did
        .as_deref()
        .and_then(|value| value.strip_prefix("did:key:"))
        .ok_or_else(|| state::conflict("Public readiness requires a canonical creator DID."))?;
    let branch = op
        .branch
        .as_deref()
        .ok_or_else(|| state::conflict("Public readiness requires a recorded branch."))?;
    let initial_commit = op
        .initial_commit
        .as_deref()
        .ok_or_else(|| state::conflict("Public readiness requires a recorded initial commit."))?;
    let tree = env
        .processes
        .git(&op.path, &["show", "-s", "--format=%T", initial_commit])?;
    if !tree.status.success() {
        return Err(state::conflict(
            "The recorded initial commit tree could not be read; preserve the original project before resuming.",
        ));
    }
    let initial_tree = tree.stdout.trim().to_owned();
    if !valid_object_id(&initial_tree) {
        return Err(state::conflict(
            "The recorded initial commit has an invalid tree; preserve the original project before resuming.",
        ));
    }
    let target = state::SeedTarget {
        rid: rid.to_owned(),
        creator_nid: did.to_owned(),
        branch: format!("refs/heads/{branch}"),
        initial_commit: initial_commit.to_owned(),
        initial_tree,
    };
    let (receiptless, receiver_nid, receiver_address, receipt) = {
        let seed = op
            .public_seed
            .as_ref()
            .ok_or_else(|| state::conflict("Public operation has no recorded seed state."))?;
        if let Some(recorded) = &seed.target
            && recorded != &target
        {
            return Err(state::conflict(
                "The immutable public initial target changed; restore the original project before resuming.",
            ));
        }
        (
            seed.receipt.is_none(),
            seed.binding.receiver_nid.clone(),
            seed.binding.receiver_address.clone(),
            seed.receipt.clone(),
        )
    };
    if !receiptless {
        if let Some(receipt) = &receipt {
            let evidence = radicle::prepare_seed_receipt_evidence(op)?;
            radicle::validate_seed_receipt_with(&evidence, receipt)?;
            return Ok(PublicConfirmationPreparation {
                signer: None,
                client: None,
                connection: None,
                receipt_evidence: evidence,
            });
        }
        return Err(state::conflict("Public receipt state is incomplete."));
    }

    // These checks can block on the native policy SQLite store, key unlock, or
    // config filesystem. They must finish before the service deadline exists.
    let signer = radicle::prepare_seed_signer(op, env)?;
    env.processes.check_cancelled()?;
    if !op.complete("seed_config") {
        op.transition("seed_config", Transition::Intent)?;
        env.checkpoint(Boundary::SeedConfigIntent, op)?;
    }
    let connection = crate::node::prepare_seed(
        op.profile
            .as_deref()
            .ok_or_else(|| state::conflict("Missing recorded native profile."))?,
        &target.rid,
        &receiver_nid,
        &receiver_address,
        &env.processes,
    )?;
    env.processes.check_cancelled()?;
    if !op.complete("seed_config") {
        op.transition("seed_config", Transition::Complete)?;
        env.checkpoint(Boundary::SeedConfigComplete, op)?;
    }

    let seed = op
        .public_seed
        .as_mut()
        .ok_or_else(|| state::conflict("Public operation has no recorded seed state."))?;
    if seed.target.is_none() {
        seed.target = Some(target);
    }
    if !op.complete("local_ready") {
        op.transition("local_ready", Transition::Complete)?;
        env.checkpoint(Boundary::ReadySaved, op)?;
    }
    // Root parsing, endpoint parsing and TLS configuration are all local work.
    // Do them before taking the confirmation deadline so it describes only the
    // bounded remote/control/signing phase.
    let config = env.seed_config.as_ref().ok_or_else(|| SetupError::new(
        crate::report::ErrorCode::MissingPrerequisite,
        "Public seed confirmation needs the recorded development seed configuration; local work remains usable, then resume.",
    ))?;
    let client = crate::seed::prepare(config)?;
    let receipt_evidence = radicle::prepare_seed_receipt_evidence(op)?;
    env.processes.check_cancelled()?;
    Ok(PublicConfirmationPreparation {
        signer: Some(signer),
        client: Some(client),
        connection: Some(connection),
        receipt_evidence,
    })
}

/// The public phase is intentionally foreground and single-operation. Local
/// readiness (including signer preparation) happens before this deadline; every
/// network request, native connection and retry thereafter shares it.
fn confirm_public_seed(
    op: &mut Operation,
    env: &mut Environment,
    preparation: PublicConfirmationPreparation,
) -> Result<Ready, SetupError> {
    let seed = op
        .public_seed
        .as_ref()
        .ok_or_else(|| state::conflict("Public operation has no recorded seed state."))?;
    let target = seed
        .target
        .clone()
        .ok_or_else(|| state::conflict("Public local readiness has no immutable target."))?;
    if let Some(receipt) = &seed.receipt {
        radicle::validate_seed_receipt_with(&preparation.receipt_evidence, receipt)?;
        if !op.complete("seed_receipt") {
            op.transition("seed_receipt", Transition::Complete)?;
            env.checkpoint(Boundary::SeedReceiptSaved, op)?;
        }
        if !op.complete("ready") {
            op.transition("ready", Transition::Complete)?;
            env.checkpoint(Boundary::ReadySaved, op)?;
        }
        return Ok(public_ready(op, true));
    }
    let client = preparation
        .client
        .as_ref()
        .ok_or_else(|| state::conflict("Public seed confirmation has no prepared TLS client."))?;
    let connection = preparation.connection.as_ref().ok_or_else(|| {
        state::conflict("Public seed confirmation has no prepared native connection.")
    })?;
    let deadline = std::time::Instant::now()
        .checked_add(env.seed_timeout)
        .ok_or_else(|| {
            SetupError::new(
                crate::report::ErrorCode::InvalidInput,
                "Seed confirmation timeout is too large.",
            )
        })?;
    let mut action = crate::seed::protocol::Action::Get;
    let mut need_connection = false;
    loop {
        env.processes.check_cancelled()?;
        if std::time::Instant::now() >= deadline {
            return Err(seed_incomplete(
                op,
                "Seed confirmation timed out; local public setup remains usable.",
            ));
        }
        // A lookup must precede any connection/inventory mutation. Later
        // retryable/uncertain outcomes always return here rather than replaying
        // Accept or Resume.
        if need_connection {
            match crate::node::connect_seed(connection, &env.processes, deadline) {
                Ok(()) => need_connection = false,
                Err(error) if crate::node::retryable_seed_connection(&error) => {
                    // Native control is independent of the authenticated
                    // service request. If a Session/Connect/readback or
                    // inventory exchange fails transiently, wait within the
                    // same absolute deadline and restart with Get so an
                    // uncertain mutation is never replayed blindly.
                    retry_wait(env, deadline, 0)?;
                    action = crate::seed::protocol::Action::Get;
                    need_connection = false;
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        match crate::seed::request_prepared(
            client,
            action,
            &target,
            preparation.signer.as_ref().ok_or_else(|| {
                state::conflict("Public seed confirmation lost its prepared native signer.")
            })?,
            &env.processes,
            deadline,
        ) {
            Ok(response) => {
                if let Some(receipt) = response.receipt {
                    let historical =
                        response.historical || action != crate::seed::protocol::Action::Resume;
                    save_receipt(op, env, &preparation.receipt_evidence, receipt)?;
                    op.transition("ready", Transition::Complete)?;
                    env.checkpoint(Boundary::ReadySaved, op)?;
                    return Ok(public_ready(op, historical));
                }
                if response.ok {
                    action = crate::seed::protocol::Action::Resume;
                    need_connection = true;
                    continue;
                }
                match response.remote_code.as_deref() {
                    // The service's recovery marker intentionally says not
                    // retryable, but a trusted lookup miss authorizes exactly
                    // one Accept of the frozen target.
                    Some("not-found") if action == crate::seed::protocol::Action::Get => {
                        action = crate::seed::protocol::Action::Accept;
                        need_connection = true;
                    }
                    _ if response.recovery.as_ref().is_some_and(|r| r.retryable) => {
                        retry_wait(
                            env,
                            deadline,
                            response.recovery.as_ref().map_or(0, |r| r.after_seconds),
                        )?;
                        action = crate::seed::protocol::Action::Get;
                    }
                    code => {
                        return Err(seed_incomplete(
                            op,
                            &format!(
                                "Seed service rejected the recorded operation{}; local public setup remains usable.",
                                code.map(|c| format!(" ({c})")).unwrap_or_default()
                            ),
                        ));
                    }
                }
            }
            Err(error) => {
                if uncertain_seed_request(&error) {
                    // Transport loss after an attempted mutation is uncertain:
                    // wait and look up instead of repeating a mutation.
                    retry_wait(env, deadline, 0)?;
                    action = crate::seed::protocol::Action::Get;
                } else {
                    return Err(error);
                }
            }
        }
    }
}

fn uncertain_seed_request(error: &SetupError) -> bool {
    error.code == crate::report::ErrorCode::ToolFailed
        && !error.message.starts_with("Native seed signer failure:")
}

fn retry_wait(
    env: &Environment,
    deadline: std::time::Instant,
    after_seconds: u64,
) -> Result<(), SetupError> {
    let wait =
        std::time::Duration::from_secs(after_seconds).max(std::time::Duration::from_millis(250));
    let until = std::time::Instant::now()
        + wait.min(deadline.saturating_duration_since(std::time::Instant::now()));
    while std::time::Instant::now() < until {
        env.processes.check_cancelled()?;
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    env.processes.check_cancelled()
}

fn save_receipt(
    op: &mut Operation,
    env: &mut Environment,
    evidence: &radicle::SeedReceiptEvidence,
    receipt: state::SeedReceipt,
) -> Result<(), SetupError> {
    radicle::validate_seed_receipt_with(evidence, &receipt)?;
    if let Some(first) = op
        .public_seed
        .as_ref()
        .and_then(|seed| seed.receipt.as_ref())
    {
        if first != &receipt {
            return Err(state::conflict(
                "The seed supplied a different receipt for this immutable public operation.",
            ));
        }
    } else {
        env.checkpoint(Boundary::SeedReceiptValidated, op)?;
        op.public_seed
            .as_mut()
            .ok_or_else(|| state::conflict("Public operation has no recorded seed state."))?
            .receipt = Some(receipt);
        op.transition("seed_receipt", Transition::Complete)?;
        env.checkpoint(Boundary::SeedReceiptSaved, op)?;
    }
    Ok(())
}

fn seed_incomplete(op: &Operation, message: &str) -> SetupError {
    let resume = match op.origin {
        Origin::Created => {
            "Resume with weforge new from the original parent or weforge init inside the owned project."
        }
        Origin::Adopted => "Resume with weforge init inside the adopted project.",
    };
    SetupError::new(
        crate::report::ErrorCode::ToolFailed,
        format!("{message} {resume}"),
    )
}

fn public_ready(op: &Operation, historical: bool) -> Ready {
    let mut next_steps = vec![
        format!(
            "cd {}",
            crate::report::shell_quote(&op.path.to_string_lossy())
        ),
        "rad .".into(),
    ];
    next_steps.push(if historical {
        "The selected seed already held the recorded initial state; its historical receipt was retained.".into()
    } else { "The selected seed received the recorded initial state.".into() });
    Ready {
        schema_version: 1,
        status: "ready".into(),
        path: Some(op.path.clone()),
        rid: op.rid.clone(),
        visibility: Some("public".into()),
        initial_commit: op.initial_commit.clone(),
        warnings: op.warnings.clone(),
        error: None,
        resume: None,
        next_steps,
    }
}

fn valid_object_id(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn profile_path(env: &Environment) -> PathBuf {
    env.processes
        .variables
        .get(std::ffi::OsStr::new("RAD_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| env.home.join(".radicle"))
}

fn inspect_recorded_profile(op: &Operation, env: &Environment) -> Result<(), SetupError> {
    match radicle::inspect_profile_with(
        &profile_path(env),
        env.passphrase.as_deref(),
        &env.processes,
    )? {
        ProfileState::Absent if op.complete("identity") => Err(state::conflict(
            "The recorded native identity disappeared; restore it before resuming.",
        )),
        ProfileState::Absent => Ok(()),
        ProfileState::Ready(info) => {
            if info.alias != op.policy.alias {
                return Err(state::conflict(
                    "Native identity alias differs from the recorded choice; restore it before resuming.",
                ));
            }
            if info.encrypted != op.policy.protect_key {
                return Err(state::conflict(
                    "Native identity protection differs from its recorded state.",
                ));
            }
            if op.did.as_ref().is_some_and(|did| did != &info.did) {
                return Err(state::conflict(
                    "Native identity DID differs from the recorded identity.",
                ));
            }
            if op.profile.as_ref().is_some_and(|path| path != &info.path) {
                return Err(state::conflict(
                    "Native profile path differs from the recorded identity.",
                ));
            }
            Ok(())
        }
    }
}

fn ensure_tools(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    let path = env
        .processes
        .variables
        .get(std::ffi::OsStr::new("PATH"))
        .cloned()
        .unwrap_or_default();
    let initial = match crate::tools::discover_on_path(&path, &env.processes) {
        Ok(toolset) => {
            op.tools = toolset.paths;
            return op.transition("tools", Transition::Complete);
        }
        Err(error) if error.code == "interrupted" => return Err(error),
        Err(error) => error,
    };
    if op.policy.no_install {
        return Err(SetupError::new(
            crate::report::ErrorCode::MissingPrerequisite,
            format!(
                "{} Automatic installation is disabled by --no-install.",
                initial.message
            ),
        ));
    }
    let system = match crate::tools::discover_system_on_path(&path, &env.processes) {
        Ok(system) => system,
        Err(error) if error.code == "interrupted" => return Err(error),
        Err(_) => {
            install_system_prerequisites(op, env, &path)?;
            crate::tools::discover_system_on_path(&path, &env.processes).map_err(|error| {
                SetupError::new(crate::report::ErrorCode::MissingPrerequisite,
                    format!(
                        "{} Run 'sudo apt-get install git openssh-client' as an administrator, then resume.",
                        error.message
                    ),
                )
            })?
        }
    };
    if let Ok(toolset) = crate::tools::discover_on_path(&path, &env.processes) {
        op.tools = toolset.paths;
        return op.transition("tools", Transition::Complete);
    }
    let target = detect_host(&op.path, env)?.target;
    match op.transitions.get("tools_install") {
        Some(Transition::Intent | Transition::Uncertain) => {
            match crate::tools::managed_target_state(&op.home, &target)? {
                Some(true) => {}
                Some(false) => {
                    return Err(state::conflict(
                        "Managed tool installation left an incomplete published target; preserve it and inspect its contents before resuming.",
                    ));
                }
                // No target was published. The installer verifies cached downloads
                // and reconciles only staging carrying this operation's marker.
                None => {}
            }
        }
        Some(Transition::Complete) => {}
        None => op.transition("tools_install", Transition::Intent)?,
    }
    if !op.complete("tools_install") {
        op.transition("tools_install", Transition::Intent)?;
    }
    let verifier = system
        .get("ssh-keygen")
        .ok_or_else(|| state::conflict("Validated signature verifier is missing."))?;
    let managed =
        crate::tools::install_managed_with(&op.home, &target, &op.id, verifier, &env.processes)?;
    let mut composed = managed.paths;
    composed.extend(system);
    let toolset = crate::tools::validate_composed(composed, &env.processes)?;
    op.tools = toolset.paths;
    op.transition("tools_install", Transition::Complete)?;
    op.transition("tools", Transition::Complete)
}

fn install_system_prerequisites(
    op: &mut Operation,
    env: &Environment,
    path: &std::ffi::OsStr,
) -> Result<(), SetupError> {
    if matches!(
        op.transitions.get("system_prerequisites"),
        Some(Transition::Intent | Transition::Uncertain)
    ) {
        if crate::tools::discover_system_on_path(path, &env.processes).is_ok() {
            return op.transition("system_prerequisites", Transition::Complete);
        }
        return Err(state::conflict(
            "System package installation has uncertain effects; inspect installed Git/OpenSSH packages before resuming.",
        ));
    }
    let host = detect_host(&op.path, env)?;
    let command = crate::platform::prerequisite_command(
        host.platform,
        unsafe { libc::geteuid() } == 0,
        env.automated,
    )?;
    op.transition("system_prerequisites", Transition::Intent)?;
    op.transition("system_prerequisites", Transition::Uncertain)?;
    let args: Vec<_> = command.args.iter().map(String::as_str).collect();
    let output = env.processes.execute(
        &op.parent,
        &command.program,
        &args,
        std::time::Duration::from_secs(300),
    )?;
    if !output.status.success() {
        return Err(SetupError::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "Prerequisite installation failed. Run 'sudo apt-get install git openssh-client' as an administrator, then resume.",
        ));
    }
    if command.completes_later {
        return Err(SetupError::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "Apple Command Line Tools installation was requested; finish the system dialog, then resume.",
        ));
    }
    crate::tools::discover_system_on_path(path, &env.processes).map_err(|error| {
        SetupError::new(
            crate::report::ErrorCode::MissingPrerequisite,
            format!(
                "Package installation returned success but Git/OpenSSH readback failed: {}",
                error.message
            ),
        )
    })?;
    op.transition("system_prerequisites", Transition::Complete)
}

fn ensure_identity(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    let path = profile_path(env);
    let observed = radicle::inspect_profile_with(&path, env.passphrase.as_deref(), &env.processes)?;
    let info = match observed {
        ProfileState::Ready(info) => info,
        ProfileState::Absent => {
            if op.complete("identity") {
                return Err(state::conflict(
                    "The recorded native identity disappeared; restore it before resuming.",
                ));
            }
            if matches!(
                op.transitions.get("identity"),
                Some(Transition::Intent | Transition::Uncertain)
            ) {
                return Err(state::conflict(
                    "Native identity creation has no trustworthy readback and will not be replayed automatically.",
                ));
            }
            if op.policy.protect_key && env.passphrase.is_none() {
                if env.interactive {
                    env.passphrase = Some(prompt_confirmed_passphrase(env)?);
                    env.passphrase_present = true;
                } else {
                    return Err(SetupError::new(
                        crate::report::ErrorCode::CredentialRequired,
                        "Protected identity creation requires RAD_PASSPHRASE in automation.",
                    ));
                }
            }
            let rad = op.tools.get("rad").cloned().ok_or_else(|| {
                state::conflict("Identity creation requires the recorded rad command.")
            })?;
            op.transition("identity", Transition::Intent)?;
            op.transition("identity", Transition::Uncertain)?;
            let creation = radicle::authenticate_new(
                &env.processes,
                &rad,
                &path,
                &op.policy.alias,
                op.policy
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
    if info.alias != op.policy.alias {
        return Err(state::conflict(
            "Native identity alias differs from the recorded choice; restore it before resuming.",
        ));
    }
    if info.encrypted != op.policy.protect_key {
        return Err(state::conflict(
            "Native identity protection differs from its recorded state.",
        ));
    }
    if op.did.as_ref().is_some_and(|did| did != &info.did) {
        return Err(state::conflict(
            "Native identity DID differs from the recorded identity.",
        ));
    }
    op.profile = Some(info.path);
    op.did = Some(info.did);
    op.transition("identity", Transition::Complete)
}

fn ensure_node(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    let rad = op
        .tools
        .get("rad")
        .cloned()
        .ok_or_else(|| state::conflict("Recorded Radicle command is missing."))?;
    let did = op
        .did
        .clone()
        .ok_or_else(|| state::conflict("Node stage requires the recorded native DID."))?;
    let profile = op
        .profile
        .clone()
        .ok_or_else(|| state::conflict("Node stage requires the recorded native profile."))?;
    let identity =
        radicle::inspect_profile_with(&profile, env.passphrase.as_deref(), &env.processes)?
            .ready()
            .ok_or_else(|| state::conflict("Native profile disappeared before node setup."))?;
    let mut observed = crate::node::probe(&env.processes, &rad, &profile, &did)?;
    let mut startup_pending = false;

    if !op.policy.no_startup {
        let executable = std::env::current_exe().map_err(state::io_error)?;
        let platform = detect_host(&op.path, env)?.platform;
        let registration = if platform == crate::platform::Platform::MacOs {
            crate::node::Registration::launchd(&op.home, &executable, &profile)?
        } else {
            crate::node::Registration::systemd(&op.home, &executable, &profile)?
        };
        crate::node::save_runner_tools(&op.home, &profile, &op.tools)?;
        let mut services = crate::node::NativeServices {
            processes: &env.processes,
        };
        if op.complete("startup") {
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
                return Err(SetupError::new(
                    crate::report::ErrorCode::StartupUnavailable,
                    "The user service manager is unavailable; enable it and resume, or explicitly resume with --no-startup or --external-node to journal that policy change.",
                ));
            }
            op.transition("startup", Transition::Intent)?;
            op.transition("startup", Transition::Uncertain)?;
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
                return Err(SetupError::new(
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
            op.transition("startup", Transition::Complete)?;
            startup_pending = false;
        }
    } else {
        op.transition("startup", Transition::Complete)?;
    }

    let node_signer = if identity.encrypted && env.passphrase.is_none() {
        SignerState::Locked
    } else {
        identity.signer
    };
    let action = crate::node::decide_node(observed, node_signer, op.policy.external_node)?;
    match action {
        crate::node::NodeAction::Reuse => {
            if matches!(
                op.transitions.get("node_start"),
                Some(Transition::Intent | Transition::Uncertain)
            ) {
                op.transition("node_start", Transition::Complete)?;
            }
        }
        crate::node::NodeAction::WaitForUnlock => {
            return Err(SetupError::new(
                crate::report::ErrorCode::UnlockRequired,
                "The protected node needs its passphrase. Supply RAD_PASSPHRASE for this invocation and resume; each login requires you to start the node with the passphrase.",
            ));
        }
        crate::node::NodeAction::Start => {
            if !op.policy.no_startup && env.passphrase.is_none() {
                return Err(SetupError::new(
                    crate::report::ErrorCode::NodeUnavailable,
                    "The activated node supervisor is registered, but the native node did not become healthy; inspect the supervisor before starting another process.",
                ));
            }
            if matches!(
                op.transitions.get("node_start"),
                Some(Transition::Intent | Transition::Uncertain)
            ) {
                return Err(state::conflict(
                    "Node start has no trustworthy completion evidence; inspect node status before resuming.",
                ));
            }
            op.transition("node_start", Transition::Intent)?;
            op.transition("node_start", Transition::Uncertain)?;
            if let Some(passphrase) = &env.passphrase {
                let node = op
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
                return Err(SetupError::new(
                    crate::report::ErrorCode::NodeUnavailable,
                    "The native Radicle node is not healthy after start.",
                ));
            }
            op.transition("node_start", Transition::Complete)?;
            if startup_pending {
                op.transition("startup", Transition::Complete)?;
            }
        }
    }
    op.transition("node", Transition::Complete)
}

fn poll_node(
    processes: &Processes,
    rad: &Path,
    profile: &Path,
    did: &str,
    signer: SignerState,
) -> Result<crate::node::NodeState, SetupError> {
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
fn validate_parent(op: &Operation) -> Result<(), SetupError> {
    state::plain_path(&op.parent)?;
    if fs::canonicalize(&op.parent).map_err(state::io_error)? != op.parent
        || FileIdentity::read(&op.parent)? != op.parent_identity
    {
        return Err(state::conflict(
            "Canonical parent was moved or replaced; restore the original directory.",
        ));
    }
    Ok(())
}
fn marker_matches(path: &Path, op: &Operation) -> Result<(), SetupError> {
    let mut file = state::secure_file(&path.join(MARKER))?;
    let mut marker = String::new();
    file.read_to_string(&mut marker).map_err(state::io_error)?;
    if marker != op.id {
        return Err(state::conflict(
            "Ownership marker differs; restore the original operation directory.",
        ));
    }
    Ok(())
}
fn check_root(op: &Operation) -> Result<(), SetupError> {
    validate_parent(op)?;
    state::plain_path(&op.path)?;
    let actual = FileIdentity::read(&op.path)?;
    if op.directory.as_ref().or(op.prepared_directory.as_ref()) != Some(&actual) {
        return Err(state::conflict(
            "Project device/inode changed; restore the original project directory.",
        ));
    }
    Ok(())
}
fn publish_directory(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    if state::exists(&op.path)? {
        check_root(op)?;
        if op.directory.is_none() {
            marker_matches(&op.path, op)?;
            op.directory = Some(FileIdentity::read(&op.path)?);
            op.transition("publication", Transition::Complete)?;
        }
        return Ok(());
    }
    if op.directory.is_some() {
        return Err(state::conflict(
            "Recorded project directory is missing; restore it before resuming.",
        ));
    }
    if !state::exists(&op.temporary)? {
        if op.prepared_directory.is_some() {
            return Err(state::conflict(
                "Prepared directory disappeared; restore it before resuming.",
            ));
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&op.temporary)
            .map_err(state::io_error)?;
        let marker = op.temporary.join(MARKER);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(marker)
            .map_err(state::io_error)?;
        file.write_all(op.id.as_bytes()).map_err(state::io_error)?;
        file.sync_all().map_err(state::io_error)?;
        state::sync_dir(&op.temporary)?;
        state::sync_dir(&op.parent)?;
    }
    marker_matches(&op.temporary, op)?;
    let actual = FileIdentity::read(&op.temporary)?;
    if op.prepared_directory.as_ref().is_some_and(|i| i != &actual) {
        return Err(state::conflict(
            "Prepared directory was replaced; restore its original inode.",
        ));
    }
    op.prepared_directory = Some(actual);
    op.save()?;
    env.checkpoint(Boundary::DirectoryPrepared, op)?;
    validate_parent(op)?;
    state::publish(&op.temporary, &op.path)?;
    state::sync_dir(&op.parent)?;
    env.checkpoint(Boundary::DirectoryPublished, op)?;
    check_root(op)?;
    marker_matches(&op.path, op)?;
    op.directory = Some(FileIdentity::read(&op.path)?);
    op.transition("publication", Transition::Complete)?;
    env.checkpoint(Boundary::PublicationSaved, op)
}
fn git_ok(env: &Environment, path: &Path, args: &[&str]) -> Result<String, SetupError> {
    let output = env.processes.git(path, args)?;
    if !output.status.success() {
        return Err(SetupError::new(
            crate::report::ErrorCode::ToolFailed,
            "Git failed. Inspect the repository configuration and locks, then resume.",
        ));
    }
    Ok(output.stdout.trim_end_matches('\n').to_owned())
}
fn verify_git(op: &Operation, env: &Environment) -> Result<(), SetupError> {
    check_root(op)?;
    if !fs::symlink_metadata(op.path.join(".git"))
        .map_err(state::io_error)?
        .is_dir()
    {
        return Err(state::conflict(
            "Setup requires an ordinary .git directory; linked worktrees are not owned.",
        ));
    }
    if op.git_directory.is_none() {
        return Err(state::conflict(
            "Git intent has no durable directory ownership evidence. Preserve this directory; create a new project with a different name and copy your work there.",
        ));
    }
    if op.git_directory.as_ref() != Some(&FileIdentity::read(&op.path.join(".git"))?) {
        return Err(state::conflict(
            "Git directory device/inode changed; restore the original Git directory.",
        ));
    }
    state::plain_path(&op.path.join(".git/config"))?;
    if git_ok(env, &op.path, &["rev-parse", "--is-bare-repository"])? != "false"
        || Path::new(&git_ok(env, &op.path, &["rev-parse", "--show-toplevel"])?) != op.path
    {
        return Err(state::conflict(
            "Git root or repository mode changed; restore the recorded ordinary worktree.",
        ));
    }
    let branch = env
        .processes
        .git(&op.path, &["symbolic-ref", "--quiet", "HEAD"])?;
    if !branch.status.success()
        || Some(branch.stdout.trim_end_matches('\n'))
            != op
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
fn initialize_git(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    check_root(op)?;
    let git_path = op.path.join(".git");
    if op.branch.is_none() {
        if state::exists(&git_path)? {
            return Err(state::conflict(
                "An unexpected .git directory appeared before Git initialization intent; preserve it and restore the recorded state.",
            ));
        }
        let output = env
            .processes
            .git(&op.parent, &["config", "--get", "init.defaultBranch"])?;
        let branch = if output.status.success() {
            output.stdout.trim_end_matches('\n').to_owned()
        } else if output.status.code() == Some(1) {
            "main".into()
        } else {
            return Err(SetupError::new(
                crate::report::ErrorCode::ToolFailed,
                "Cannot read init.defaultBranch; fix Git configuration and resume.",
            ));
        };
        let valid = env
            .processes
            .git(&op.parent, &["check-ref-format", "--branch", &branch])?;
        if !valid.status.success() {
            return Err(state::conflict(
                "Configured init.defaultBranch is not a valid branch.",
            ));
        }
        op.branch = Some(branch);
        op.transition("git", Transition::Intent)?;
    }
    if matches!(op.transitions.get("git"), Some(Transition::Uncertain))
        && op.git_directory.is_none()
    {
        return Err(state::conflict(
            "Git initialization has no durable directory ownership evidence. Preserve this directory and its contents; create a new project with a different name and copy your work there. This operation cannot safely adopt an unproven Git directory.",
        ));
    }
    if !state::exists(&git_path)? {
        if op.complete("git") {
            return Err(state::conflict(
                "Recorded Git directory disappeared; restore it before resuming.",
            ));
        }
        marker_matches(&op.path, op)?;
        // Persist before launch so even SIGKILL or a failed readback leaves a
        // conservative record. Only verified, durable readback clears uncertainty.
        op.transition("git", Transition::Uncertain)?;
        git_ok(
            env,
            &op.path,
            &[
                "init",
                "--template=",
                "--initial-branch",
                op.branch.as_deref().unwrap(),
                ".",
            ],
        )?;
        state::sync_file(&git_path.join("HEAD"))?;
        state::sync_file(&git_path.join("config"))?;
        state::sync_dir(&git_path)?;
        state::sync_dir(&op.path)?;
        op.git_directory = Some(FileIdentity::read(&git_path)?);
        verify_git(op, env)?;
        op.transition("git", Transition::Complete)?;
        env.checkpoint(Boundary::GitCreated, op)?;
    }
    verify_git(op, env)?;
    op.transition("git", Transition::Complete)?;
    let pointer = env
        .processes
        .git(&op.path, &["config", "--local", "--get-all", POINTER])?;
    let expected = op.journal();
    let expected = expected
        .to_str()
        .ok_or_else(|| state::conflict("Journal path is not UTF-8."))?;
    if pointer.status.code() == Some(1) {
        if op.complete("pointer") {
            return Err(state::conflict(
                "Git-local operation pointer disappeared; restore it before resuming.",
            ));
        }
        marker_matches(&op.path, op)?;
        op.transition("pointer", Transition::Intent)?;
        op.transition("pointer", Transition::Uncertain)?;
        git_ok(env, &op.path, &["config", "--local", POINTER, expected])?;
        state::sync_file(&git_path.join("config"))?;
        state::sync_dir(&git_path)?;
    } else if !pointer.status.success() || pointer.stdout.trim_end_matches('\n') != expected {
        return Err(state::conflict(
            "Git-local operation pointer conflicts with the recorded operation.",
        ));
    }
    verify_git(op, env)?;
    if git_ok(env, &op.path, &["config", "--local", "--get-all", POINTER])? != expected {
        return Err(state::conflict(
            "Operation pointer changed during installation.",
        ));
    }
    op.transition("pointer", Transition::Complete)?;
    env.checkpoint(Boundary::PointerInstalled, op)?;
    check_root(op)?;
    if state::exists(&op.path.join(MARKER))? {
        marker_matches(&op.path, op)?;
        op.transition("marker_removal", Transition::Intent)?;
        fs::remove_file(op.path.join(MARKER)).map_err(state::io_error)?;
        state::sync_dir(&op.path)?;
    }
    op.transition("marker_removal", Transition::Complete)?;
    env.checkpoint(Boundary::MarkerRemoved, op)
}
// A missing config key (exit 1) is distinct from failed or ambiguous readback.
fn read_pointer(root: &Path, env: &Environment) -> Result<Option<String>, SetupError> {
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
        "Cannot read one valid Git-local operation pointer; inspect weforge.operation and restore its single original value.",
    ))
}

fn adoption_topology(
    root: &Path,
    env: &Environment,
) -> Result<(String, Option<String>), SetupError> {
    let unsupported = || {
        SetupError::new(
            crate::report::ErrorCode::UnownedRepository,
            "Adoption requires an ordinary non-bare worktree with its own .git directory and named branch. Use an ordinary checkout on a named branch, then retry init.",
        )
    };
    state::plain_path(root)?;
    if !fs::symlink_metadata(root.join(".git"))
        .map_err(state::io_error)?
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

fn reject_native_start(root: &Path, env: &Environment) -> Result<(), SetupError> {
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
            return Err(SetupError::new(
                crate::report::ErrorCode::UnownedRadicleRepository,
                "This worktree already has unrelated Radicle configuration. Preserve it and use its native workflow, or restore the intended non-Radicle configuration before adoption.",
            ));
        }
    }
    Ok(())
}

fn validate_adoption(op: &Operation, env: &Environment) -> Result<(), SetupError> {
    verify_git(op, env)?;
    adoption_topology(&op.path, env).map_err(|error| {
        if error.code == crate::report::ErrorCode::UnownedRepository {
            state::conflict(
                "Adopted worktree topology changed; restore the recorded ordinary checkout and branch.",
            )
        } else {
            error
        }
    })?;
    crate::git::verify_starting_head(op, env)
}

fn validate_adoption_pointer(
    op: &Operation,
    env: &Environment,
) -> Result<Option<String>, SetupError> {
    let pointer = read_pointer(&op.path, env)?;
    if pointer
        .as_deref()
        .is_some_and(|p| Some(p) != op.journal().to_str())
        || (pointer.is_none() && op.complete("pointer"))
    {
        return Err(state::conflict(
            "Git-local operation pointer changed or disappeared; restore weforge.operation to the recorded journal path before resuming init.",
        ));
    }
    Ok(pointer)
}

fn reconcile_adoption(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    validate_adoption(op, env)?;
    radicle::reject_unrelated_setup(op, env)?;
    if validate_adoption_pointer(op, env)?.is_none() {
        op.transition("pointer", Transition::Intent)?;
        let journal = op.journal();
        let expected = journal
            .to_str()
            .ok_or_else(|| state::conflict("Journal path is not UTF-8."))?;
        git_ok(env, &op.path, &["config", "--local", POINTER, expected])?;
        state::sync_file(&op.path.join(".git/config"))?;
        state::sync_dir(&op.path.join(".git"))?;
        env.checkpoint(Boundary::AdoptionPointerWritten, op)?;
    }
    validate_adoption(op, env)?;
    if read_pointer(&op.path, env)?.as_deref() != op.journal().to_str() {
        return Err(state::conflict(
            "Operation pointer changed during installation; restore its recorded journal path.",
        ));
    }
    op.transition("pointer", Transition::Complete)?;
    op.transition("adoption", Transition::Complete)?;
    env.checkpoint(Boundary::PointerInstalled, op)
}

fn discover(cwd: &Path, home: &Path, env: &Environment) -> Result<(PathBuf, PathBuf), SetupError> {
    let inside = env
        .processes
        .git(cwd, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() || inside.stdout.trim() != "true" {
        return Err(SetupError::new(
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
        let op = state::load(&expected)?;
        if op.home != home || op.path != root {
            return Err(state::conflict(
                "Journal does not match this HOME and project path; restore the original record.",
            ));
        }
        if pointer.is_none() && op.origin == Origin::Created {
            return Err(SetupError::new(
                crate::report::ErrorCode::UnownedRepository,
                "Created project has no local operation pointer; resume with weforge new from its recorded parent.",
            ));
        }
    } else {
        reject_native_start(&root, env)?;
    }

    Ok((root, expected))
}
fn prompt(env: &Environment, message: &str) -> Result<String, SetupError> {
    prompt_raw(env, message).map(|answer| answer.trim().to_owned())
}

fn prompt_raw(env: &Environment, message: &str) -> Result<String, SetupError> {
    eprint!("{message}");
    std::io::stderr().flush().map_err(state::io_error)?;
    let mut answer = Vec::new();
    loop {
        env.processes.check_cancelled()?;
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut fd, 1, 100) };
        if result < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(state::io_error(e));
        }
        if result == 0 {
            continue;
        }
        let mut byte = [0];
        // Read the descriptor directly: Stdin buffers ahead, which would make
        // poll miss an alias line already buffered after the visibility answer.
        let count = unsafe { libc::read(libc::STDIN_FILENO, byte.as_mut_ptr().cast(), 1) };
        if count < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(state::io_error(error));
        }
        if count == 0 {
            return Err(SetupError::new(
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
        SetupError::new(
            crate::report::ErrorCode::InvalidInput,
            "Terminal input is not UTF-8.",
        )
    })
}

fn prompt_confirmed_passphrase(env: &Environment) -> Result<String, SetupError> {
    let first = hidden_prompt(env, "Enter key passphrase: ")?;
    let second = hidden_prompt(env, "Confirm key passphrase: ")?;
    if first.is_empty() {
        return Err(SetupError::new(
            crate::report::ErrorCode::CredentialRequired,
            "Protected identity creation requires a nonempty passphrase.",
        ));
    }
    if first != second {
        return Err(SetupError::new(
            crate::report::ErrorCode::CredentialRequired,
            "The key passphrase confirmation did not match.",
        ));
    }
    Ok(first)
}

fn hidden_prompt(env: &Environment, message: &str) -> Result<String, SetupError> {
    let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, original.as_mut_ptr()) } != 0 {
        return Err(state::io_error(std::io::Error::last_os_error()));
    }
    let original = unsafe { original.assume_init() };
    let mut hidden = unsafe { std::ptr::read(&original) };
    hidden.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &hidden) } != 0 {
        return Err(state::io_error(std::io::Error::last_os_error()));
    }
    let answer = prompt_raw(env, message);
    let restore = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original) };
    eprintln!();
    if restore != 0 {
        return Err(state::io_error(std::io::Error::last_os_error()));
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::uncertain_seed_request;
    use crate::report::{ErrorCode, SetupError};

    #[test]
    fn malformed_or_untrusted_response_stops_without_replaying_mutation() {
        let rejected = SetupError::new(
            ErrorCode::ToolVerificationFailed,
            "Seed TLS validation failed.",
        );
        // A rejected Accept has no recovery action: confirm_public_seed returns
        // it directly instead of spending retry time on Get/Accept again.
        assert!(!uncertain_seed_request(&rejected));
        assert!(uncertain_seed_request(&SetupError::new(
            ErrorCode::ToolFailed,
            "transport reset",
        )));
        assert!(!uncertain_seed_request(&SetupError::new(
            ErrorCode::ToolFailed,
            "Native seed signer failure: agent socket refused the request",
        )));
    }
}
