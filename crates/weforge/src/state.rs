use crate::{cli::Request, report::SetupError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

pub const MARKER: &str = ".weforge-owner";
pub const POINTER: &str = "weforge.operation";
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Policy {
    pub private: bool,
    pub alias: String,
    pub protect_key: bool,
    pub no_install: bool,
    pub no_startup: bool,
    pub external_node: bool,
    pub no_commit: bool,
    pub no_update_existing: bool,
}
impl Policy {
    pub fn from_request(r: &Request) -> Self {
        Self {
            private: true,
            alias: r.alias.clone().unwrap_or_default(),
            protect_key: r.protect_key.unwrap_or(false),
            no_install: r.no_install.unwrap_or(false),
            no_startup: r.no_startup.unwrap_or(false) || r.external_node.unwrap_or(false),
            external_node: r.external_node.unwrap_or(false),
            no_commit: r.no_commit.unwrap_or(false),
            no_update_existing: r.no_update_existing.unwrap_or(false),
        }
    }
    pub fn check(&self, r: &Request) -> Result<(), SetupError> {
        for (name, explicit, recorded) in [
            ("visibility", r.private, self.private),
            ("protect-key", r.protect_key, self.protect_key),
            ("no-install", r.no_install, self.no_install),
            ("no-startup", r.no_startup, self.no_startup),
            ("external-node", r.external_node, self.external_node),
            ("no-commit", r.no_commit, self.no_commit),
            (
                "no-update-existing",
                r.no_update_existing,
                self.no_update_existing,
            ),
        ] {
            if matches!(name, "no-startup" | "external-node") && explicit == Some(true) {
                continue;
            }
            if explicit.is_some_and(|v| v != recorded) {
                return Err(SetupError::new(
                    crate::report::ErrorCode::ChoiceConflict,
                    format!(
                        "Explicit {name} conflicts with recorded choice {recorded}. Omit the option to retain it."
                    ),
                ));
            }
        }
        if r.alias.as_ref().is_some_and(|a| a != &self.alias) {
            return Err(SetupError::new(
                crate::report::ErrorCode::ChoiceConflict,
                format!(
                    "Alias conflicts with recorded choice {:?}. Omit --alias to retain it.",
                    self.alias
                ),
            ));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}
impl FileIdentity {
    pub fn read(p: &Path) -> Result<Self, SetupError> {
        let m = fs::symlink_metadata(p).map_err(io_error)?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } {
            return Err(conflict("Directory is not an owned ordinary directory."));
        }
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    Intent,
    Uncertain,
    Complete,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaffoldAction {
    #[default]
    Create,
    Append,
    Satisfied,
    Skip,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppendEvidence {
    pub head_commit: Option<String>,
    pub head_blob: Option<String>,
    pub head_mode: Option<String>,
    pub index_blob: Option<String>,
    pub index_mode: Option<String>,
    pub index_flags: String,
    pub working_before: String,
    pub working_before_digest: String,
    pub working_after: String,
    pub working_after_digest: String,
    pub suffix: String,
    pub suffix_digest: String,
    pub device: u64,
    pub inode: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScaffoldPath {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ScaffoldAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<AppendEvidence>,
    #[serde(default)]
    pub manual_resolution: Option<String>,
    pub content: String,
    pub mode: String,
    pub digest: String,
    pub skipped: bool,
    pub transition: Transition,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitTransaction {
    pub parent: Option<String>,
    pub candidate: String,
    pub old_index_digest: Option<String>,
    pub new_index_digest: String,
    pub new_index: Vec<u8>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodePolicy {
    pub no_startup: bool,
    pub external_node: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PolicyUpdate {
    pub before: NodePolicy,
    pub after: NodePolicy,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Created,
    Adopted,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    #[serde(default)]
    pub origin: Origin,
    #[serde(default)]
    pub starting_head: Option<String>,
    pub schema_version: u32,
    pub id: String,
    pub path: PathBuf,
    pub parent: PathBuf,
    pub name: String,
    pub home: PathBuf,
    pub parent_identity: FileIdentity,
    pub directory: Option<FileIdentity>,
    pub git_directory: Option<FileIdentity>,
    pub prepared_directory: Option<FileIdentity>,
    pub temporary: PathBuf,
    pub policy: Policy,
    #[serde(default)]
    pub policy_updates: Vec<PolicyUpdate>,
    pub branch: Option<String>,
    pub tools: BTreeMap<String, PathBuf>,
    pub profile: Option<PathBuf>,
    pub did: Option<String>,
    pub template_version: Option<String>,
    pub path_intents: BTreeMap<PathBuf, String>,
    #[serde(default)]
    pub scaffold: BTreeMap<String, ScaffoldPath>,
    #[serde(default)]
    pub attribution: BTreeMap<String, String>,
    #[serde(default)]
    pub commit_transaction: Option<CommitTransaction>,
    pub initial_commit: Option<String>,
    pub prepared_identity: Option<serde_json::Value>,
    pub rid: Option<String>,
    #[serde(default)]
    pub native_staging: Option<FileIdentity>,
    #[serde(default)]
    pub native_directory: Option<FileIdentity>,
    pub transitions: BTreeMap<String, Transition>,
    pub warnings: Vec<String>,
}
impl Operation {
    pub fn new(
        parent: PathBuf,
        name: String,
        home: PathBuf,
        policy: Policy,
    ) -> Result<Self, SetupError> {
        let id = uuid::Uuid::new_v4().to_string();
        let temporary = parent.join(format!(".weforge-{id}"));
        Ok(Self {
            origin: Origin::Created,
            starting_head: None,
            schema_version: 1,
            id,
            path: parent.join(&name),
            parent_identity: FileIdentity::read(&parent)?,
            parent,
            name,
            home,
            temporary,
            policy,
            policy_updates: vec![],
            directory: None,
            git_directory: None,
            prepared_directory: None,
            branch: None,
            tools: BTreeMap::new(),
            profile: None,
            did: None,
            template_version: None,
            path_intents: BTreeMap::new(),
            scaffold: BTreeMap::new(),
            attribution: BTreeMap::new(),
            commit_transaction: None,
            initial_commit: None,
            prepared_identity: None,
            rid: None,
            native_staging: None,
            native_directory: None,
            transitions: BTreeMap::new(),
            warnings: vec![],
        })
    }
    pub fn adopt(
        path: PathBuf,
        home: PathBuf,
        policy: Policy,
        branch: String,
        starting_head: Option<String>,
    ) -> Result<Self, SetupError> {
        let parent = path
            .parent()
            .ok_or_else(|| conflict("Project root has no parent."))?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| conflict("Project basename must be UTF-8."))?;
        let mut op = Self::new(parent.to_owned(), name.to_owned(), home, policy)?;
        op.origin = Origin::Adopted;
        if !op.policy.no_update_existing {
            op.schema_version = 2;
        }
        op.directory = Some(FileIdentity::read(&path)?);
        op.git_directory = Some(FileIdentity::read(&path.join(".git"))?);
        op.branch = Some(branch);
        op.starting_head = starting_head;
        op.transitions.insert("adoption".into(), Transition::Intent);
        Ok(op)
    }
    pub fn update_node_policy(&mut self, request: &Request) -> Result<(), SetupError> {
        self.policy.check(request)?;
        let before = NodePolicy {
            no_startup: self.policy.no_startup,
            external_node: self.policy.external_node,
        };
        let external_node = before.external_node || request.external_node == Some(true);
        let no_startup = before.no_startup || external_node || request.no_startup == Some(true);
        if no_startup != before.no_startup || external_node != before.external_node {
            self.policy.no_startup = no_startup;
            self.policy.external_node = external_node;
            self.policy_updates.push(PolicyUpdate {
                before,
                after: NodePolicy {
                    no_startup,
                    external_node,
                },
            });
            self.save()?;
        }
        Ok(())
    }
    pub fn journal(&self) -> PathBuf {
        journal_path(&self.home, &self.path)
    }
    pub fn save(&self) -> Result<(), SetupError> {
        atomic_write(
            &self.journal(),
            &serde_json::to_vec_pretty(self).map_err(|_| conflict("Cannot serialize journal."))?,
        )
    }
    pub fn transition(&mut self, name: &str, value: Transition) -> Result<(), SetupError> {
        self.transitions.insert(name.into(), value);
        self.save()
    }
    pub fn complete(&self, name: &str) -> bool {
        self.transitions.get(name) == Some(&Transition::Complete)
    }
}
pub fn root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/WeForge")
    } else {
        home.join(".local/state/weforge")
    }
}
pub fn journal_path(home: &Path, target: &Path) -> PathBuf {
    let hash = format!("{:x}", Sha256::digest(target.as_os_str().as_bytes()));
    root(home)
        .join("operations")
        .join(hash)
        .join("operation.json")
}
pub fn io_error(e: std::io::Error) -> SetupError {
    SetupError::new(
        crate::report::ErrorCode::StateConflict,
        format!("Filesystem operation failed: {e}. Inspect the recorded paths before resuming."),
    )
}
pub fn conflict(message: &str) -> SetupError {
    SetupError::new(crate::report::ErrorCode::StateConflict, message)
}
pub fn exists(p: &Path) -> Result<bool, SetupError> {
    match fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(e)),
    }
}
pub fn plain_path(p: &Path) -> Result<(), SetupError> {
    if !p.is_absolute() {
        return Err(conflict("An absolute path is required."));
    }
    for component in p.ancestors() {
        if let Ok(m) = fs::symlink_metadata(component)
            && m.file_type().is_symlink()
        {
            return Err(conflict(
                "A path component is a symlink; restore the recorded ordinary path.",
            ));
        }
    }
    Ok(())
}
pub fn private_dir(p: &Path) -> Result<(), SetupError> {
    plain_path(p)?;
    if !exists(p)? {
        if let Some(parent) = p.parent() {
            private_dir(parent)?;
        }
        match fs::DirBuilder::new().mode(0o700).create(p) {
            Ok(()) => sync_dir(p.parent().unwrap())?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    if !fs::symlink_metadata(p).map_err(io_error)?.is_dir() {
        return Err(conflict("State directory is not an ordinary directory."));
    }
    Ok(())
}
fn verify_private_dir(p: &Path) -> Result<(), SetupError> {
    plain_path(p)?;
    let m = fs::symlink_metadata(p).map_err(io_error)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o777 != 0o700 {
        return Err(conflict(
            "Recovery directory must be owned by this user with mode 0700; restore its private permissions.",
        ));
    }
    Ok(())
}
fn secure_dir(p: &Path) -> Result<(), SetupError> {
    private_dir(p)?;
    verify_private_dir(p)
}
pub fn secure_file(p: &Path) -> Result<File, SetupError> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
        .map_err(io_error)?;
    let m = f.metadata().map_err(io_error)?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.permissions().mode() & 0o077 != 0
        || m.nlink() != 1
    {
        return Err(conflict(
            "State record has unexpected ownership, links or permissions; restore its private original.",
        ));
    }
    Ok(f)
}
pub fn load(p: &Path) -> Result<Operation, SetupError> {
    plain_path(p)?;
    verify_private_dir(
        p.parent()
            .ok_or_else(|| conflict("Journal has no directory."))?,
    )?;
    let f = secure_file(p)?;
    let op: Operation = serde_json::from_reader(f).map_err(|_| {
        conflict(
            "Malformed or unsupported operation journal; restore the recorded state and use a compatible WeForge version before resuming.",
        )
    })?;
    if !matches!(op.schema_version, 1 | 2) {
        return Err(conflict(
            "Unsupported journal schema; use a compatible WeForge version.",
        ));
    }
    if op.journal() != p
        || op.path != op.parent.join(&op.name)
        || op.temporary != op.parent.join(format!(".weforge-{}", op.id))
        || uuid::Uuid::parse_str(&op.id).is_err()
        || crate::cli::validate_name(&op.name).is_err()
    {
        return Err(conflict(
            "Journal paths or identity do not match their recorded location.",
        ));
    }
    if op.origin == Origin::Adopted {
        plain_path(&op.path)?;
        plain_path(&op.parent)?;
        if fs::canonicalize(&op.path).map_err(io_error)? != op.path
            || fs::canonicalize(&op.parent).map_err(io_error)? != op.parent
            || op.directory.is_none()
            || op.git_directory.is_none()
            || op.branch.as_ref().is_none_or(|b| b.is_empty())
            || !op.policy.private
        {
            return Err(conflict(
                "Adoption journal paths or ownership evidence are invalid; restore the original record.",
            ));
        }
    }
    validate_schema(&op)?;
    Ok(op)
}

fn validate_schema(op: &Operation) -> Result<(), SetupError> {
    if op.schema_version == 1 {
        if op.origin == Origin::Adopted && !op.policy.no_update_existing {
            return Err(conflict(
                "Adoption journal paths or ownership evidence are invalid; restore the original record.",
            ));
        }
        if op
            .scaffold
            .values()
            .any(|record| record.action.is_some() || record.append.is_some())
        {
            return Err(conflict(
                "Unsupported scaffold action in a schema 1 journal; use a compatible WeForge version.",
            ));
        }
        return Ok(());
    }
    if op.origin != Origin::Adopted || op.policy.no_update_existing || !op.policy.private {
        return Err(conflict(
            "Schema 2 is only valid for default private adoption; restore the original record.",
        ));
    }
    for (path, record) in &op.scaffold {
        if record
            .manual_resolution
            .as_deref()
            .is_some_and(|commit| !valid_object_id(commit))
        {
            return Err(invalid_action(path));
        }
        if !matches!(
            path.as_str(),
            "README.md"
                | "CONTRIBUTING.md"
                | "AGENTS.md"
                | "CLAUDE.md"
                | ".agents/skills/weforge-radicle/SKILL.md"
                | ".claude/skills/weforge-radicle"
        ) || record.digest != format!("{:x}", Sha256::digest(record.content.as_bytes()))
        {
            return Err(invalid_action(path));
        }
        match record.action.ok_or_else(|| invalid_action(path))? {
            ScaffoldAction::Create => {
                let expected_mode = if path == ".claude/skills/weforge-radicle" {
                    "120000"
                } else {
                    "100644"
                };
                if record.skipped
                    || record.append.is_some()
                    || record.mode != expected_mode
                    || record.content.is_empty()
                {
                    return Err(invalid_action(path));
                }
            }
            ScaffoldAction::Append => {
                let Some(append) = &record.append else {
                    return Err(invalid_action(path));
                };
                let expected = match path.as_str() {
                    "CONTRIBUTING.md" => include_str!("../assets/scaffold/append/CONTRIBUTING.md"),
                    "AGENTS.md" => include_str!("../assets/scaffold/append/AGENTS.md"),
                    "CLAUDE.md" => include_str!("../assets/scaffold/CLAUDE.md"),
                    _ => return Err(invalid_action(path)),
                };
                let expected_suffix = format!("\n\n{expected}");
                let automatic = !op.policy.no_commit;
                if record.skipped
                    || !record.content.is_empty()
                    || record.digest != format!("{:x}", Sha256::digest(b""))
                    || !matches!(record.mode.as_str(), "100644" | "100755")
                    || append.suffix != expected_suffix
                    || append.suffix_digest
                        != format!("{:x}", Sha256::digest(append.suffix.as_bytes()))
                    || append.working_before_digest
                        != format!("{:x}", Sha256::digest(append.working_before.as_bytes()))
                    || append.working_after_digest
                        != format!("{:x}", Sha256::digest(append.working_after.as_bytes()))
                    || append.working_after != format!("{}{}", append.working_before, append.suffix)
                    || (automatic
                        && (append.head_commit.is_none()
                            || append.head_blob.is_none()
                            || append.head_mode.as_deref() != Some(record.mode.as_str())
                            || append.index_blob.is_none()
                            || append.index_mode.as_deref() != Some(record.mode.as_str())
                            || append.index_flags != "ordinary"
                            || !append.head_commit.as_deref().is_some_and(valid_object_id)
                            || !append.head_blob.as_deref().is_some_and(valid_object_id)
                            || !append.index_blob.as_deref().is_some_and(valid_object_id)))
                    || (!automatic
                        && (append.index_flags != "manual"
                            || append.head_commit.is_some()
                            || append.head_blob.is_some()
                            || append.head_mode.is_some()
                            || append.index_blob.is_some()
                            || append.index_mode.is_some()))
                {
                    return Err(invalid_action(path));
                }
            }
            ScaffoldAction::Satisfied => {
                if record.skipped
                    || record.append.is_some()
                    || record.transition != Transition::Complete
                    || !record.content.is_empty()
                    || path == "README.md"
                    || !valid_scaffold_mode(path, record.mode.as_str())
                {
                    return Err(invalid_action(path));
                }
            }
            ScaffoldAction::Skip => {
                if !record.skipped
                    || record.append.is_some()
                    || record.transition != Transition::Complete
                    || !valid_scaffold_mode(path, record.mode.as_str())
                {
                    return Err(invalid_action(path));
                }
            }
        }
    }
    Ok(())
}

fn valid_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_scaffold_mode(path: &str, mode: &str) -> bool {
    match path {
        ".claude/skills/weforge-radicle" => mode == "120000",
        "CONTRIBUTING.md" | "AGENTS.md" | "CLAUDE.md" => {
            matches!(mode, "100644" | "100755")
        }
        _ => mode == "100644",
    }
}

fn invalid_action(path: &str) -> SetupError {
    conflict(&format!(
        "Malformed or unsupported scaffold action for {path}; use a compatible WeForge version and restore the original journal."
    ))
}
pub fn atomic_write(p: &Path, bytes: &[u8]) -> Result<(), SetupError> {
    let parent = p
        .parent()
        .ok_or_else(|| conflict("Record has no parent."))?;
    plain_path(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(io_error)?;
    temp.write_all(bytes).map_err(io_error)?;
    temp.as_file().sync_all().map_err(io_error)?;
    temp.persist(p).map_err(|e| io_error(e.error))?;
    sync_dir(parent)
}
pub fn sync_dir(p: &Path) -> Result<(), SetupError> {
    File::open(p).and_then(|f| f.sync_all()).map_err(io_error)
}
pub fn sync_file(p: &Path) -> Result<(), SetupError> {
    File::open(p).and_then(|f| f.sync_all()).map_err(io_error)
}
struct LockedFile(File);
impl Drop for LockedFile {
    fn drop(&mut self) {
        // An unrelated thread may fork while we hold this descriptor. Explicit
        // unlock avoids transient retention by that child before its exec closes it.
        unsafe {
            libc::flock(std::os::fd::AsRawFd::as_raw_fd(&self.0), libc::LOCK_UN);
        }
    }
}
pub struct Locks {
    // Drop in reverse acquisition order.
    _operation: LockedFile,
    _installation: LockedFile,
}
impl Locks {
    pub fn acquire(home: &Path, target: &Path) -> Result<Self, SetupError> {
        let root = root(home);
        secure_dir(&root)?;
        let installation = lock(&root.join("installation-profile.lock"))?;
        let journal = journal_path(home, target);
        secure_dir(&root.join("operations"))?;
        secure_dir(journal.parent().unwrap())?;
        let operation = lock(&journal.parent().unwrap().join("operation.lock"))?;
        Ok(Self {
            _installation: installation,
            _operation: operation,
        })
    }
}
fn lock(p: &Path) -> Result<LockedFile, SetupError> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
        .map_err(io_error)?;
    let m = f.metadata().map_err(io_error)?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.nlink() != 1
    {
        return Err(conflict("Lock file is not a private owned record."));
    }
    // flock is nonblocking and releases when the last descriptor closes/process dies.
    if unsafe {
        libc::flock(
            std::os::fd::AsRawFd::as_raw_fd(&f),
            libc::LOCK_EX | libc::LOCK_NB,
        )
    } != 0
    {
        let e = std::io::Error::last_os_error();
        return Err(if e.kind() == std::io::ErrorKind::WouldBlock {
            SetupError::new(
                crate::report::ErrorCode::Busy,
                "Another WeForge operation holds the installation/profile or operation lock. Retry after it exits.",
            )
        } else {
            SetupError::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                format!("Required advisory locking is unavailable: {e}"),
            )
        });
    }
    Ok(LockedFile(f))
}
pub fn publish(from: &Path, to: &Path) -> Result<(), SetupError> {
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())
        .map_err(|_| conflict("Invalid temporary path."))?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())
        .map_err(|_| conflict("Invalid target path."))?;
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = -1;
    if result != 0 {
        let e = std::io::Error::last_os_error();
        return Err(SetupError::new(
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                crate::report::ErrorCode::PathConflict
            } else {
                crate::report::ErrorCode::UnsupportedEnvironment
            },
            format!(
                "No-replace directory publication failed: {e}. Preserve the occupied path and restore the recorded location before resuming."
            ),
        ));
    }
    Ok(())
}
