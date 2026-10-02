use crate::{cli::SetupRequest, registry::config::RegistryBinding, report::Error};
use serde::{Deserialize, Deserializer, Serialize, de};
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
    str::FromStr,
};

pub(crate) const MARKER: &str = ".weforge-owner";
pub(crate) const POINTER: &str = "weforge.operation";
/// The choices a setup recorded when it started and keeps on every resume.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes-or-no choices, each its own flag"
)]
pub struct Choices {
    pub private: bool,
    pub(crate) alias: String,
    pub(crate) protect_key: bool,
    pub(crate) no_install: bool,
    pub(crate) no_startup: bool,
    pub(crate) external_node: bool,
    pub(crate) no_commit: bool,
    pub no_update_existing: bool,
}
impl Choices {
    #[must_use]
    pub fn from_request(r: &SetupRequest) -> Self {
        Self {
            private: r.private.unwrap_or(true),
            alias: r.alias.clone().unwrap_or_default(),
            protect_key: r.protect_key.unwrap_or(false),
            no_install: r.no_install.unwrap_or(false),
            no_startup: r.no_startup.unwrap_or(false) || r.external_node.unwrap_or(false),
            external_node: r.external_node.unwrap_or(false),
            no_commit: r.no_commit.unwrap_or(false),
            no_update_existing: r.no_update_existing.unwrap_or(false),
        }
    }
    pub(crate) fn check(&self, r: &SetupRequest) -> Result<(), Error> {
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
                return Err(Error::new(
                    crate::report::ErrorCode::ChoiceConflict,
                    format!(
                        "Explicit {name} conflicts with recorded choice {recorded}. Omit the option to retain it."
                    ),
                ));
            }
        }
        if r.alias.as_ref().is_some_and(|a| a != &self.alias) {
            return Err(Error::new(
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
    /// Read the identity of a directory owned by the current user.
    ///
    /// # Errors
    ///
    /// Returns `state_conflict` if metadata cannot be read or the path is not an
    /// ordinary directory owned by the current user.
    pub fn read(p: &Path) -> Result<Self, Error> {
        let m = fs::symlink_metadata(p).map_err(|e| io_error(&e))?;
        if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() {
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
    pub(crate) head_commit: Option<String>,
    pub(crate) head_blob: Option<String>,
    pub(crate) head_mode: Option<String>,
    pub(crate) index_blob: Option<String>,
    pub(crate) index_mode: Option<String>,
    pub(crate) index_flags: String,
    pub working_before: String,
    pub(crate) working_before_digest: String,
    pub working_after: String,
    pub(crate) working_after_digest: String,
    pub suffix: String,
    pub(crate) suffix_digest: String,
    pub(crate) device: u64,
    pub(crate) inode: u64,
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
    pub(crate) mode: String,
    pub digest: String,
    pub(crate) skipped: bool,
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
pub(crate) struct NodePolicy {
    pub(crate) no_startup: bool,
    pub(crate) external_node: bool,
}

/// The immutable initial state a public operation asks the seed to verify.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedTarget {
    pub rid: String,
    pub creator_nid: String,
    pub branch: String,
    pub initial_commit: String,
}

/// The local record that this CLI observed a verified target. Nothing in it
/// came signed from the seed; `url` is the status `url` exactly as returned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedConfirmation {
    pub confirmed_at: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicSeedState {
    pub registry: RegistryBinding,
    pub target: Option<SeedTarget>,
    pub confirmation: Option<SeedConfirmation>,
}

impl<'de> Deserialize<'de> for PublicSeedState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = PublicSeedState;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a closed public seed state object")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: de::MapAccess<'de>,
            {
                let mut registry = None;
                let mut target = None;
                let mut confirmation = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "registry" => {
                            if registry.is_some() {
                                return Err(de::Error::duplicate_field("registry"));
                            }
                            registry = Some(map.next_value()?);
                        }
                        "target" => {
                            if target.is_some() {
                                return Err(de::Error::duplicate_field("target"));
                            }
                            target = Some(map.next_value()?);
                        }
                        "confirmation" => {
                            if confirmation.is_some() {
                                return Err(de::Error::duplicate_field("confirmation"));
                            }
                            confirmation = Some(map.next_value()?);
                        }
                        other => return Err(de::Error::unknown_field(other, PUBLIC_SEED_FIELDS)),
                    }
                }
                Ok(PublicSeedState {
                    registry: registry.ok_or_else(|| de::Error::missing_field("registry"))?,
                    target: target.ok_or_else(|| de::Error::missing_field("target"))?,
                    confirmation: confirmation
                        .ok_or_else(|| de::Error::missing_field("confirmation"))?,
                })
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

const PUBLIC_SEED_FIELDS: &[&str] = &["registry", "target", "confirmation"];
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PolicyUpdate {
    pub(crate) before: NodePolicy,
    pub(crate) after: NodePolicy,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Created,
    Adopted,
}
/// One `weforge new` or `init` setup, from its first step to readiness. It is
/// persisted as the operation journal (`operation.json`), which the Git-local
/// `weforge.operation` pointer names; those on-disk names predate this type.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Setup {
    #[serde(default)]
    pub origin: Origin,
    #[serde(default)]
    pub starting_head: Option<String>,
    pub schema_version: u32,
    pub id: String,
    pub path: PathBuf,
    pub parent: PathBuf,
    pub(crate) name: String,
    pub home: PathBuf,
    pub(crate) parent_identity: FileIdentity,
    pub directory: Option<FileIdentity>,
    pub git_directory: Option<FileIdentity>,
    pub prepared_directory: Option<FileIdentity>,
    pub(crate) temporary: PathBuf,
    #[serde(rename = "policy")]
    pub choices: Choices,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_seed: Option<PublicSeedState>,
    #[serde(default)]
    pub(crate) policy_updates: Vec<PolicyUpdate>,
    pub(crate) branch: Option<String>,
    pub tools: BTreeMap<String, PathBuf>,
    pub profile: Option<PathBuf>,
    pub did: Option<String>,
    pub(crate) template_version: Option<String>,
    pub(crate) path_intents: BTreeMap<PathBuf, String>,
    #[serde(default)]
    pub scaffold: BTreeMap<String, ScaffoldPath>,
    #[serde(default)]
    pub(crate) attribution: BTreeMap<String, String>,
    #[serde(default)]
    pub commit_transaction: Option<CommitTransaction>,
    pub initial_commit: Option<String>,
    pub prepared_identity: Option<serde_json::Value>,
    pub rid: Option<String>,
    #[serde(default)]
    pub(crate) native_staging: Option<FileIdentity>,
    #[serde(default)]
    pub native_directory: Option<FileIdentity>,
    pub transitions: BTreeMap<String, Transition>,
    pub warnings: Vec<String>,
}
impl Setup {
    /// The recorded scaffold path, or a state conflict when the journal no
    /// longer records the path being reconciled.
    pub(crate) fn scaffold_mut(&mut self, path: &str) -> Result<&mut ScaffoldPath, Error> {
        self.scaffold.get_mut(path).ok_or_else(|| {
            conflict("The setup journal no longer records a generated path it is reconciling; inspect the journal before resuming.")
        })
    }

    pub(crate) fn new(
        parent: PathBuf,
        name: String,
        home: PathBuf,
        choices: Choices,
    ) -> Result<Self, Error> {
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
            choices,
            public_seed: None,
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
    /// Record adoption of an existing project and its Git directory.
    ///
    /// # Errors
    ///
    /// Returns `state_conflict` when the project has no parent or its basename is
    /// not UTF-8. Passes through setup creation and directory identity errors
    /// (`state_conflict`).
    pub fn adopt(
        path: &Path,
        home: PathBuf,
        choices: Choices,
        branch: String,
        starting_head: Option<String>,
    ) -> Result<Self, Error> {
        let parent = path
            .parent()
            .ok_or_else(|| conflict("Project root has no parent."))?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| conflict("Project basename must be UTF-8."))?;
        let mut setup = Self::new(parent.to_owned(), name.to_owned(), home, choices)?;
        setup.origin = Origin::Adopted;
        if !setup.choices.no_update_existing {
            setup.schema_version = 2;
        }
        setup.directory = Some(FileIdentity::read(path)?);
        setup.git_directory = Some(FileIdentity::read(&path.join(".git"))?);
        setup.branch = Some(branch);
        setup.starting_head = starting_head;
        setup
            .transitions
            .insert("adoption".into(), Transition::Intent);
        Ok(setup)
    }
    pub(crate) fn update_node_policy(&mut self, request: &SetupRequest) -> Result<(), Error> {
        self.choices.check(request)?;
        let before = NodePolicy {
            no_startup: self.choices.no_startup,
            external_node: self.choices.external_node,
        };
        let external_node = before.external_node || request.external_node == Some(true);
        let no_startup = before.no_startup || external_node || request.no_startup == Some(true);
        if no_startup != before.no_startup || external_node != before.external_node {
            self.choices.no_startup = no_startup;
            self.choices.external_node = external_node;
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
    pub fn set_public_seed(&mut self, seed: PublicSeedState) {
        self.schema_version = match self.origin {
            Origin::Created => 5,
            Origin::Adopted => 6,
        };
        self.choices.private = false;
        self.public_seed = Some(seed);
    }
    #[must_use]
    pub fn journal(&self) -> PathBuf {
        journal_path(&self.home, &self.path)
    }
    /// Write the setup journal durably.
    ///
    /// # Errors
    ///
    /// Returns `state_conflict` when the journal cannot be serialized. Passes
    /// through atomic write errors (`state_conflict`).
    pub fn save(&self) -> Result<(), Error> {
        atomic_write(
            &self.journal(),
            &serde_json::to_vec_pretty(self).map_err(|_| conflict("Cannot serialize journal."))?,
        )
    }
    /// Record a stage transition and save the journal.
    ///
    /// # Errors
    ///
    /// Passes through journal serialization and atomic write errors from
    /// `Self::save` (`state_conflict`).
    pub fn transition(&mut self, name: &str, value: Transition) -> Result<(), Error> {
        self.transitions.insert(name.into(), value);
        self.save()
    }
    #[must_use]
    pub fn complete(&self, name: &str) -> bool {
        self.transitions.get(name) == Some(&Transition::Complete)
    }
}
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
pub(crate) fn operation_dir(home: &Path, target: &Path) -> PathBuf {
    let hash = format!("{:x}", Sha256::digest(target.as_os_str().as_bytes()));
    root(home).join("operations").join(hash)
}
#[must_use]
pub fn journal_path(home: &Path, target: &Path) -> PathBuf {
    operation_dir(home, target).join("operation.json")
}
#[must_use]
pub fn io_error(e: &std::io::Error) -> Error {
    Error::new(
        crate::report::ErrorCode::StateConflict,
        format!("Filesystem operation failed: {e}. Inspect the recorded paths before resuming."),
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
                "A path component is a symlink; restore the recorded ordinary path.",
            ));
        }
    }
    Ok(())
}
/// Create missing path components as private directories.
///
/// # Errors
///
/// Returns `state_conflict` for filesystem failures or a non-directory destination.
/// Passes through path validation, recursive directory creation and directory sync
/// errors (`state_conflict`).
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
            "Recovery directory must be owned by this user with mode 0700; restore its private permissions.",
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
/// Read a setup journal and validate its schema and recorded evidence.
///
/// # Errors
///
/// Returns `state_conflict` for filesystem failures, malformed or unsupported
/// journals, inconsistent paths or identity, or invalid adoption evidence. Passes
/// through path, directory, secure file and schema validation errors
/// (`state_conflict`).
pub fn load(p: &Path) -> Result<Setup, Error> {
    plain_path(p)?;
    verify_private_dir(
        p.parent()
            .ok_or_else(|| conflict("Journal has no directory."))?,
    )?;
    let mut f = secure_file(p)?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut f, &mut bytes).map_err(|e| io_error(&e))?;
    let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
        conflict(
            "Malformed or unsupported setup journal; restore the recorded state and use a compatible WeForge version before resuming.",
        )
    })?;
    if matches!(
        raw.get("schema_version")
            .and_then(serde_json::Value::as_u64),
        Some(3 | 4)
    ) {
        return Err(conflict(&format!(
            "The setup journal at {} was written by the retired development seed protocol. This version cannot resume or re-publish that project; the local project and its Radicle repository remain intact and usable as they are.",
            p.display()
        )));
    }
    let public_field = raw.get("public_seed").is_some();
    let origin_field = raw.get("origin").is_some();
    let setup: Setup = serde_json::from_slice(&bytes).map_err(|_| {
        conflict(
            "Malformed or unsupported setup journal; restore the recorded state and use a compatible WeForge version before resuming.",
        )
    })?;
    if !matches!(setup.schema_version, 1..=2 | 5..=6) {
        return Err(conflict(
            "Unsupported journal schema; use a compatible WeForge version.",
        ));
    }
    if setup.journal() != p
        || setup.path != setup.parent.join(&setup.name)
        || setup.temporary != setup.parent.join(format!(".weforge-{}", setup.id))
        || uuid::Uuid::parse_str(&setup.id).is_err()
        || crate::cli::validate_name(&setup.name).is_err()
    {
        return Err(conflict(
            "Journal paths or identity do not match their recorded location.",
        ));
    }
    if setup.origin == Origin::Adopted {
        plain_path(&setup.path)?;
        plain_path(&setup.parent)?;
        if fs::canonicalize(&setup.path).map_err(|e| io_error(&e))? != setup.path
            || fs::canonicalize(&setup.parent).map_err(|e| io_error(&e))? != setup.parent
            || setup.directory.is_none()
            || setup.git_directory.is_none()
            || setup
                .branch
                .as_ref()
                .is_none_or(std::string::String::is_empty)
        {
            return Err(conflict(
                "Adoption journal paths or ownership evidence are invalid; restore the original record.",
            ));
        }
    }
    validate_schema(&setup, public_field, origin_field)?;
    Ok(setup)
}

fn validate_schema(setup: &Setup, public_field: bool, origin_field: bool) -> Result<(), Error> {
    if setup.schema_version == 1 {
        if public_field || !setup.choices.private {
            return Err(conflict(
                "Schema 1 cannot represent a public-created setup; restore the original private journal.",
            ));
        }
        if setup.origin == Origin::Adopted && !setup.choices.no_update_existing {
            return Err(conflict(
                "Adoption journal paths or ownership evidence are invalid; restore the original record.",
            ));
        }
        if setup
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
    if setup.schema_version == 2 {
        if public_field {
            return Err(conflict(
                "Schema 2 cannot contain public recovery state; restore the original private journal.",
            ));
        }
        if setup.origin != Origin::Adopted
            || setup.choices.no_update_existing
            || !setup.choices.private
        {
            return Err(conflict(
                "Schema 2 is only valid for default private adoption; restore the original record.",
            ));
        }
        return validate_action_records(setup);
    }
    if setup.schema_version == 5 {
        if setup.origin != Origin::Created
            || setup.choices.private
            || setup.choices.no_update_existing
            || !public_field
            || setup.public_seed.is_none()
            || setup.starting_head.is_some()
            || setup.transitions.contains_key("adoption")
            || setup.scaffold.values().any(|record| {
                record.action == Some(ScaffoldAction::Append) || record.append.is_some()
            })
        {
            return Err(conflict(
                "Schema 5 is only valid for public-created setups without adoption evidence; restore the original record.",
            ));
        }
        return validate_public_state(setup);
    }

    if setup.origin != Origin::Adopted
        || !origin_field
        || setup.choices.private
        || !public_field
        || setup.public_seed.is_none()
        || setup.directory.is_none()
        || setup.git_directory.is_none()
        || setup
            .branch
            .as_deref()
            .is_none_or(|branch| !valid_branch_name(branch))
        || setup
            .starting_head
            .as_deref()
            .is_some_and(|head| !valid_object_id(head))
        || !setup.transitions.contains_key("adoption")
        || setup.prepared_directory.is_some()
        || setup.transitions.contains_key("publication")
    {
        return Err(conflict(
            "Schema 6 is only valid for public-adopted setups without created-directory evidence; restore the original record.",
        ));
    }
    if setup.choices.no_update_existing {
        if setup
            .scaffold
            .values()
            .any(|record| record.action.is_some() || record.append.is_some())
        {
            return Err(conflict(
                "Schema 6 override adoption cannot contain scaffold action evidence; restore the original record.",
            ));
        }
    } else {
        validate_action_records(setup)?;
    }
    validate_public_state(setup)
}

fn validate_public_state(setup: &Setup) -> Result<(), Error> {
    let seed = setup.public_seed.as_ref().ok_or_else(|| {
        conflict("Public setup has no recorded seed state; restore the original record.")
    })?;
    if crate::registry::config::RegistryConfig::from_binding(&seed.registry).is_none() {
        return Err(conflict(
            "Public registry binding is malformed; restore the original record.",
        ));
    }
    let target_required = ["local_ready", "seed_verified", "ready"]
        .iter()
        .any(|name| setup.transitions.contains_key(*name));
    if target_required && seed.target.is_none() {
        return Err(conflict(
            "Public local readiness has no immutable target; restore the original record.",
        ));
    }
    if seed.target.is_some() != setup.complete("local_ready") {
        return Err(conflict(
            "Public target and local-readiness transition disagree; restore the original record.",
        ));
    }
    if let Some(target) = &seed.target {
        validate_seed_target(target, setup)?;
    }
    if seed.confirmation.is_some() != setup.complete("seed_verified") {
        return Err(conflict(
            "Public seed confirmation and its verification transition disagree; restore the original record.",
        ));
    }
    if setup.complete("ready") && !setup.complete("seed_verified") {
        return Err(conflict(
            "Public readiness requires a recorded seed confirmation; restore the original record.",
        ));
    }
    if let Some(confirmation) = &seed.confirmation {
        validate_confirmation(confirmation)?;
    }
    Ok(())
}

fn validate_confirmation(confirmation: &SeedConfirmation) -> Result<(), Error> {
    if time::OffsetDateTime::parse(
        &confirmation.confirmed_at,
        &time::format_description::well_known::Rfc3339,
    )
    .is_err()
        || !valid_confirmation_url(&confirmation.url)
    {
        return Err(conflict(
            "Public seed confirmation is malformed; restore the original record.",
        ));
    }
    Ok(())
}

/// The status `url` is recorded verbatim: it must only be present and bounded.
pub(crate) fn valid_confirmation_url(url: &str) -> bool {
    !url.is_empty() && url.len() <= MAX_CONFIRMATION_URL_BYTES
}
pub(crate) const MAX_CONFIRMATION_URL_BYTES: usize = 4096;

#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
fn validate_action_records(setup: &Setup) -> Result<(), Error> {
    for (path, record) in &setup.scaffold {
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
                let automatic = !setup.choices.no_commit;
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

fn validate_seed_target(target: &SeedTarget, setup: &Setup) -> Result<(), Error> {
    let creator = setup
        .did
        .as_deref()
        .and_then(|did| did.strip_prefix("did:key:"))
        .ok_or_else(|| {
            conflict("Public target has no canonical creator NID; restore the original record.")
        })?;
    let branch = setup.branch.as_deref().ok_or_else(|| {
        conflict("Public target has no recorded branch; restore the original record.")
    })?;
    if target.rid != setup.rid.as_deref().unwrap_or_default()
        || target.creator_nid != creator
        || target.branch != format!("refs/heads/{branch}")
        || target.initial_commit != setup.initial_commit.as_deref().unwrap_or_default()
        || !valid_public_object_id(&target.initial_commit)
        || !target.branch.starts_with("refs/heads/")
        || !::radicle::identity::Did::from_str(&format!("did:key:{}", target.creator_nid))
            .is_ok_and(|did| did.to_string() == format!("did:key:{}", target.creator_nid))
    {
        return Err(conflict(
            "Public immutable target does not match the recorded project; restore the original record.",
        ));
    }
    Ok(())
}

fn valid_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_branch_name(value: &str) -> bool {
    !value.is_empty()
        && value != "@"
        && !value.starts_with("refs/")
        && !value.ends_with('/')
        && !value.contains("..")
        && !value.contains("@{")
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte))
        && value.split('/').all(|part| {
            part != "."
                && part != ".."
                && !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && Path::new(part).extension() != Some(std::ffi::OsStr::new("lock"))
        })
}

fn valid_public_object_id(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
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

fn invalid_action(path: &str) -> Error {
    conflict(&format!(
        "Malformed or unsupported scaffold action for {path}; use a compatible WeForge version and restore the original journal."
    ))
}
/// Atomically replace a record with a synced private file.
///
/// # Errors
///
/// Returns `state_conflict` when the record has no parent or a filesystem operation
/// fails. Passes through parent path validation and directory sync errors
/// (`state_conflict`).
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
    _operation: LockedFile,
    _installation: LockedFile,
}
impl Locks {
    pub(crate) fn acquire(home: &Path, target: &Path) -> Result<Self, Error> {
        let root = root(home);
        secure_dir(&root)?;
        let installation = lock(&root.join("installation-profile.lock"))?;
        secure_dir(&root.join("operations"))?;
        let operation = operation_dir(home, target);
        secure_dir(&operation)?;
        let operation = lock(&operation.join("operation.lock"))?;
        Ok(Self {
            _installation: installation,
            _operation: operation,
        })
    }
}
fn lock(p: &Path) -> Result<LockedFile, Error> {
    let f = open_lock(p)?;
    if !try_lock(&f)? {
        return Err(Error::new(
            crate::report::ErrorCode::Busy,
            "Another WeForge process holds the installation/profile or setup lock. Retry after it exits.",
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
/// through directory and lock file errors (`state_conflict`), unavailable advisory
/// locking (`unsupported_environment`) and cancellation (`interrupted`).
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
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())
        .map_err(|_| conflict("Invalid temporary path."))?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())
        .map_err(|_| conflict("Invalid target path."))?;
    // renameat2(RENAME_NOREPLACE) on Linux, renameatx_np(RENAME_EXCL) on macOS.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = rustix::fs::renameat_with(
        rustix::fs::CWD,
        &from,
        rustix::fs::CWD,
        &to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(std::io::Error::from);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result: std::io::Result<()> = Err(std::io::ErrorKind::Unsupported.into());
    if let Err(e) = result {
        return Err(Error::new(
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{LockedFile, open_lock, try_lock};

    #[test]
    fn dropping_a_held_lock_releases_it_while_a_duplicate_descriptor_stays_open() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation.lock");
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
