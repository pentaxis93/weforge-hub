use crate::report::Error;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

/// The directory that holds `WeForge`'s state root and its sibling records.
pub(crate) fn state_home(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.join(".local/state")
    }
}
pub(crate) fn root(home: &Path) -> PathBuf {
    state_home(home).join(if cfg!(target_os = "macos") {
        "WeForge"
    } else {
        "weforge"
    })
}
/// The lock file of the project at `target`, named by the hash of its path.
pub(crate) fn project_lock(home: &Path, target: &Path) -> PathBuf {
    let hash = format!("{:x}", Sha256::digest(target.as_os_str().as_bytes()));
    root(home).join("projects").join(format!("{hash}.lock"))
}
#[must_use]
pub fn io_error(e: &std::io::Error) -> Error {
    Error::new(
        crate::report::ErrorCode::StateConflict,
        format!(
            "Filesystem operation failed: {e}. Correct the filesystem problem and run the command again."
        ),
    )
}
pub(crate) fn errno_error(e: rustix::io::Errno) -> Error {
    io_error(&e.into())
}
pub(crate) fn conflict(message: &str) -> Error {
    Error::new(crate::report::ErrorCode::StateConflict, message)
}
pub(crate) fn exists(p: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(&e)),
    }
}
pub(crate) fn plain_path(p: &Path) -> Result<(), Error> {
    if !p.is_absolute() {
        return Err(conflict("An absolute path is required."));
    }
    for component in p.ancestors() {
        if let Ok(m) = fs::symlink_metadata(component)
            && m.file_type().is_symlink()
        {
            return Err(conflict(
                "A path component is a symlink; replace it with an ordinary path and run the command again.",
            ));
        }
    }
    Ok(())
}
/// Create missing path components as private directories.
///
/// # Errors
///
/// Returns `state-conflict` for filesystem failures or a non-directory destination.
/// Passes through path validation, recursive directory creation and directory sync
/// errors (`state-conflict`).
pub fn private_dir(p: &Path) -> Result<(), Error> {
    plain_path(p)?;
    if !exists(p)? {
        let parent = p.parent();
        if let Some(parent) = parent {
            private_dir(parent)?;
        }
        match fs::DirBuilder::new().mode(0o700).create(p) {
            Ok(()) => {
                if let Some(parent) = parent {
                    sync_dir(parent)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error(&e)),
        }
    }
    if !fs::symlink_metadata(p).map_err(|e| io_error(&e))?.is_dir() {
        return Err(conflict("State directory is not an ordinary directory."));
    }
    Ok(())
}
fn verify_private_dir(p: &Path) -> Result<(), Error> {
    plain_path(p)?;
    let m = fs::symlink_metadata(p).map_err(|e| io_error(&e))?;
    if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o777 != 0o700 {
        return Err(conflict(
            "The WeForge state directory must be owned by this user with mode 0700; restore its private permissions.",
        ));
    }
    Ok(())
}
fn secure_dir(p: &Path) -> Result<(), Error> {
    private_dir(p)?;
    verify_private_dir(p)
}
pub(crate) fn secure_file(p: &Path) -> Result<File, Error> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(p)
        .map_err(|e| io_error(&e))?;
    let m = f.metadata().map_err(|e| io_error(&e))?;
    if !m.is_file()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.permissions().mode() & 0o077 != 0
        || m.nlink() != 1
    {
        return Err(conflict(
            "State record has unexpected ownership, links or permissions; restore its private original.",
        ));
    }
    Ok(f)
}
/// Atomically replace a record with a synced private file.
///
/// # Errors
///
/// Returns `state-conflict` when the record has no parent or a filesystem operation
/// fails. Passes through parent path validation and directory sync errors
/// (`state-conflict`).
pub fn atomic_write(p: &Path, bytes: &[u8]) -> Result<(), Error> {
    let parent = p
        .parent()
        .ok_or_else(|| conflict("Record has no parent."))?;
    plain_path(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| io_error(&e))?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| io_error(&e))?;
    temp.write_all(bytes).map_err(|e| io_error(&e))?;
    temp.as_file().sync_all().map_err(|e| io_error(&e))?;
    temp.persist(p).map_err(|e| io_error(&e.error))?;
    sync_dir(parent)
}
pub(crate) fn sync_dir(p: &Path) -> Result<(), Error> {
    File::open(p)
        .and_then(|f| f.sync_all())
        .map_err(|e| io_error(&e))
}
pub(crate) fn sync_file(p: &Path) -> Result<(), Error> {
    File::open(p)
        .and_then(|f| f.sync_all())
        .map_err(|e| io_error(&e))
}
struct LockedFile(File);
impl Drop for LockedFile {
    fn drop(&mut self) {
        // An unrelated thread may fork while we hold this descriptor. Explicit
        // unlock avoids transient retention by that child before its exec closes it.
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}
pub(crate) struct Locks {
    // Drop in reverse acquisition order.
    _project: LockedFile,
    _installation: LockedFile,
}
impl Locks {
    pub(crate) fn acquire(home: &Path, target: &Path) -> Result<Self, Error> {
        let root = root(home);
        secure_dir(&root)?;
        let installation = lock(&root.join("installation-profile.lock"))?;
        secure_dir(&root.join("projects"))?;
        let project = lock(&project_lock(home, target))?;
        Ok(Self {
            _installation: installation,
            _project: project,
        })
    }
}
fn lock(p: &Path) -> Result<LockedFile, Error> {
    let f = open_lock(p)?;
    if !try_lock(&f)? {
        return Err(Error::new(
            crate::report::ErrorCode::Busy,
            "Another WeForge process holds the installation/profile or project lock. Retry after it exits.",
        ));
    }
    Ok(LockedFile(f))
}
fn open_lock(p: &Path) -> Result<File, Error> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(p)
        .map_err(|e| io_error(&e))?;
    let m = f.metadata().map_err(|e| io_error(&e))?;
    if !m.is_file()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o077 != 0
        || m.nlink() != 1
    {
        return Err(conflict("Lock file is not a private owned record."));
    }
    Ok(f)
}
/// flock is nonblocking and releases when the last descriptor closes or the
/// process dies. `Ok(false)` means another holder has it.
fn try_lock(f: &File) -> Result<bool, Error> {
    match rustix::fs::flock(f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(false),
        Err(e) => Err(Error::new(
            crate::report::ErrorCode::UnsupportedEnvironment,
            format!(
                "Required advisory locking is unavailable: {}",
                std::io::Error::from(e)
            ),
        )),
    }
}
/// Held while this user's toolchain changes.
pub struct ToolchainLock {
    _held: LockedFile,
}
/// Wait for the per-user toolchain lock so concurrent runs serialize: the
/// later run then finds the earlier run's work done. Cancellation and `wait`
/// bound the wait.
///
/// # Errors
///
/// Returns `busy` when another process still holds the lock after the wait. Passes
/// through directory and lock file errors (`state-conflict`), unavailable advisory
/// locking (`unsupported-environment`) and cancellation (`interrupted`).
pub fn toolchain_lock(
    home: &Path,
    processes: &crate::process::Processes,
    wait: std::time::Duration,
) -> Result<ToolchainLock, Error> {
    let root = root(home);
    secure_dir(&root)?;
    let f = open_lock(&root.join("toolchain.lock"))?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        processes.check_cancelled()?;
        if try_lock(&f)? {
            return Ok(ToolchainLock {
                _held: LockedFile(f),
            });
        }
        if std::time::Instant::now() >= deadline {
            return Err(Error::new(
                crate::report::ErrorCode::Busy,
                "Another WeForge process is still installing or repairing the toolchain. Retry after it exits.",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
pub(crate) fn publish(from: &Path, to: &Path) -> Result<(), Error> {
    let from_c = std::ffi::CString::new(from.as_os_str().as_bytes())
        .map_err(|_| conflict("Invalid temporary path."))?;
    let to_c = std::ffi::CString::new(to.as_os_str().as_bytes())
        .map_err(|_| conflict("Invalid target path."))?;
    // renameat2(RENAME_NOREPLACE) on Linux, renameatx_np(RENAME_EXCL) on macOS.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = rustix::fs::renameat_with(
        rustix::fs::CWD,
        &from_c,
        rustix::fs::CWD,
        &to_c,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(std::io::Error::from);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result: std::io::Result<()> = Err(std::io::ErrorKind::Unsupported.into());
    if let Err(e) = result {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(Error::new(
                crate::report::ErrorCode::StateConflict,
                format!(
                    "Publishing to {} failed because the path is occupied: {e}. Move or remove what occupies it and run the command again.",
                    to.display()
                ),
            ));
        }
        return Err(Error::new(
            crate::report::ErrorCode::UnsupportedEnvironment,
            format!(
                "Publishing the verified tool to {} failed because the filesystem does not support a no-replace rename or refused it: {e}. Run the command again on a supported filesystem or report this error.",
                to.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{LockedFile, open_lock, try_lock};

    #[test]
    fn publication_to_an_occupied_path_reports_state_conflict_and_preserves_both_paths() {
        let temp = tempfile::tempdir().unwrap();
        let staging = temp.path().join("staging");
        let target = temp.path().join("target");
        std::fs::create_dir(&staging).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(staging.join("tool"), "verified tool").unwrap();
        std::fs::write(target.join("existing"), "keep me").unwrap();

        let error = super::publish(&staging, &target).unwrap_err();

        assert_eq!(error.code, crate::report::ErrorCode::StateConflict);
        assert!(error.message.contains(target.to_str().unwrap()));
        assert!(error.message.contains("path is occupied"));
        assert!(error.message.contains("Move or remove"));
        assert!(error.message.contains("run the command again"));
        assert_eq!(
            std::fs::read_to_string(staging.join("tool")).unwrap(),
            "verified tool"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("existing")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn dropping_a_held_lock_releases_it_while_a_duplicate_descriptor_stays_open() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("project.lock");
        let held = open_lock(&path).unwrap();
        assert!(try_lock(&held).unwrap());
        // A child forked while the lock is held keeps a duplicate like this one.
        let inherited = held.try_clone().unwrap();
        drop(LockedFile(held));
        let next = open_lock(&path).unwrap();
        assert!(
            try_lock(&next).unwrap(),
            "the explicit unlock must release a lock a duplicate descriptor still shares"
        );
        drop(inherited);
    }
}
