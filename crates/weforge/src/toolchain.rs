//! Ensure the toolchain: bring this user's tools in line with the embedded
//! manifest. It reuses what already satisfies the manifest, installs what is
//! missing and keeps no project state, so `weforge tools`, `new` and `init`
//! all run the same operation.
use crate::{
    cli::ToolsRequest,
    process::Processes,
    report::{Error, Report},
    setup::Environment,
    state,
    tools::{self, ARTIFACT_TOOLS, InstallOutcome, ToolchainManifest},
};
use conventions::Exit;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// The Radicle component and its system prerequisites, in report order.
const RADICLE_TOOLS: [&str; 5] = ["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Reused,
    Installed,
    Blocked,
}

/// One declared tool: what this run did with it and the path it resolved to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolEntry {
    pub name: String,
    pub outcome: ToolOutcome,
    pub path: Option<PathBuf>,
}

/// What a run reports besides the selected paths.
#[derive(Debug, Default)]
pub struct Toolchain {
    pub tools: Vec<ToolEntry>,
    pub warnings: Vec<String>,
}

/// `weforge tools`: install or repair the toolchain and report each tool.
///
/// # Errors
///
/// Returns `state-conflict` when HOME cannot be canonicalized and passes through
/// `interrupted` from toolchain convergence. Other convergence errors are returned
/// in the report with their exit status.
pub fn run(request: &ToolsRequest, env: &mut Environment) -> Result<(Report, Exit), Error> {
    env.automated = request.json || !env.interactive;
    let home = fs::canonicalize(&env.home).map_err(|e| state::io_error(&e))?;
    let mut toolchain = Toolchain::default();
    match ensure(env, &home, true, &mut toolchain) {
        Ok(_) => Ok((
            Report {
                schema_version: 1,
                status: "ready".into(),
                path: None,
                rid: None,
                visibility: None,
                initial_commit: None,
                warnings: toolchain.warnings,
                error: None,
                resume: None,
                next_steps: vec![
                    "Run weforge new <name>, or weforge init in an existing Git project, to set up an identity and the background services.".into(),
                ],
                tools: toolchain.tools,
                artifact_downloads: None,
                outcome: None,
            },
            Exit::Done,
        )),
        Err(error) if error.code == "interrupted" => Err(error),
        Err(error) => {
            let mut report = error.report();
            report.warnings.extend(toolchain.warnings);
            report.tools = toolchain.tools;
            Ok((report, error.exit()))
        }
    }
}

#[derive(Default)]
struct Selection {
    paths: BTreeMap<String, PathBuf>,
    installed: BTreeSet<String>,
}

/// Converge the required tools using the embedded manifest.
///
/// # Errors
///
/// Passes through manifest errors (`tool-verification-failed`) and `ensure_with`
/// errors from tool discovery, installation, validation and locking.
pub fn ensure(
    env: &Environment,
    home: &Path,
    allow_install: bool,
    report: &mut Toolchain,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    ensure_with(&tools::manifest()?, env, home, allow_install, report)
}

/// Converge the required tools and record their outcomes.
///
/// # Errors
///
/// Passes through convergence errors: `missing-prerequisite` when required tools are
/// absent and installation is disabled, tool discovery, installation and validation
/// errors, lock errors (`busy`, `state-conflict`, `unsupported-environment`) and
/// cancellation (`interrupted`).
pub fn ensure_with(
    manifest: &ToolchainManifest,
    env: &Environment,
    home: &Path,
    allow_install: bool,
    report: &mut Toolchain,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    let mut selection = Selection::default();
    let result = converge(
        manifest,
        env,
        home,
        allow_install,
        &mut selection,
        &mut report.warnings,
    );
    let resolved = result.as_ref().map_or(&selection.paths, |paths| paths);
    for name in RADICLE_TOOLS.into_iter().chain(ARTIFACT_TOOLS) {
        let path = resolved.get(name).cloned();
        let outcome = match &path {
            None => ToolOutcome::Blocked,
            Some(_) if selection.installed.contains(name) => ToolOutcome::Installed,
            Some(_) => ToolOutcome::Reused,
        };
        report.tools.push(ToolEntry {
            name: name.to_owned(),
            outcome,
            path,
        });
    }
    result
}

fn converge(
    manifest: &ToolchainManifest,
    env: &Environment,
    home: &Path,
    allow_install: bool,
    selection: &mut Selection,
    warnings: &mut Vec<String>,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    let processes = &env.processes;
    let path = processes
        .variables
        .get(OsStr::new("PATH"))
        .cloned()
        .unwrap_or_default();
    let radicle_missing = match tools::discover_on_path(&path, processes) {
        Ok(toolset) => {
            selection.paths.extend(toolset.paths);
            None
        }
        Err(error) if error.code == "interrupted" => return Err(error),
        Err(error) => {
            match tools::discover_system_on_path(&path, processes) {
                Ok(system) => selection.paths.extend(system),
                Err(error) if error.code == "interrupted" => return Err(error),
                Err(_) => {}
            }
            Some(error)
        }
    };
    let accepted = &manifest.artifact_tools.accepted_versions;
    let pair = tools::discover_artifact_on_path(&path, accepted, processes)?;
    let artifact_missing = pair.is_none();
    selection.paths.extend(pair.unwrap_or_default());
    if radicle_missing.is_some() || artifact_missing {
        if !allow_install {
            let mut problems: Vec<_> = radicle_missing
                .iter()
                .map(|error| error.message.clone())
                .collect();
            if artifact_missing {
                problems.push(format!(
                    "Radicle artifact tools: no directory on PATH holds rad-artifact and rad-artifact-node at an accepted version ({}).",
                    accepted.join(", ")
                ));
            }
            let mut error = Error::new(
                crate::report::ErrorCode::MissingPrerequisite,
                format!(
                    "{} Automatic installation is disabled by --no-install.",
                    problems.join(" ")
                ),
            );
            error.recovery =
                "Run weforge tools to install the verified toolchain, or put compatible tools on PATH, then rerun.".into();
            return Err(error);
        }
        let _lock = state::toolchain_lock(home, processes, env.toolchain_wait)?;
        tools::remove_interrupted_staging(home, manifest)?;
        if radicle_missing.is_some() {
            install_radicle(env, home, &path, selection)?;
        }
        if artifact_missing {
            install_artifact_tools(manifest, env, home, selection, warnings)?;
        }
    }
    let paths = tools::validate_composed_with(&selection.paths, accepted, processes)?.paths;
    if let Some(warning) = shadowing(&path, &paths["rad-artifact"], processes)? {
        warnings.push(warning);
    }
    Ok(paths)
}

fn install_radicle(
    env: &Environment,
    home: &Path,
    path: &OsStr,
    selection: &mut Selection,
) -> Result<(), Error> {
    let processes = &env.processes;
    let system = match tools::discover_system_on_path(path, processes) {
        Ok(system) => system,
        Err(error) if error.code == "interrupted" => return Err(error),
        Err(_) => {
            let system = install_system_prerequisites(env, path)?;
            selection
                .installed
                .extend(["git".to_owned(), "ssh-keygen".to_owned()]);
            system
        }
    };
    selection.paths.extend(system.clone());
    match tools::discover_on_path(path, processes) {
        Ok(toolset) => {
            selection.paths.extend(toolset.paths);
            return Ok(());
        }
        Err(error) if error.code == "interrupted" => return Err(error),
        Err(_) => {}
    }
    let target = crate::setup::detect_host(&env.cwd, env)?.target;
    let verifier = system
        .get("ssh-keygen")
        .ok_or_else(|| state::conflict("Validated signature verifier is missing."))?;
    let (toolset, outcome) = tools::install_managed_with(home, &target, verifier, processes)?;
    if outcome == InstallOutcome::Installed {
        selection
            .installed
            .extend(["rad", "radicle-node", "git-remote-rad"].map(String::from));
    }
    selection.paths.extend(toolset.paths);
    Ok(())
}

fn install_system_prerequisites(
    env: &Environment,
    path: &OsStr,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    let host = crate::setup::detect_host(&env.cwd, env)?;
    let command = crate::platform::prerequisite_command(
        host.platform,
        rustix::process::geteuid().is_root(),
        env.automated,
    )?;
    let args: Vec<_> = command.args.iter().map(String::as_str).collect();
    let output =
        env.processes
            .execute(&env.cwd, &command.program, &args, Duration::from_secs(300))?;
    if !output.status.success() {
        return Err(Error::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "Prerequisite installation failed. Run 'sudo apt-get install git openssh-client' as an administrator, then rerun.",
        ));
    }
    if command.completes_later {
        return Err(Error::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "Apple Command Line Tools installation was requested; finish the system dialog, then rerun.",
        ));
    }
    tools::discover_system_on_path(path, &env.processes).map_err(|error| {
        Error::new(
            crate::report::ErrorCode::MissingPrerequisite,
            format!(
                "Package installation returned success but Git/OpenSSH readback failed: {}",
                error.message
            ),
        )
    })
}

fn install_artifact_tools(
    manifest: &ToolchainManifest,
    env: &Environment,
    home: &Path,
    selection: &mut Selection,
    warnings: &mut Vec<String>,
) -> Result<(), Error> {
    let target = crate::setup::detect_host(&env.cwd, env)?.target;
    let install = tools::install_artifact_tools_with(
        home,
        &manifest.artifact_tools,
        &target,
        &env.processes,
    )?;
    if install.outcome == InstallOutcome::Installed {
        selection.installed.extend(ARTIFACT_TOOLS.map(String::from));
    }
    for occupied in &install.preserved {
        let name = occupied
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        if let Some(managed) = install.paths.get(name) {
            warnings.push(format!(
                "{} already exists and was not replaced; WeForge uses {}.",
                occupied.display(),
                managed.display()
            ));
        }
    }
    selection.paths.extend(install.paths);
    Ok(())
}

/// `rad artifact` in the user's shell runs the first `rad-artifact` on their
/// PATH. Name it when it is not the one `WeForge` selected.
fn shadowing(
    path: &OsStr,
    selected: &Path,
    processes: &Processes,
) -> Result<Option<String>, Error> {
    let first = std::env::split_paths(path)
        .map(|directory| directory.join("rad-artifact"))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        });
    let Some(first) = first else {
        return Ok(Some(
            "rad-artifact is not on PATH, so rad artifact does not work in your shell; add ~/.local/bin to PATH.".into(),
        ));
    };
    if fs::canonicalize(&first).ok().as_deref() == Some(selected) {
        return Ok(None);
    }
    let version = tools::artifact_version("rad-artifact", &first, processes)?.map_or_else(
        || "unknown version".to_owned(),
        |version| format!("version {version}"),
    );
    Ok(Some(format!(
        "rad artifact in your shell runs {} ({version}), not {}, which WeForge selected. Put ~/.local/bin earlier on PATH or remove the other copy.",
        first.display(),
        selected.display()
    )))
}
