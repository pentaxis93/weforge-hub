//! Remove one repository from the `WeForge` seed without changing local state.

use conventions::Exit;
use std::{path::PathBuf, time::Instant};

use crate::{
    cli::RemoveRequest,
    radicle,
    registry::{self, flow, transport::Client},
    report::{Error, ErrorCode, Report, Resume},
    setup::{self, Environment},
};

#[derive(Debug)]
pub struct RemoveOutcome {
    pub report: Report,
    pub exit: Exit,
}

/// Run `weforge remove` for one repository.
///
/// # Errors
///
/// Returns `invalid-input` when confirmation is required without an interactive
/// terminal. Passes through RID, timeout and configuration validation errors,
/// checkout discovery errors, profile signing and HTTPS client preparation errors,
/// prompt errors, and registry lookup and removal errors (`public-unavailable`,
/// `tool-verification-failed`, `tool-failed`, `interrupted`, or signer errors).
pub fn run(request: &RemoveRequest, env: &mut Environment) -> Result<RemoveOutcome, Error> {
    env.seed_timeout = request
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
    let profile = setup::profile_path(env);
    let (rid, path, name) = match request.rid.as_deref() {
        Some(rid) => (canonical_rid(rid)?, None, None),
        None => checkout_repository(env, &profile)?,
    };
    let signer = radicle::profile_signer(&profile, env)?;
    let client = Client::new(&config)?;
    let status = flow::lookup(
        &client,
        &rid,
        &env.processes,
        Instant::now() + env.seed_timeout,
    )
    .map_err(|stop| removal_error(stop.into_error(), &rid, env, request.yes))?;
    if !status.registered && status.pending.is_none() {
        return Ok(not_registered(&rid, path));
    }
    if !request.yes {
        if !env.interactive || request.json {
            return Err(Error::new(
                ErrorCode::InvalidInput,
                format!("Removing a repository from the WeForge seed needs confirmation; rerun with --yes to remove {rid}."),
            ).with_rid(rid));
        }
        let suffix = name.map(|name| format!(" ({name})")).unwrap_or_default();
        // An unregistered repository with pending work is either awaiting
        // verification (it has `added_at`) or already losing the seed's copy,
        // through a removal or a rejected add's cleanup (it has none).
        let host = config.host();
        let (first_line, declined) = if status.registered {
            (
                format!(
                    "The WeForge seed ({host}) seeds {rid}{suffix} as a registered repository."
                ),
                format!("Nothing was sent; {rid} is still registered with the WeForge seed."),
            )
        } else if status.added_at.is_some() {
            (
                format!(
                    "The WeForge seed ({host}) has a registration of {rid}{suffix} in progress."
                ),
                format!("Nothing was sent; the WeForge seed's registration of {rid} is unchanged."),
            )
        } else {
            (
                format!("The WeForge seed ({host}) is already removing its copy of {rid}{suffix}."),
                format!("Nothing was sent; the WeForge seed is still removing its copy of {rid}."),
            )
        };
        let answer = setup::prompt(
            env,
            &format!(
                "{first_line}\nRemoving it deletes the seed's copy. People who clone through the seed will\nno longer find it there. Your local repository and copies on other Radicle\nnodes are not affected.\nRemove it from the seed? [y/N] ",
            ),
        )?;
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Ok(ready("cancelled", Exit::Failed, &rid, path, vec![declined]));
        }
    }
    let result = flow::remove(
        &client,
        &signer,
        &rid,
        status.registered,
        &env.processes,
        Instant::now() + env.seed_timeout,
    )
    .map_err(|error| removal_error(error, &rid, env, true))?;
    Ok(match result {
        flow::SeedRemoval::NotRegistered => not_registered(&rid, path),
        flow::SeedRemoval::Removed => ready(
            "removed",
            Exit::Done,
            &rid,
            path,
            vec![
                format!("The WeForge seed deleted its copy of {rid}."),
                "Your local repository and copies on other Radicle nodes are unchanged.".into(),
            ],
        ),
    })
}

/// `value` as a canonical `rad:z…` RID, or `invalid-input`.
pub(crate) fn canonical_rid(value: &str) -> Result<String, Error> {
    registry_api::canonical_rid(value)
        .map(|rid| rid.to_string())
        .ok_or_else(invalid_rid)
}

fn invalid_rid() -> Error {
    Error::new(
        ErrorCode::InvalidInput,
        "Repository ID must be a canonical rad:z… identifier.",
    )
}

/// The repository of the checkout around the current directory, from its
/// `rad` remote, and the checkout's root: `not-git` outside a Git worktree,
/// and `invalid-input` for a checkout without a Radicle remote. `command`
/// names the command in the messages, which suggest giving the ID instead.
pub(crate) fn checkout_rid(env: &Environment, command: &str) -> Result<(String, PathBuf), Error> {
    let root = env
        .processes
        .git(&env.cwd, &["rev-parse", "--show-toplevel"])?;
    if !root.status.success() {
        return Err(Error::new(
            ErrorCode::NotGit,
            format!(
                "weforge {command} needs a repository ID or a checkout of a Radicle repository."
            ),
        ));
    }
    let path = PathBuf::from(root.stdout.trim());
    let remote = env
        .processes
        .git(&path, &["config", "--get", "remote.rad.url"])?;
    if !remote.status.success() || remote.stdout.trim().is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidInput,
            format!(
                "This checkout has no Radicle remote (remote.rad.url). Run weforge {command} rad:… with the repository ID instead."
            ),
        ));
    }
    let url = remote.stdout.trim();
    let id = url
        .strip_prefix("rad://")
        .and_then(|rest| rest.split('/').next())
        .ok_or_else(invalid_rid)?;
    Ok((canonical_rid(&format!("rad:{id}"))?, path))
}

/// The checkout's repository, which `remove` signs for, so it must be in
/// the profile's storage.
fn checkout_repository(
    env: &Environment,
    profile: &std::path::Path,
) -> Result<(String, Option<PathBuf>, Option<String>), Error> {
    let (rid, path) = checkout_rid(env, "remove")?;
    let id = rid.trim_start_matches("rad:");
    if !profile.join("storage").join(id).is_dir() {
        return Err(Error::new(
            ErrorCode::InvalidInput,
            format!(
                "Repository {rid} is not in the Radicle profile at {}. Run weforge remove {rid} with the repository ID instead.",
                profile.display()
            ),
        ));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    Ok((rid, Some(path), name))
}

fn removal_error(error: Error, rid: &str, env: &Environment, yes: bool) -> Error {
    let error = error.with_rid(rid);
    if error.code == ErrorCode::ToolFailed {
        let mut argv = vec!["weforge".into(), "remove".into()];
        if yes {
            argv.push("--yes".into());
        }
        argv.push(rid.into());
        error.with_resume(Resume {
            cwd: env.cwd.clone(),
            argv,
        })
    } else {
        error
    }
}

fn not_registered(rid: &str, path: Option<PathBuf>) -> RemoveOutcome {
    ready(
        "not_registered",
        Exit::Done,
        rid,
        path,
        vec![format!(
            "{rid} is not registered with the WeForge seed; nothing was changed."
        )],
    )
}

fn ready(
    status: &str,
    exit: Exit,
    rid: &str,
    path: Option<PathBuf>,
    next_steps: Vec<String>,
) -> RemoveOutcome {
    RemoveOutcome {
        report: Report {
            schema_version: 1,
            status: status.into(),
            path,
            rid: Some(rid.into()),
            warnings: vec![],
            error: None,
            resume: None,
            next_steps,
            tools: vec![],
            artifact_downloads: None,
            registered: None,
            services: None,
            outcome: None,
        },
        exit,
    }
}
