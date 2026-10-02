use crate::{process::Processes, report::Error, state};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ToolchainManifest {
    pub version: String,
    pub commit: String,
    pub fetched: String,
    pub signers: Vec<ManifestSigner>,
    pub artifacts: Vec<ManifestArtifact>,
    pub artifact_tools: ArtifactToolsManifest,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ManifestSigner {
    pub name: String,
    pub key: String,
    pub fingerprint: String,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ManifestArtifact {
    pub target: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ArtifactToolsManifest {
    pub version: String,
    pub accepted_versions: Vec<String>,
    pub radicle_crate: String,
    pub source: ArtifactSource,
    pub targets: Vec<ArtifactTarget>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ArtifactSource {
    pub repository: String,
    pub tag: String,
    pub commit: String,
    pub release: String,
    pub delegate: String,
    pub fetched: String,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ArtifactTarget {
    pub target: String,
    pub binaries: Vec<ArtifactBinary>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ArtifactBinary {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub cid: String,
}

/// Read the embedded toolchain manifest.
///
/// # Errors
///
/// Returns `tool_verification_failed` when the embedded manifest cannot be
/// deserialized.
pub fn manifest() -> Result<ToolchainManifest, Error> {
    serde_json::from_str(include_str!("../assets/toolchains/radicle.json")).map_err(|_| {
        Error::new(
            crate::report::ErrorCode::ToolVerificationFailed,
            "Invalid embedded toolchain manifest.",
        )
    })
}

pub const ARTIFACT_TOOLS: [&str; 2] = ["rad-artifact", "rad-artifact-node"];

/// Marks a published managed toolchain; only its presence is checked.
const INSTALL_MARKER: &str = ".weforge-operation";

#[derive(Debug)]
pub struct Toolset {
    pub version: String,
    pub paths: BTreeMap<String, PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed,
    Reused,
}

/// Discover and validate the native tools in one bin directory.
///
/// # Errors
///
/// Passes through composed tool validation errors (`missing_prerequisite`,
/// `interrupted`).
pub fn discover(bin: &Path) -> Result<Toolset, Error> {
    let paths = ["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"]
        .into_iter()
        .map(|name| (name.to_owned(), bin.join(name)))
        .collect();
    let processes = Processes::new(Path::new("/tmp"));
    validate_composed(&paths, &processes)
}

/// Discover and validate the native tools on the supplied PATH.
///
/// # Errors
///
/// Passes through discovery and composed tool validation errors
/// (`missing_prerequisite`, `interrupted`).
pub fn discover_on_path(path: &OsStr, processes: &Processes) -> Result<Toolset, Error> {
    let paths = discover_named_on_path(
        path,
        &["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"],
        processes,
    )?;
    validate_composed(&paths, processes)
}

pub(crate) fn discover_git(path: &OsStr, processes: &Processes) -> Result<PathBuf, Error> {
    discover_named_on_path(path, &["git"], processes)?
        .remove("git")
        .ok_or_else(|| missing_tools(&["git: missing from PATH".into()]))
}

pub(crate) fn discover_system_on_path(
    path: &OsStr,
    processes: &Processes,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    discover_named_on_path(path, &["git", "ssh-keygen"], processes)
}

fn discover_named_on_path(
    path: &OsStr,
    names: &[&str],
    processes: &Processes,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    let directories: Vec<_> = std::env::split_paths(path).collect();
    let mut paths = BTreeMap::new();
    let mut problems = Vec::new();
    for name in names {
        let mut problem = format!("{name}: missing from PATH");
        let mut found = None;
        for candidate in directories.iter().map(|directory| directory.join(name)) {
            if !candidate.is_file() {
                continue;
            }
            match probe_tool(name, &candidate, processes) {
                Ok((path, _)) => {
                    found = Some(path);
                    break;
                }
                Err(error) if error.code == "interrupted" => return Err(error),
                Err(error) => problem = format!("{name}: {}", error.message),
            }
        }
        if let Some(found) = found {
            paths.insert((*name).to_owned(), found);
        } else {
            problems.push(problem);
        }
    }
    if problems.is_empty() {
        Ok(paths)
    } else {
        Err(missing_tools(&problems))
    }
}

/// Validate the composed native toolset and optional artifact tools.
///
/// # Errors
///
/// Passes through manifest errors (`tool_verification_failed`) when artifact tools
/// are selected, and composed validation errors (`missing_prerequisite`,
/// `interrupted`) for absent, incompatible or unusable tools.
pub fn validate_composed(
    candidates: &BTreeMap<String, PathBuf>,
    processes: &Processes,
) -> Result<Toolset, Error> {
    let accepted = if ARTIFACT_TOOLS
        .iter()
        .any(|name| candidates.contains_key(*name))
    {
        manifest()?.artifact_tools.accepted_versions
    } else {
        Vec::new()
    };
    validate_composed_with(candidates, &accepted, processes)
}

pub(crate) fn validate_composed_with(
    candidates: &BTreeMap<String, PathBuf>,
    accepted: &[String],
    processes: &Processes,
) -> Result<Toolset, Error> {
    let mut paths = BTreeMap::new();
    let mut versions = Vec::new();
    let mut problems = Vec::new();
    for name in ["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"] {
        let Some(path) = candidates.get(name) else {
            problems.push(format!("{name}: missing from the composed toolset"));
            continue;
        };
        match probe_tool(name, path, processes) {
            Ok((absolute, version)) => {
                if let Some(version) = version {
                    versions.push((name, version));
                }
                paths.insert(name.to_owned(), absolute);
            }
            Err(error) if error.code == "interrupted" => return Err(error),
            Err(error) => problems.push(format!("{name}: {}", error.message)),
        }
    }
    if versions.len() == 3
        && versions
            .iter()
            .any(|(_, version)| version != &versions[0].1)
    {
        problems.push("Radicle components are not a compatible version set".into());
    }
    if ARTIFACT_TOOLS
        .iter()
        .any(|name| candidates.contains_key(*name))
    {
        let mut artifact_versions = Vec::new();
        for name in ARTIFACT_TOOLS {
            let Some(path) = candidates.get(name) else {
                problems.push(format!("{name}: missing from the composed toolset"));
                continue;
            };
            match probe_tool(name, path, processes) {
                Ok((absolute, version)) => {
                    let version = version.unwrap_or_default();
                    if !accepted.contains(&version) {
                        problems.push(format!(
                            "{name}: version {version} is not an accepted radicle-artifact version ({})",
                            accepted.join(", ")
                        ));
                    }
                    artifact_versions.push(version);
                    paths.insert(name.to_owned(), absolute);
                }
                Err(error) if error.code == "interrupted" => return Err(error),
                Err(error) => problems.push(format!("{name}: {}", error.message)),
            }
        }
        if artifact_versions.len() == 2 && artifact_versions[0] != artifact_versions[1] {
            problems.push("rad-artifact and rad-artifact-node are not the same version".into());
        }
    }
    if !problems.is_empty() {
        return Err(missing_tools(&problems));
    }
    Ok(Toolset {
        version: versions[0].1.clone(),
        paths,
    })
}

fn probe_tool(
    name: &str,
    path: &Path,
    processes: &Processes,
) -> Result<(PathBuf, Option<String>), Error> {
    let invalid = |detail: &str| Error::new(crate::report::ErrorCode::MissingPrerequisite, detail);
    let metadata = fs::metadata(path).map_err(|_| invalid("missing"))?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(invalid("not executable"));
    }
    let absolute = fs::canonicalize(path).map_err(|_| invalid("cannot be canonicalized"))?;
    let program = absolute
        .to_str()
        .ok_or_else(|| invalid("path is not UTF-8"))?;
    if name == "ssh-keygen" {
        let output = processes.execute(
            absolute.parent().unwrap_or(Path::new("/")),
            program,
            &[
                "-Y",
                "check-novalidate",
                "-n",
                "file",
                "-s",
                "/definitely/missing/weforge-signature",
            ],
            Duration::from_secs(10),
        )?;
        if !output.status.success() && output.status.code() != Some(255) {
            return Err(invalid(
                "does not provide OpenSSH -Y signature verification",
            ));
        }
        return Ok((absolute, None));
    }
    let output = processes.execute(
        absolute.parent().unwrap_or(Path::new("/")),
        program,
        &["--version"],
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        return Err(invalid("did not answer its version probe"));
    }
    if name == "git" {
        let version = numeric_version(&output.stdout)
            .ok_or_else(|| invalid("returned an unsupported version"))?;
        if version.0 < 2 || version.0 == 2 && version.1 < 34 {
            return Err(invalid("Git 2.34 or newer is required"));
        }
        Ok((absolute, None))
    } else if ARTIFACT_TOOLS.contains(&name) {
        let (major, minor, patch_version) = numeric_version(&output.stdout)
            .ok_or_else(|| invalid("returned an unsupported version"))?;
        Ok((absolute, Some(format!("{major}.{minor}.{patch_version}"))))
    } else {
        let version = radicle_version(&output.stdout)
            .ok_or_else(|| invalid("returned a Radicle version outside 1.10.2/1.10.3"))?;
        Ok((absolute, Some(version)))
    }
}

/// The version a `rad-artifact` or `rad-artifact-node` reports, or `None`
/// when it does not answer like one.
pub(crate) fn artifact_version(
    name: &str,
    path: &Path,
    processes: &Processes,
) -> Result<Option<String>, Error> {
    match probe_tool(name, path, processes) {
        Ok((_, version)) => Ok(version),
        Err(error) if error.code == "interrupted" => Err(error),
        Err(_) => Ok(None),
    }
}

/// The first accepted `rad-artifact` on `path` whose own directory also
/// holds an accepted `rad-artifact-node` of the same version. `rad-artifact`
/// looks for its daemon beside itself first, so a split pair could run
/// mismatched binaries. Incompatible copies are skipped, never replaced.
///
/// # Errors
///
/// Passes through `interrupted` from tool probes. Other probe failures skip the
/// candidate, and no matching pair returns `Ok(None)`.
pub fn discover_artifact_on_path(
    path: &OsStr,
    accepted: &[String],
    processes: &Processes,
) -> Result<Option<BTreeMap<String, PathBuf>>, Error> {
    for directory in std::env::split_paths(path) {
        let candidate = directory.join("rad-artifact");
        if !candidate.is_file() {
            continue;
        }
        let (cli, version) = match probe_tool("rad-artifact", &candidate, processes) {
            Ok((cli, Some(version))) if accepted.contains(&version) => (cli, version),
            Err(error) if error.code == "interrupted" => return Err(error),
            Ok(_) | Err(_) => continue,
        };
        let Some(daemon) = cli.parent().map(|parent| parent.join("rad-artifact-node")) else {
            continue;
        };
        if !daemon.is_file() {
            continue;
        }
        match probe_tool("rad-artifact-node", &daemon, processes) {
            Ok((daemon, Some(daemon_version))) if daemon_version == version => {
                return Ok(Some(BTreeMap::from([
                    ("rad-artifact".to_owned(), cli),
                    ("rad-artifact-node".to_owned(), daemon),
                ])));
            }
            Err(error) if error.code == "interrupted" => return Err(error),
            _ => {}
        }
    }
    Ok(None)
}

fn missing_tools(problems: &[String]) -> Error {
    Error::new(
        crate::report::ErrorCode::MissingPrerequisite,
        format!(
            "Required toolset is incomplete or incompatible: {}.",
            problems.join("; ")
        ),
    )
}

fn numeric_version(text: &str) -> Option<(u32, u32, u32)> {
    text.split_whitespace().find_map(|word| {
        let mut parts = word.trim_start_matches('v').split('.');
        Some((
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts
                .next()
                .unwrap_or("0")
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse()
                .ok()?,
        ))
    })
}

fn radicle_version(text: &str) -> Option<String> {
    let (major, minor, patch) = numeric_version(text)?;
    matches!((major, minor, patch), (1, 10, 2 | 3)).then(|| format!("{major}.{minor}.{patch}"))
}

/// Verify an archive signature against the allowed signing keys.
///
/// # Errors
///
/// Returns `tool_verification_failed` for an empty key set, a non-UTF-8 verifier
/// path or an unsuccessful verification command, and `state_conflict` for filesystem
/// failures or non-UTF-8 signer or signature paths. Passes through native process
/// execution errors.
pub fn verify_signature_with(
    archive: &Path,
    signature: &Path,
    keys: &[String],
    verifier: &Path,
    processes: &Processes,
) -> Result<(), Error> {
    if keys.is_empty() {
        return Err(verification_error());
    }
    let temp = tempfile::Builder::new()
        .prefix("weforge-signers-")
        .tempdir_in(archive.parent().unwrap_or_else(|| Path::new("/tmp")))
        .map_err(|e| state::io_error(&e))?;
    let allowed = temp.path().join("allowed_signers");
    let mut contents = String::new();
    // Writing to a String cannot fail.
    for key in keys {
        let _ = writeln!(contents, "radicle {key}");
    }
    fs::write(&allowed, contents).map_err(|e| state::io_error(&e))?;
    fs::set_permissions(&allowed, fs::Permissions::from_mode(0o600))
        .map_err(|e| state::io_error(&e))?;
    let allowed = allowed
        .to_str()
        .ok_or_else(|| state::conflict("Signer path is not UTF-8."))?;
    let signature = signature
        .to_str()
        .ok_or_else(|| state::conflict("Signature path is not UTF-8."))?;
    let verifier = verifier.to_str().ok_or_else(verification_error)?;
    let output = processes.execute_with_stdin_file(
        archive.parent().unwrap_or(Path::new("/tmp")),
        verifier,
        &[
            "-Y", "verify", "-f", allowed, "-I", "radicle", "-n", "file", "-s", signature,
        ],
        Duration::from_secs(30),
        archive,
    )?;
    output
        .status
        .success()
        .then_some(())
        .ok_or_else(verification_error)
}

#[derive(Clone, Copy, Debug)]
pub struct DownloadPolicy {
    pub attempt_timeout: Duration,
}

impl Default for DownloadPolicy {
    fn default() -> Self {
        Self {
            attempt_timeout: Duration::from_secs(300),
        }
    }
}

/// Download a pinned artifact with a bounded response size.
///
/// # Errors
///
/// Returns `tool_failed` when HTTPS initialization, the request or response reading
/// fails; `tool_verification_failed` when the response exceeds the size limit; and
/// `state_conflict` for filesystem failures or a destination without a parent.
/// Passes through cancellation (`interrupted`) and directory sync errors
/// (`state_conflict`).
pub fn fetch_with_policy(
    url: &str,
    destination: &Path,
    limit: usize,
    policy: DownloadPolicy,
    processes: &Processes,
) -> Result<(), Error> {
    processes.check_cancelled()?;
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .timeout(policy.attempt_timeout)
        .build()
        .map_err(|_| {
            Error::new(
                crate::report::ErrorCode::ToolFailed,
                "Could not initialize the HTTPS client.",
            )
        })?;
    let mut response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|_| {
            Error::new(
                crate::report::ErrorCode::ToolFailed,
                "Pinned Radicle download failed; check HTTPS connectivity and resume.",
            )
        })?;
    let partial = destination.with_extension("part");
    if partial.exists() {
        fs::remove_file(&partial).map_err(|e| state::io_error(&e))?;
    }
    let result = (|| {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)
            .map_err(|e| state::io_error(&e))?;
        let mut total = 0usize;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            processes.check_cancelled()?;
            let count = response.read(&mut buffer).map_err(|_| {
                Error::new(
                    crate::report::ErrorCode::ToolFailed,
                    "Pinned Radicle download was interrupted; resume to retry it.",
                )
            })?;
            if count == 0 {
                break;
            }
            total = total.saturating_add(count);
            if total > limit {
                return Err(verification_error());
            }
            output
                .write_all(&buffer[..count])
                .map_err(|e| state::io_error(&e))?;
        }
        output.sync_all().map_err(|e| state::io_error(&e))?;
        drop(output);
        fs::rename(&partial, destination).map_err(|e| state::io_error(&e))?;
        state::sync_dir(
            destination
                .parent()
                .ok_or_else(|| state::conflict("Download destination has no parent directory."))?,
        )
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// A staging directory beside `target`. It is dot-prefixed so
/// `remove_interrupted_staging` recognises what an interrupted run left.
fn staging_path(target: &Path) -> Result<PathBuf, Error> {
    let parent = target
        .parent()
        .ok_or_else(|| state::conflict("Toolchain has no parent."))?;
    let leaf = target
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| state::conflict("Toolchain path is not UTF-8."))?;
    Ok(parent.join(format!(".{leaf}.weforge-staging")))
}

fn interrupted_staging() -> Error {
    state::conflict(
        "An interrupted toolchain installation left staging behind; run weforge tools to remove it and install again.",
    )
}

/// Install or validate reuse of a managed archive without replacing user files.
///
/// # Errors
///
/// Returns `tool_verification_failed` for an incomplete managed install, and
/// `state_conflict` for unrelated or partial targets, missing parent paths,
/// interrupted staging, filesystem failures or a target appearing during
/// installation. Passes through archive extraction, install validation, publication
/// and sync errors.
pub fn install_archive(archive: &Path, target: &Path) -> Result<InstallOutcome, Error> {
    if state::exists(target)? {
        if !complete_install(target) {
            if target.join(INSTALL_MARKER).is_file() {
                return Err(verification_error());
            }
            return Err(state::conflict(
                "A partial or unrelated toolchain occupies the managed install path; preserve it and choose recovery explicitly.",
            ));
        }
        validate_install(archive, target)?;
        return Ok(InstallOutcome::Reused);
    }
    let parent = target
        .parent()
        .ok_or_else(|| state::conflict("Toolchain has no parent."))?;
    fs::create_dir_all(parent).map_err(|e| state::io_error(&e))?;
    let staging = staging_path(target)?;
    if state::exists(&staging)? {
        return Err(interrupted_staging());
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(|e| state::io_error(&e))?;
    let staged = (|| {
        fs::write(staging.join(INSTALL_MARKER), "weforge").map_err(|e| state::io_error(&e))?;
        extract_safe(archive, &staging)?;
        if !complete_install(&staging) {
            return Err(verification_error());
        }
        validate_install(archive, &staging)
    })();
    if let Err(error) = staged {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    if state::exists(target)? {
        return Err(state::conflict(
            "Toolchain target appeared during installation.",
        ));
    }
    state::publish(&staging, target)?;
    state::sync_dir(parent)?;
    Ok(InstallOutcome::Installed)
}

/// Link each command into `user_bin` unless the name is taken. A link to the
/// same file is kept; anything else is preserved and returned.
pub(crate) fn expose_commands(
    bin: &Path,
    user_bin: &Path,
    names: &[&str],
) -> Result<Vec<PathBuf>, Error> {
    fs::create_dir_all(user_bin).map_err(|e| state::io_error(&e))?;
    let mut preserved = Vec::new();
    for name in names {
        let source = fs::canonicalize(bin.join(name)).map_err(|e| state::io_error(&e))?;
        let link = user_bin.join(name);
        match fs::symlink_metadata(&link) {
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    && fs::read_link(&link).map_err(|e| state::io_error(&e))? == source => {}
            Ok(_) => preserved.push(link),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::os::unix::fs::symlink(&source, &link).map_err(|e| state::io_error(&e))?;
            }
            Err(error) => return Err(state::io_error(&error)),
        }
    }
    state::sync_dir(user_bin)?;
    Ok(preserved)
}

/// Expose the managed Radicle commands in the user bin directory.
///
/// # Errors
///
/// Returns `state_conflict` when an existing command or link is preserved instead of
/// replaced. Passes through command exposure errors (`state_conflict`).
pub fn expose(toolchain: &Path, user_bin: &Path) -> Result<(), Error> {
    let preserved = expose_commands(
        &toolchain.join("bin"),
        user_bin,
        &["rad", "radicle-node", "git-remote-rad"],
    )?;
    match preserved.first() {
        None => Ok(()),
        Some(link) if fs::symlink_metadata(link).is_ok_and(|m| m.file_type().is_symlink()) => {
            Err(state::conflict(
                "A user-visible Radicle link points elsewhere; preserve it and adjust PATH explicitly.",
            ))
        }
        Some(_) => Err(state::conflict(
            "A user-visible Radicle command already exists; it was not overwritten. Adjust PATH explicitly.",
        )),
    }
}

/// Download, verify and install the pinned Radicle bundle.
///
/// # Errors
///
/// Returns `unsupported_environment` when no pinned bundle matches the target, and
/// `state_conflict` for filesystem failures. Passes through manifest, download,
/// digest, signature, archive installation and command exposure errors.
pub fn install_managed_with(
    home: &Path,
    target_name: &str,
    verifier: &Path,
    processes: &Processes,
) -> Result<(Toolset, InstallOutcome), Error> {
    let manifest = manifest()?;
    let artifact = manifest
        .artifacts
        .iter()
        .find(|artifact| artifact.target == target_name)
        .ok_or_else(|| {
            Error::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                format!("No pinned Radicle bundle exists for {target_name}."),
            )
        })?;
    let cache = home.join(".cache/weforge/downloads/radicle/1.10.3");
    fs::create_dir_all(&cache).map_err(|e| state::io_error(&e))?;
    let archive = cache.join(format!("radicle-1.10.3-{target_name}.tar.xz"));
    let signature = archive.with_extension("xz.sig");
    if !archive.is_file() || verify_sha256(&archive, &artifact.sha256).is_err() {
        fetch_with_policy(
            &artifact.url,
            &archive,
            128 * 1024 * 1024,
            DownloadPolicy::default(),
            processes,
        )?;
    }
    let signature_url = format!("{}.sig", artifact.url);
    if !signature.is_file() {
        fetch_with_policy(
            &signature_url,
            &signature,
            64 * 1024,
            DownloadPolicy::default(),
            processes,
        )?;
    }
    verify_sha256(&archive, &artifact.sha256)?;
    let keys: Vec<_> = manifest
        .signers
        .iter()
        .map(|signer| signer.key.clone())
        .collect();
    verify_signature_with(&archive, &signature, &keys, verifier, processes)?;
    let target = home
        .join(".local/share/weforge/toolchains/radicle/1.10.3")
        .join(target_name);
    let outcome = install_archive(&archive, &target)?;
    expose(&target, &home.join(".local/bin"))?;
    let mut paths = BTreeMap::new();
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        paths.insert(
            name.into(),
            fs::canonicalize(target.join("bin").join(name)).map_err(|e| state::io_error(&e))?,
        );
    }
    Ok((
        Toolset {
            version: manifest.version,
            paths,
        },
        outcome,
    ))
}

#[derive(Debug)]
pub struct ArtifactInstall {
    pub paths: BTreeMap<String, PathBuf>,
    pub outcome: InstallOutcome,
    /// User-visible commands that already existed and were left alone.
    pub preserved: Vec<PathBuf>,
}

/// Install or reuse the pinned artifact tools for `target_name`. A published
/// target is reused only if its binaries still match the pins; nothing is
/// made executable before its download matches.
///
/// # Errors
///
/// Returns `unsupported_environment` when no pinned target exists,
/// `tool_verification_failed` when a required binary is missing or a copied digest
/// differs, and `state_conflict` for interrupted staging or filesystem failures.
/// Passes through target verification, download, publication, sync and command
/// exposure errors.
pub fn install_artifact_tools_with(
    home: &Path,
    tools: &ArtifactToolsManifest,
    target_name: &str,
    processes: &Processes,
) -> Result<ArtifactInstall, Error> {
    let pinned = tools
        .targets
        .iter()
        .find(|target| target.target == target_name)
        .ok_or_else(|| {
            Error::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                format!("No pinned Radicle artifact tools exist for {target_name}."),
            )
        })?;
    let binaries = ARTIFACT_TOOLS
        .iter()
        .map(|name| {
            pinned
                .binaries
                .iter()
                .find(|binary| binary.name == *name)
                .ok_or_else(artifact_verification_error)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let versions = home
        .join(".local/share/weforge/toolchains/radicle-artifact")
        .join(&tools.version);
    let target = versions.join(target_name);
    let outcome = if state::exists(&target)? {
        verify_artifact_target(&target, &binaries)?;
        InstallOutcome::Reused
    } else {
        let downloads = download_artifact_tools(home, &tools.version, &binaries, processes)?;
        fs::create_dir_all(&versions).map_err(|e| state::io_error(&e))?;
        let staging = staging_path(&target)?;
        if state::exists(&staging)? {
            return Err(interrupted_staging());
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(|e| state::io_error(&e))?;
        let staged = (|| {
            fs::write(staging.join(INSTALL_MARKER), "weforge").map_err(|e| state::io_error(&e))?;
            let bin = staging.join("bin");
            fs::DirBuilder::new()
                .mode(0o755)
                .create(&bin)
                .map_err(|e| state::io_error(&e))?;
            for (binary, download) in binaries.iter().zip(&downloads) {
                let destination = bin.join(&binary.name);
                fs::copy(download, &destination).map_err(|e| state::io_error(&e))?;
                verify_sha256(&destination, &binary.sha256)
                    .map_err(|_| artifact_verification_error())?;
                fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))
                    .map_err(|e| state::io_error(&e))?;
                state::sync_file(&destination)?;
            }
            state::sync_dir(&bin)?;
            state::sync_dir(&staging)
        })();
        if let Err(error) = staged {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        state::publish(&staging, &target)?;
        state::sync_dir(&versions)?;
        InstallOutcome::Installed
    };
    let bin = target.join("bin");
    let preserved = expose_commands(&bin, &home.join(".local/bin"), &ARTIFACT_TOOLS)?;
    let mut paths = BTreeMap::new();
    for name in ARTIFACT_TOOLS {
        paths.insert(
            name.to_owned(),
            fs::canonicalize(bin.join(name)).map_err(|e| state::io_error(&e))?,
        );
    }
    Ok(ArtifactInstall {
        paths,
        outcome,
        preserved,
    })
}

/// Cached downloads that match their pins, fetching any that are missing or
/// do not match. A cached file that fails its pin is removed first.
fn download_artifact_tools(
    home: &Path,
    version: &str,
    binaries: &[&ArtifactBinary],
    processes: &Processes,
) -> Result<Vec<PathBuf>, Error> {
    let cache = home
        .join(".cache/weforge/downloads/radicle-artifact")
        .join(version);
    fs::create_dir_all(&cache).map_err(|e| state::io_error(&e))?;
    let mut downloads = Vec::new();
    for binary in binaries {
        let file = binary
            .url
            .rsplit('/')
            .next()
            .filter(|file| !file.is_empty() && *file != "." && *file != "..")
            .ok_or_else(artifact_verification_error)?;
        let download = cache.join(file);
        if download.is_file() && verify_sha256(&download, &binary.sha256).is_err() {
            fs::remove_file(&download).map_err(|e| state::io_error(&e))?;
        }
        if !download.is_file() {
            fetch_with_policy(
                &binary.url,
                &download,
                64 * 1024 * 1024,
                DownloadPolicy::default(),
                processes,
            )
            .map_err(|error| {
                if error.code == "tool_verification_failed" {
                    artifact_verification_error()
                } else {
                    error
                }
            })?;
        }
        if verify_sha256(&download, &binary.sha256).is_err() {
            let _ = fs::remove_file(&download);
            return Err(artifact_verification_error());
        }
        downloads.push(download);
    }
    Ok(downloads)
}

fn verify_artifact_target(target: &Path, binaries: &[&ArtifactBinary]) -> Result<(), Error> {
    if !target.join(INSTALL_MARKER).is_file() {
        return Err(state::conflict(
            "A partial or unrelated toolchain occupies the managed artifact tools path; preserve it and choose recovery explicitly.",
        ));
    }
    for binary in binaries {
        let path = target.join("bin").join(&binary.name);
        let metadata = fs::symlink_metadata(&path).map_err(|_| artifact_verification_error())?;
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o777 != 0o755
            || verify_sha256(&path, &binary.sha256).is_err()
        {
            return Err(artifact_verification_error());
        }
    }
    Ok(())
}

/// Whether a name is one of `WeForge`'s temporary layout or toolchain staging directories.
fn is_weforge_staging_name(name: &OsStr) -> bool {
    const LAYOUT_PREFIX: &[u8] = b".weforge-layout-";
    let name = name.as_encoded_bytes();
    if let Some(suffix) = name.strip_prefix(LAYOUT_PREFIX) {
        return !suffix.is_empty();
    }

    if !name.starts_with(b".") {
        return false;
    }
    let separator = b".weforge-";
    let Some(offset) = name[1..]
        .windows(separator.len())
        .position(|part| part == separator)
    else {
        return false;
    };
    let leaf_end = 1 + offset;
    let leaf = &name[1..leaf_end];
    let suffix = &name[leaf_end + separator.len()..];
    !leaf.is_empty() && !leaf.starts_with(b"weforge-") && !suffix.is_empty()
}

/// Remove `WeForge` staging and layout directories directly inside each managed
/// version directory. Only names matching `is_weforge_staging_name` and real
/// directories are removed; symlinks and files are never touched. Call while
/// holding the toolchain lock.
///
/// # Errors
///
/// Returns `state_conflict` when directory enumeration, metadata inspection or
/// removal fails. Passes through directory sync errors (`state_conflict`).
pub fn remove_interrupted_staging(home: &Path, manifest: &ToolchainManifest) -> Result<(), Error> {
    let root = home.join(".local/share/weforge/toolchains");
    for versions in [
        root.join("radicle").join(&manifest.version),
        root.join("radicle-artifact")
            .join(&manifest.artifact_tools.version),
    ] {
        let entries = match fs::read_dir(&versions) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(state::io_error(&error)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| state::io_error(&e))?;
            if !is_weforge_staging_name(&entry.file_name()) {
                continue;
            }
            let path = entry.path();
            if fs::symlink_metadata(&path)
                .map_err(|e| state::io_error(&e))?
                .is_dir()
            {
                fs::remove_dir_all(&path).map_err(|e| state::io_error(&e))?;
            }
        }
        state::sync_dir(&versions)?;
    }
    Ok(())
}

fn artifact_verification_error() -> Error {
    Error::new(
        crate::report::ErrorCode::ToolVerificationFailed,
        "The Radicle artifact tools failed pinned checksum verification.",
    )
}

/// Verify that a file matches its pinned SHA-256 digest.
///
/// # Errors
///
/// Returns `state_conflict` when the file cannot be opened or read, and
/// `tool_verification_failed` when its digest differs.
pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), Error> {
    let mut file = fs::File::open(path).map_err(|e| state::io_error(&e))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| state::io_error(&e))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let actual = format!("{:x}", digest.finalize());
    (actual == expected)
        .then_some(())
        .ok_or_else(verification_error)
}

fn complete_install(path: &Path) -> bool {
    path.join(INSTALL_MARKER).is_file()
        && ["rad", "radicle-node", "git-remote-rad"]
            .iter()
            .all(|name| {
                fs::metadata(path.join("bin").join(name)).is_ok_and(|metadata| {
                    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                })
            })
}

fn validate_install(archive: &Path, target: &Path) -> Result<(), Error> {
    let parent = target.parent().unwrap_or(Path::new("/tmp"));
    let expected = tempfile::Builder::new()
        .prefix(".weforge-layout-")
        .tempdir_in(parent)
        .map_err(|e| state::io_error(&e))?;
    extract_safe(archive, expected.path())?;
    let expected = tree_digest(expected.path(), false)?;
    let actual = tree_digest(target, true)?;
    (actual == expected)
        .then_some(())
        .ok_or_else(verification_error)
}

fn tree_digest(
    root: &Path,
    ignore_operation_marker: bool,
) -> Result<BTreeMap<PathBuf, (bool, u32, String)>, Error> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(|e| state::io_error(&e))? {
            let entry = entry.map_err(|e| state::io_error(&e))?;
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .map_err(|_| verification_error())?
                .to_path_buf();
            if ignore_operation_marker && relative == Path::new(INSTALL_MARKER) {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|e| state::io_error(&e))?;
            if metadata.file_type().is_symlink() || !(metadata.is_dir() || metadata.is_file()) {
                return Err(verification_error());
            }
            let mode = metadata.permissions().mode() & 0o777;
            if metadata.is_dir() {
                result.insert(relative, (true, mode, String::new()));
                pending.push(path);
            } else {
                let bytes = fs::read(&path).map_err(|e| state::io_error(&e))?;
                result.insert(
                    relative,
                    (false, mode, format!("{:x}", Sha256::digest(bytes))),
                );
            }
        }
    }
    Ok(result)
}

fn extract_safe(archive: &Path, destination: &Path) -> Result<(), Error> {
    let file = fs::File::open(archive).map_err(|e| state::io_error(&e))?;
    let decoder = xz2::read::XzDecoder::new(file);
    let mut tar = tar::Archive::new(decoder);
    for item in tar.entries().map_err(|_| verification_error())? {
        let mut item = item.map_err(|_| verification_error())?;
        let path = item.path().map_err(|_| verification_error())?.into_owned();
        if path.is_absolute()
            || path.components().any(|part| {
                matches!(
                    part,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
            || !matches!(
                item.header().entry_type(),
                tar::EntryType::Regular | tar::EntryType::Directory
            )
        {
            return Err(verification_error());
        }
        let mut components = path.components();
        let first = components.next();
        let path = match first {
            Some(Component::Normal(name))
                if name.to_string_lossy().starts_with("radicle-1.10.3-") =>
            {
                components.as_path().to_path_buf()
            }
            _ => path,
        };
        if path.as_os_str().is_empty() {
            continue;
        }
        let output = destination.join(&path);
        if !output.starts_with(destination) {
            return Err(verification_error());
        }
        if item.header().entry_type().is_dir() {
            fs::create_dir_all(&output).map_err(|e| state::io_error(&e))?;
        } else {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent).map_err(|e| state::io_error(&e))?;
            }
            item.unpack(&output).map_err(|_| verification_error())?;
        }
    }
    Ok(())
}

fn verification_error() -> Error {
    Error::new(
        crate::report::ErrorCode::ToolVerificationFailed,
        "The Radicle bundle failed pinned signature, checksum, or archive safety verification.",
    )
}

/// Exact helper names prevent an earlier directory's incompatible sibling from
/// being selected by native children. Existing links are checked, never replaced.
pub(crate) fn configure_execution(
    home: &Path,
    paths: &BTreeMap<String, PathBuf>,
    processes: &mut Processes,
) -> Result<(), Error> {
    let bytes =
        serde_json::to_vec(paths).map_err(|_| state::conflict("Cannot encode selected tools."))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let bin = state::state_home(home).join("tool-paths").join(digest);
    state::plain_path(&bin)?;
    fs::create_dir_all(&bin).map_err(|e| state::io_error(&e))?;
    for (name, target) in paths {
        if ![
            "git",
            "ssh-keygen",
            "rad",
            "radicle-node",
            "git-remote-rad",
            "rad-artifact",
            "rad-artifact-node",
        ]
        .contains(&name.as_str())
            || !target.is_absolute()
        {
            return Err(state::conflict("Invalid selected tool path."));
        }
        let link = bin.join(name);
        if state::exists(&link)? {
            if fs::read_link(&link).map_err(|e| state::io_error(&e))? != *target {
                return Err(state::conflict(
                    "Selected helper link changed; preserve and inspect it.",
                ));
            }
        } else {
            std::os::unix::fs::symlink(target, &link).map_err(|e| state::io_error(&e))?;
        }
    }
    let inherited = processes
        .variables
        .get(OsStr::new("PATH"))
        .cloned()
        .unwrap_or_default();
    processes.variables.insert(
        "PATH".into(),
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&inherited)))
            .map_err(|_| state::conflict("Invalid helper PATH."))?,
    );
    processes.tools = paths.clone();
    Ok(())
}
