//! Remove one repository from the `WeForge` seed without changing local state.

use std::{path::PathBuf, str::FromStr, time::Instant};

use crate::{
    cli::RemoveRequest,
    radicle,
    registry::{self, flow, transport::Client},
    report::{Error, ErrorCode, Report, Resume},
    setup::{self, Environment},
};
use ::radicle::identity::RepoId;

#[derive(Debug)]
pub struct RemoveOutcome {
    pub report: Report,
    pub exit: i32,
}

/// Run `weforge remove` for one repository.
///
/// # Errors
///
/// Returns `invalid_input` when confirmation is required without an interactive
/// terminal. Passes through RID, timeout and configuration validation errors,
/// checkout discovery errors, profile signing and HTTPS client preparation errors,
/// prompt errors, and registry lookup and removal errors (`public_unavailable`,
/// `tool_verification_failed`, `tool_failed`, `interrupted`, or signer errors).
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
    .map_err(|error| removal_error(error, &rid, env, request.yes))?;
    if !status.listed && status.pending.is_none() {
        return Ok(not_hosted(&rid, path));
    }
    if !request.yes {
        if !env.interactive || request.json {
            return Err(Error::new(
                ErrorCode::InvalidInput,
                format!("Removing a repository from the WeForge seed needs confirmation; rerun with --yes to remove {rid}."),
            ).with_rid(rid));
        }
        let suffix = name.map(|name| format!(" ({name})")).unwrap_or_default();
        let answer = setup::prompt(
            env,
            &format!(
                "The WeForge seed ({}) hosts {rid}{suffix}.\nRemoving it deletes the seed's copy. People who clone through the seed will\nno longer find it there. Your local repository and copies on other Radicle\nnodes are not affected.\nRemove it from the seed? [y/N] ",
                config.host(),
            ),
        )?;
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Ok(ready(
                "cancelled",
                1,
                &rid,
                path,
                vec![format!(
                    "Nothing was sent; the WeForge seed still hosts {rid}."
                )],
            ));
        }
    }
    let result = flow::remove(
        &client,
        &signer,
        &rid,
        status.listed,
        &env.processes,
        Instant::now() + env.seed_timeout,
    )
    .map_err(|error| removal_error(error, &rid, env, true))?;
    Ok(match result {
        flow::SeedRemoval::NotHosted => not_hosted(&rid, path),
        flow::SeedRemoval::Removed => ready(
            "removed",
            0,
            &rid,
            path,
            vec![
                format!("The WeForge seed deleted its copy of {rid}."),
                "Your local repository and copies on other Radicle nodes are unchanged.".into(),
            ],
        ),
    })
}

fn canonical_rid(value: &str) -> Result<String, Error> {
    let rid = RepoId::from_str(value).map_err(|_| invalid_rid())?;
    if rid.to_string() != value {
        return Err(invalid_rid());
    }
    Ok(value.to_owned())
}

fn invalid_rid() -> Error {
    Error::new(
        ErrorCode::InvalidInput,
        "Repository ID must be a canonical rad:z… identifier.",
    )
}

fn checkout_repository(
    env: &Environment,
    profile: &std::path::Path,
) -> Result<(String, Option<PathBuf>, Option<String>), Error> {
    let root = env
        .processes
        .git(&env.cwd, &["rev-parse", "--show-toplevel"])?;
    if !root.status.success() {
        return Err(Error::new(
            ErrorCode::NotGit,
            "weforge remove needs a repository ID or a checkout of a Radicle repository.",
        ));
    }
    let path = PathBuf::from(root.stdout.trim());
    let remote = env
        .processes
        .git(&path, &["config", "--get", "remote.rad.url"])?;
    if !remote.status.success() || remote.stdout.trim().is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidInput,
            "This checkout has no Radicle remote (remote.rad.url). Run weforge remove rad:… with the repository ID instead.",
        ));
    }
    let url = remote.stdout.trim();
    let id = url
        .strip_prefix("rad://")
        .and_then(|rest| rest.split('/').next())
        .ok_or_else(invalid_rid)?;
    let rid = canonical_rid(&format!("rad:{id}"))?;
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

fn not_hosted(rid: &str, path: Option<PathBuf>) -> RemoveOutcome {
    ready(
        "not_hosted",
        0,
        rid,
        path,
        vec![format!(
            "The WeForge seed does not host {rid}; nothing was changed."
        )],
    )
}

fn ready(
    status: &str,
    exit: i32,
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
            visibility: None,
            initial_commit: None,
            warnings: vec![],
            error: None,
            resume: None,
            next_steps,
            tools: vec![],
            artifact_downloads: None,
        },
        exit,
    }
}
