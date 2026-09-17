use crate::{process::Processes, report::SetupError, state};
use sha2::{Digest, Sha256};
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

pub fn manifest() -> Result<ToolchainManifest, SetupError> {
    serde_json::from_str(include_str!("../assets/toolchains/radicle-1.10.3.json")).map_err(|_| {
        SetupError::new(
            crate::report::ErrorCode::ToolVerificationFailed,
            "Invalid embedded toolchain manifest.",
        )
    })
}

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

pub fn discover(bin: &Path) -> Result<Toolset, SetupError> {
    let paths = ["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"]
        .into_iter()
        .map(|name| (name.to_owned(), bin.join(name)))
        .collect();
    let processes = Processes::new(Path::new("/tmp"));
    validate_composed(paths, &processes)
}

pub fn discover_on_path(path: &OsStr, processes: &Processes) -> Result<Toolset, SetupError> {
    let paths = discover_named_on_path(
        path,
        &["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"],
        processes,
    )?;
    validate_composed(paths, processes)
}

pub fn discover_git(path: &OsStr, processes: &Processes) -> Result<PathBuf, SetupError> {
    Ok(discover_named_on_path(path, &["git"], processes)?
        .remove("git")
        .unwrap())
}

pub fn discover_system_on_path(
    path: &OsStr,
    processes: &Processes,
) -> Result<BTreeMap<String, PathBuf>, SetupError> {
    discover_named_on_path(path, &["git", "ssh-keygen"], processes)
}

fn discover_named_on_path(
    path: &OsStr,
    names: &[&str],
    processes: &Processes,
) -> Result<BTreeMap<String, PathBuf>, SetupError> {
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

pub fn validate_composed(
    candidates: BTreeMap<String, PathBuf>,
    processes: &Processes,
) -> Result<Toolset, SetupError> {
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
) -> Result<(PathBuf, Option<String>), SetupError> {
    let invalid =
        |detail: &str| SetupError::new(crate::report::ErrorCode::MissingPrerequisite, detail);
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
    } else {
        let version = radicle_version(&output.stdout)
            .ok_or_else(|| invalid("returned a Radicle version outside 1.10.2/1.10.3"))?;
        Ok((absolute, Some(version)))
    }
}

fn missing_tools(problems: &[String]) -> SetupError {
    SetupError::new(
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

pub fn verify_signature_with(
    archive: &Path,
    signature: &Path,
    keys: &[String],
    verifier: &Path,
    processes: &Processes,
) -> Result<(), SetupError> {
    if keys.is_empty() {
        return Err(verification_error());
    }
    let temp = tempfile::Builder::new()
        .prefix("weforge-signers-")
        .tempdir_in(archive.parent().unwrap_or_else(|| Path::new("/tmp")))
        .map_err(state::io_error)?;
    let allowed = temp.path().join("allowed_signers");
    let contents = keys
        .iter()
        .map(|key| format!("radicle {key}\n"))
        .collect::<String>();
    fs::write(&allowed, contents).map_err(state::io_error)?;
    fs::set_permissions(&allowed, fs::Permissions::from_mode(0o600)).map_err(state::io_error)?;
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

pub fn fetch_with_policy(
    url: &str,
    destination: &Path,
    limit: usize,
    policy: DownloadPolicy,
    processes: &Processes,
) -> Result<(), SetupError> {
    processes.check_cancelled()?;
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .timeout(policy.attempt_timeout)
        .build()
        .map_err(|_| {
            SetupError::new(
                crate::report::ErrorCode::ToolFailed,
                "Could not initialize the HTTPS client.",
            )
        })?;
    let mut response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|_| {
            SetupError::new(
                crate::report::ErrorCode::ToolFailed,
                "Pinned Radicle download failed; check HTTPS connectivity and resume.",
            )
        })?;
    let partial = destination.with_extension("part");
    if partial.exists() {
        fs::remove_file(&partial).map_err(state::io_error)?;
    }
    let result = (|| {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)
            .map_err(state::io_error)?;
        let mut total = 0usize;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            processes.check_cancelled()?;
            let count = response.read(&mut buffer).map_err(|_| {
                SetupError::new(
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
                .map_err(state::io_error)?;
        }
        output.sync_all().map_err(state::io_error)?;
        drop(output);
        fs::rename(&partial, destination).map_err(state::io_error)?;
        state::sync_dir(destination.parent().unwrap())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

pub fn install_archive(
    archive: &Path,
    target: &Path,
    operation: &str,
) -> Result<InstallOutcome, SetupError> {
    if state::exists(target)? {
        if !complete_install(target) {
            if target.join(".weforge-operation").is_file() {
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
    fs::create_dir_all(parent).map_err(state::io_error)?;
    let leaf = target
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| state::conflict("Toolchain path is not UTF-8."))?;
    let staging = parent.join(format!(".{leaf}.weforge-{operation}"));
    if state::exists(&staging)? {
        let marker = staging.join(".weforge-operation");
        if fs::read_to_string(&marker).ok().as_deref() != Some(operation) {
            return Err(state::conflict(
                "Toolchain staging belongs to another operation.",
            ));
        }
        fs::remove_dir_all(&staging).map_err(state::io_error)?;
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(state::io_error)?;
    fs::write(staging.join(".weforge-operation"), operation).map_err(state::io_error)?;
    if let Err(error) = extract_safe(archive, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    if !complete_install(&staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(verification_error());
    }
    validate_install(archive, &staging)?;
    if state::exists(target)? {
        return Err(state::conflict(
            "Toolchain target appeared during installation.",
        ));
    }
    state::publish(&staging, target)?;
    state::sync_dir(parent)?;
    Ok(InstallOutcome::Installed)
}

pub fn expose(toolchain: &Path, user_bin: &Path) -> Result<(), SetupError> {
    fs::create_dir_all(user_bin).map_err(state::io_error)?;
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        let source = fs::canonicalize(toolchain.join("bin").join(name)).map_err(state::io_error)?;
        let link = user_bin.join(name);
        match fs::symlink_metadata(&link) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if fs::read_link(&link).map_err(state::io_error)? != source {
                    return Err(state::conflict(
                        "A user-visible Radicle link points elsewhere; preserve it and adjust PATH explicitly.",
                    ));
                }
            }
            Ok(_) => {
                return Err(state::conflict(
                    "A user-visible Radicle command already exists; it was not overwritten. Adjust PATH explicitly.",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::os::unix::fs::symlink(&source, &link).map_err(state::io_error)?;
            }
            Err(error) => return Err(state::io_error(error)),
        }
    }
    state::sync_dir(user_bin)?;
    Ok(())
}

pub fn install_managed_with(
    home: &Path,
    target_name: &str,
    operation: &str,
    verifier: &Path,
    processes: &Processes,
) -> Result<Toolset, SetupError> {
    let manifest = manifest()?;
    let artifact = manifest
        .artifacts
        .iter()
        .find(|artifact| artifact.target == target_name)
        .ok_or_else(|| {
            SetupError::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                format!("No pinned Radicle bundle exists for {target_name}."),
            )
        })?;
    let cache = home.join(".cache/weforge/downloads/radicle/1.10.3");
    fs::create_dir_all(&cache).map_err(state::io_error)?;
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
    install_archive(&archive, &target, operation)?;
    expose(&target, &home.join(".local/bin"))?;
    let mut paths = BTreeMap::new();
    for name in ["rad", "radicle-node", "git-remote-rad"] {
        paths.insert(
            name.into(),
            fs::canonicalize(target.join("bin").join(name)).map_err(state::io_error)?,
        );
    }
    Ok(Toolset {
        version: manifest.version,
        paths,
    })
}

pub fn managed_target_state(home: &Path, target_name: &str) -> Result<Option<bool>, SetupError> {
    let target = home
        .join(".local/share/weforge/toolchains/radicle/1.10.3")
        .join(target_name);
    if !state::exists(&target)? {
        Ok(None)
    } else {
        Ok(Some(complete_install(&target)))
    }
}

pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), SetupError> {
    let mut file = fs::File::open(path).map_err(state::io_error)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(state::io_error)?;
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
    path.join(".weforge-operation").is_file()
        && ["rad", "radicle-node", "git-remote-rad"]
            .iter()
            .all(|name| {
                fs::metadata(path.join("bin").join(name)).is_ok_and(|metadata| {
                    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                })
            })
}

fn validate_install(archive: &Path, target: &Path) -> Result<(), SetupError> {
    let parent = target.parent().unwrap_or(Path::new("/tmp"));
    let expected = tempfile::Builder::new()
        .prefix(".weforge-layout-")
        .tempdir_in(parent)
        .map_err(state::io_error)?;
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
) -> Result<BTreeMap<PathBuf, (bool, u32, String)>, SetupError> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(state::io_error)? {
            let entry = entry.map_err(state::io_error)?;
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .map_err(|_| verification_error())?
                .to_path_buf();
            if ignore_operation_marker && relative == Path::new(".weforge-operation") {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(state::io_error)?;
            if metadata.file_type().is_symlink() || !(metadata.is_dir() || metadata.is_file()) {
                return Err(verification_error());
            }
            let mode = metadata.permissions().mode() & 0o777;
            if metadata.is_dir() {
                result.insert(relative, (true, mode, String::new()));
                pending.push(path);
            } else {
                let bytes = fs::read(&path).map_err(state::io_error)?;
                result.insert(
                    relative,
                    (false, mode, format!("{:x}", Sha256::digest(bytes))),
                );
            }
        }
    }
    Ok(result)
}

fn extract_safe(archive: &Path, destination: &Path) -> Result<(), SetupError> {
    let file = fs::File::open(archive).map_err(state::io_error)?;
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
            fs::create_dir_all(&output).map_err(state::io_error)?;
        } else {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent).map_err(state::io_error)?;
            }
            item.unpack(&output).map_err(|_| verification_error())?;
        }
    }
    Ok(())
}

fn verification_error() -> SetupError {
    SetupError::new(
        crate::report::ErrorCode::ToolVerificationFailed,
        "The Radicle bundle failed pinned signature, checksum, or archive safety verification.",
    )
}

/// Exact helper names prevent an earlier directory's incompatible sibling from
/// being selected by native children. Existing links are checked, never replaced.
pub fn configure_execution(
    home: &Path,
    paths: &BTreeMap<String, PathBuf>,
    processes: &mut Processes,
) -> Result<(), SetupError> {
    let bytes =
        serde_json::to_vec(paths).map_err(|_| state::conflict("Cannot encode selected tools."))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let bin = state::root(home)
        .parent()
        .unwrap()
        .join("tool-paths")
        .join(digest);
    state::plain_path(&bin)?;
    fs::create_dir_all(&bin).map_err(state::io_error)?;
    for (name, target) in paths {
        if !["git", "ssh-keygen", "rad", "radicle-node", "git-remote-rad"].contains(&name.as_str())
            || !target.is_absolute()
        {
            return Err(state::conflict("Invalid selected tool path."));
        }
        let link = bin.join(name);
        if state::exists(&link)? {
            if fs::read_link(&link).map_err(state::io_error)? != *target {
                return Err(state::conflict(
                    "Selected helper link changed; preserve and inspect it.",
                ));
            }
        } else {
            std::os::unix::fs::symlink(target, &link).map_err(state::io_error)?;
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
