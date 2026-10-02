//! Setup-only Git plumbing, with a separate tree index and checked publication.
use crate::{
    report::Error,
    scaffold,
    setup::{Boundary, Environment},
    state::{self, CommitTransaction, ScaffoldAction, ScaffoldPath, Setup, Transition},
};
use rustix::fs::{AtFlags, Mode, OFlags};
use std::{
    ffi::{CString, OsStr},
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

fn conflict() -> Error {
    state::conflict(
        "Setup commit conflicts with current HEAD, index, or generated paths. Preserve your work; commit the intended setup paths manually (including any resolved edits), then resume. If index.lock exists, inspect the owning Git process before removing it; WeForge never assumes a lock is stale.",
    )
}
fn output(
    env: &Environment,
    setup: &Setup,
    args: &[&str],
    index: Option<&Path>,
) -> Result<crate::process::ProcessOutput, Error> {
    let directory = OwnedDirectory::git(setup)?;
    // These commands operate on objects and explicit index entries only. Keep
    // Git's setup_work_tree from chdir-ing back through the mutable root path.
    let mut arguments = vec![
        "--git-dir=.",
        "--work-tree=.",
        "-c",
        "core.hooksPath=/dev/null",
    ];
    arguments.extend_from_slice(args);
    env.processes
        .git_in_directory(&directory.file, &arguments, index)
}
fn git(
    env: &Environment,
    setup: &Setup,
    args: &[&str],
    index: Option<&Path>,
) -> Result<String, Error> {
    let out = output(env, setup, args, index)?;
    if !out.status.success() {
        return Err(conflict());
    }
    Ok(out.stdout.trim_end_matches('\n').into())
}
fn head(env: &Environment, setup: &Setup) -> Result<Option<String>, Error> {
    let out = output(
        env,
        setup,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        None,
    )?;
    if out.status.success() {
        Ok(Some(out.stdout.trim().into()))
    } else if out.status.code() == Some(1) {
        Ok(None)
    } else {
        Err(conflict())
    }
}
// Ask Git about only the target and exact ancestors. Return statuses/object types,
// never user pathnames: even a colliding subtree can exceed the capture limit or
// contain non-UTF-8 names. Comparing the index to an empty tree includes deletions
// from the worktree and intent-to-add, without reading or changing the worktree.
pub(crate) fn scaffold_path_owned(
    setup: &Setup,
    env: &Environment,
    path: &str,
) -> Result<bool, Error> {
    let empty = git(env, setup, &["hash-object", "-t", "tree", "--stdin"], None)?;
    let current = head(env, setup)?;
    let mut candidate = Some(path);
    while let Some(checked) = candidate {
        let literal = format!(":(top,literal){checked}");
        // A literal trailing slash also matches gitlinks. Exclude only actual
        // descendants with a glob, escaping the ancestor itself literally.
        let escaped: String = checked
            .chars()
            .flat_map(|c| {
                if "\\*?[]".contains(c) {
                    vec!['\\', c]
                } else {
                    vec![c]
                }
            })
            .collect();
        let descendants = format!(":(top,glob,exclude){escaped}/**");
        let mut args = vec![
            "diff-index",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--ita-visible-in-index",
            &empty,
            "--",
            &literal,
        ];
        // A directory containing unrelated siblings is a safe ancestor. Only
        // the target itself includes descendants in its collision query.
        if checked != path {
            args.push(&descendants);
        }
        match output(env, setup, &args, None)?.status.code() {
            Some(0) => {}
            Some(1) => return Ok(true),
            _ => return Err(conflict()),
        }
        if let Some(h) = &current {
            let entry = git(
                env,
                setup,
                &["--literal-pathspecs", "ls-tree", "-z", h, "--", checked],
                None,
            )?;
            let kind = if entry.is_empty() {
                None
            } else {
                let Some((info, actual_path)) = entry
                    .strip_suffix('\0')
                    .and_then(|entry| entry.split_once('\t'))
                else {
                    return Err(conflict());
                };
                let fields: Vec<_> = info.split(' ').collect();
                if actual_path != checked || fields.len() != 3 {
                    return Err(conflict());
                }
                Some(fields[1])
            };
            match kind {
                None => {}
                Some("tree") if checked != path => {}
                Some("tree" | "blob" | "commit") => return Ok(true),
                _ => return Err(conflict()),
            }
        }
        candidate = checked.rsplit_once('/').map(|(parent, _)| parent);
    }
    Ok(false)
}
fn branch(env: &Environment, setup: &Setup) -> Result<String, Error> {
    let actual = git(env, setup, &["symbolic-ref", "--quiet", "HEAD"], None)?;
    if Some(actual.as_str())
        != setup
            .branch
            .as_ref()
            .map(|b| format!("refs/heads/{b}"))
            .as_deref()
    {
        return Err(conflict());
    }
    Ok(actual)
}
fn ancestor(env: &Environment, setup: &Setup, old: &str, new: &str) -> Result<bool, Error> {
    let out = output(env, setup, &["merge-base", "--is-ancestor", old, new], None)?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(conflict()),
    }
}
fn config(env: &Environment, setup: &Setup, key: &str) -> Result<Option<String>, Error> {
    let out = output(env, setup, &["config", "--get", key], None)?;
    if out.status.success() {
        Ok(Some(out.stdout.trim_end_matches('\n').into()))
    } else if out.status.code() == Some(1) {
        Ok(None)
    } else {
        Err(conflict())
    }
}
fn attribution(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    let key = crate::radicle::git_email_key(setup.did.as_deref().ok_or_else(conflict)?)?;
    crate::cli::validate_alias(&setup.choices.alias)?;
    if setup.choices.alias.contains(['<', '>']) {
        return Err(state::conflict(
            "Native alias contains Git identity delimiters; choose a valid native alias before setup.",
        ));
    }
    for (field, default) in [
        ("name", setup.choices.alias.clone()),
        ("email", format!("{key}@users.weforge.invalid")),
    ] {
        let config_key = format!("user.{field}");
        let step = format!("attribution_{field}");
        let observed = config(env, setup, &config_key)?;
        let value = setup
            .attribution
            .get(field)
            .cloned()
            .or_else(|| observed.clone())
            .unwrap_or(default);
        if value.trim().is_empty() || value.contains(['\n', '\r', '\0', '<', '>']) {
            return Err(state::conflict(
                "Git attribution is empty or invalid; correct the effective user.name/user.email config before resuming.",
            ));
        }
        for role in ["AUTHOR", "COMMITTER"] {
            let variable = format!("GIT_{role}_{}", field.to_ascii_uppercase());
            if env
                .processes
                .variables
                .get(OsStr::new(&variable))
                .is_some_and(|v| v != OsStr::new(&value))
            {
                return Err(state::conflict(&format!(
                    "{variable} conflicts with recorded Git attribution; unset it or match {config_key}, then resume."
                )));
            }
        }
        if observed.as_ref().is_some_and(|v| v != &value) {
            return Err(state::conflict(
                "Effective Git attribution changed; restore the recorded configuration before resuming.",
            ));
        }
        if observed.is_none() {
            if setup.transitions.contains_key(&step) {
                return Err(state::conflict(
                    "Attribution write has no matching readback; restore the recorded local Git field before resuming.",
                ));
            }
            setup.attribution.insert(field.into(), value.clone());
            setup.transition(&step, Transition::Intent)?;
            env.checkpoint(Boundary::AttributionIntent, setup)?;
            setup.transition(&step, Transition::Uncertain)?;
            git(
                env,
                setup,
                &["config", "--local", &config_key, &value],
                None,
            )?;
            state::sync_file(&setup.path.join(".git/config"))?;
            state::sync_dir(&setup.path.join(".git"))?;
            env.checkpoint(Boundary::AttributionWritten, setup)?;
            if config(env, setup, &config_key)?.as_ref() != Some(&value) {
                return Err(conflict());
            }
        }
        setup.attribution.insert(field.into(), value);
        setup.transition(&step, Transition::Complete)?;
    }
    Ok(())
}
// Hold verified directories across every local effect. Replacing a pathname
// after open cannot redirect creation, readback, rename, cleanup, or Git's cwd.
struct OwnedDirectory {
    file: File,
}
impl OwnedDirectory {
    fn git(setup: &Setup) -> Result<Self, Error> {
        state::plain_path(&setup.path.join(".git/config"))?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(
                (OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC)
                    .bits()
                    .cast_signed(),
            )
            .open(&setup.path)
            .map_err(|e| state::io_error(&e))?;
        let root = Self { file };
        root.verify_identity(setup.directory.as_ref())?;
        let git = root.child(".git")?;
        git.verify_identity(setup.git_directory.as_ref())?;
        Ok(git)
    }
    fn verify_identity(&self, expected: Option<&state::FileIdentity>) -> Result<(), Error> {
        let m = self.file.metadata().map_err(|e| state::io_error(&e))?;
        if expected.is_none_or(|e| e.device != m.dev() || e.inode != m.ino()) {
            return Err(conflict());
        }
        Ok(())
    }
    fn name(name: &str) -> Result<CString, Error> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
            return Err(conflict());
        }
        CString::new(name).map_err(|_| conflict())
    }
    fn open(&self, name: &str, flags: OFlags) -> Result<File, std::io::Error> {
        let name = Self::name(name).map_err(std::io::Error::other)?;
        Ok(File::from(rustix::fs::openat(
            &self.file,
            &name,
            flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?))
    }
    fn child(&self, name: &str) -> Result<Self, Error> {
        Ok(Self {
            file: self
                .open(name, OFlags::RDONLY | OFlags::DIRECTORY)
                .map_err(|e| state::io_error(&e))?,
        })
    }
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        let mut file = match self.open(name, OFlags::RDONLY | OFlags::NONBLOCK) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(conflict()),
        };
        if !file.metadata().map_err(|e| state::io_error(&e))?.is_file() {
            return Err(conflict());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| state::io_error(&e))?;
        Ok(Some(bytes))
    }
    fn create(&self, name: &str) -> Result<File, Error> {
        self.open(name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)
            .map_err(|_| conflict())
    }
    fn same_entry(&self, name: &str, file: &File) -> Result<bool, Error> {
        let name = Self::name(name)?;
        let Ok(entry) = rustix::fs::statat(&self.file, &name, AtFlags::SYMLINK_NOFOLLOW) else {
            return Ok(false);
        };
        // Compare raw stat fields of one type: on Apple st_dev is i32, while
        // MetadataExt::dev() is u64.
        let held = rustix::fs::fstat(file).map_err(state::errno_error)?;
        Ok(entry.st_dev == held.st_dev && entry.st_ino == held.st_ino)
    }
    fn unlink(&self, name: &str, flags: AtFlags) -> Result<(), Error> {
        let name = Self::name(name)?;
        rustix::fs::unlinkat(&self.file, &name, flags).map_err(state::errno_error)
    }
}
fn index_digest(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(scaffold::digest)
}
struct IndexLock {
    directory: OwnedDirectory,
    file: File,
    published: bool,
}
impl IndexLock {
    fn acquire(setup: &Setup) -> Result<Self, Error> {
        let directory = OwnedDirectory::git(setup)?;
        let file = directory.create("index.lock")?;
        Ok(Self {
            directory,
            file,
            published: false,
        })
    }
    fn verify(&self) -> Result<(), Error> {
        if !self.directory.same_entry("index.lock", &self.file)? {
            return Err(conflict());
        }
        Ok(())
    }
    fn index(&self) -> Result<Option<Vec<u8>>, Error> {
        self.directory.read("index")
    }
    fn publish(&mut self, bytes: &[u8], setup: &Setup, env: &mut Environment) -> Result<(), Error> {
        self.verify()?;
        self.file
            .write_all(bytes)
            .map_err(|e| state::io_error(&e))?;
        self.file.sync_all().map_err(|e| state::io_error(&e))?;
        env.checkpoint(Boundary::BeforeIndexRename, setup)?;
        let transaction = setup.commit_transaction.as_ref().ok_or_else(conflict)?;
        branch(env, setup)?;
        if head(env, setup)?.as_ref() != Some(&transaction.candidate) {
            return Err(conflict());
        }
        revalidate_append_inputs(setup, env, false)?;
        if index_digest(self.index()?.as_deref()) != transaction.old_index_digest {
            return Err(conflict());
        }
        worktree_unchanged(setup, env)?;
        let directory = &self.directory.file;
        rustix::fs::renameat(directory, c"index.lock", directory, c"index")
            .map_err(state::errno_error)?;
        self.published = true;
        self.directory
            .file
            .sync_all()
            .map_err(|e| state::io_error(&e))
    }
}
impl Drop for IndexLock {
    fn drop(&mut self) {
        if !self.published && self.verify().is_ok() {
            let _ = self.directory.unlink("index.lock", AtFlags::empty());
        }
    }
}
struct CommitScratch {
    parent: OwnedDirectory,
    directory: OwnedDirectory,
    name: String,
    files: Vec<String>,
}
impl CommitScratch {
    fn create(parent: &OwnedDirectory) -> Result<Self, Error> {
        let name = format!("weforge-commit-{}", uuid::Uuid::new_v4());
        let c_name = OwnedDirectory::name(&name)?;
        rustix::fs::mkdirat(&parent.file, &c_name, Mode::from_raw_mode(0o700))
            .map_err(state::errno_error)?;
        parent.file.sync_all().map_err(|e| state::io_error(&e))?;
        Ok(Self {
            directory: parent.child(&name)?,
            parent: OwnedDirectory {
                file: parent.file.try_clone().map_err(|e| state::io_error(&e))?,
            },
            name,
            files: vec![
                "tree-index".into(),
                "real-index".into(),
                "tree-index.lock".into(),
                "real-index.lock".into(),
            ],
        })
    }
    fn path(&self, name: &str) -> PathBuf {
        PathBuf::from(&self.name).join(name)
    }
    fn write(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        self.files.push(name.into());
        let mut file = self.directory.create(name)?;
        file.write_all(bytes).map_err(|e| state::io_error(&e))
    }
}
impl Drop for CommitScratch {
    fn drop(&mut self) {
        for name in &self.files {
            let _ = self.directory.unlink(name, AtFlags::empty());
        }
        if self
            .parent
            .same_entry(&self.name, &self.directory.file)
            .unwrap_or(false)
        {
            let _ = self.parent.unlink(&self.name, AtFlags::REMOVEDIR);
        }
    }
}
fn worktree_unchanged(setup: &Setup, env: &Environment) -> Result<(), Error> {
    for (path, record) in &setup.scaffold {
        if record.manual_resolution.is_some()
            || matches!(
                record.action,
                Some(ScaffoldAction::Satisfied | ScaffoldAction::Skip)
            )
            || (record.action.is_none() && record.skipped)
        {
            continue;
        }
        scaffold::check_ignored(setup, env, path)?;
        if record.action == Some(ScaffoldAction::Append) {
            scaffold::verify_append_worktree(setup, path, record)?;
        } else if !scaffold::matches(setup, path, record)? {
            return Err(conflict());
        }
    }
    Ok(())
}

fn record_adds_setup(record: &ScaffoldPath) -> bool {
    if record.manual_resolution.is_some() {
        return false;
    }
    match record.action {
        Some(ScaffoldAction::Create | ScaffoldAction::Append) => true,
        Some(ScaffoldAction::Satisfied | ScaffoldAction::Skip) => false,
        None => !record.skipped,
    }
}
fn committed_blob(
    setup: &Setup,
    env: &Environment,
    head: &str,
    path: &str,
    mode: &str,
) -> Result<Option<String>, Error> {
    let entry = git(env, setup, &["ls-tree", "-z", head, "--", path], None)?;
    let Some((info, actual_path)) = entry.strip_suffix('\0').and_then(|e| e.split_once('\t'))
    else {
        return Ok(None);
    };
    let parts: Vec<_> = info.split(' ').collect();
    if actual_path != path || parts.len() != 3 || parts[0] != mode || parts[1] != "blob" {
        return Ok(None);
    }
    Ok(Some(parts[2].to_owned()))
}
pub(crate) fn scaffold_resolution(
    setup: &Setup,
    env: &Environment,
    path: &str,
    record: &state::ScaffoldPath,
    bytes: &[u8],
) -> Result<Option<String>, Error> {
    let Some(head) = head(env, setup)? else {
        return Ok(None);
    };
    if record.action == Some(ScaffoldAction::Append) {
        return scaffold::commit_has_resolved_append(setup, env, &head, path, &record.mode)
            .map(|resolved| resolved.then_some(head));
    }
    if matches!(
        record.action,
        Some(ScaffoldAction::Satisfied | ScaffoldAction::Skip)
    ) {
        return Ok(None);
    }
    let Some(oid) = committed_blob(setup, env, &head, path, &record.mode)? else {
        return Ok(None);
    };
    let blob = output(env, setup, &["cat-file", "blob", &oid], None)?;
    if !blob.status.success()
        || blob.stdout.as_bytes() != bytes
        || (record.action == Some(ScaffoldAction::Create)
            && !scaffold::create_has_required_content(path, blob.stdout.as_bytes()))
        || (record.mode == "120000" && bytes != record.content.as_bytes())
    {
        return Ok(None);
    }
    Ok(Some(head))
}
fn manual_commit(setup: &Setup, env: &Environment, head: &str) -> Result<bool, Error> {
    // Manual resolution may intentionally edit generated content. Every owned
    // setup path must now be committed; never turn those edits into our commit.
    for (path, record) in &setup.scaffold {
        if matches!(
            record.action,
            Some(ScaffoldAction::Satisfied | ScaffoldAction::Skip)
        ) || (record.action.is_none() && record.skipped)
        {
            continue;
        }
        if record.action == Some(ScaffoldAction::Append) {
            if !scaffold::commit_has_resolved_append(setup, env, head, path, &record.mode)? {
                return Ok(false);
            }
            continue;
        }
        let Some(oid) = committed_blob(setup, env, head, path, &record.mode)? else {
            return Ok(false);
        };
        if record.action == Some(ScaffoldAction::Create) {
            let content = output(env, setup, &["cat-file", "blob", &oid], None)?;
            if !content.status.success()
                || !scaffold::create_has_required_content(path, content.stdout.as_bytes())
            {
                return Ok(false);
            }
        }
        if record.mode == "120000" {
            let target = output(env, setup, &["cat-file", "blob", &oid], None)?;
            if !target.status.success()
                || target.stdout != record.content
                || committed_blob(
                    setup,
                    env,
                    head,
                    ".agents/skills/weforge-radicle/SKILL.md",
                    "100644",
                )?
                .is_none()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn complete(setup: &mut Setup, oid: String) -> Result<(), Error> {
    setup.initial_commit = Some(oid);
    setup.transition("commit", Transition::Complete)
}
fn complete_automatic_manual_resolution(
    setup: &mut Setup,
    env: &mut Environment,
    oid: String,
) -> Result<(), Error> {
    if setup.origin == state::Origin::Adopted {
        attribution(setup, env)?;
    }
    complete(setup, oid)
}

fn blob_with_suffix(
    setup: &Setup,
    env: &Environment,
    oid: &str,
    suffix: &str,
) -> Result<Vec<u8>, Error> {
    let blob = output(env, setup, &["cat-file", "blob", oid], None)?;
    if !blob.status.success() {
        return Err(conflict());
    }
    let mut bytes = blob.stdout.into_bytes();
    bytes.extend_from_slice(suffix.as_bytes());
    Ok(bytes)
}

fn indexed_blob(
    setup: &Setup,
    env: &Environment,
    index: &Path,
    path: &str,
    mode: &str,
) -> Result<Option<String>, Error> {
    let entry = git(
        env,
        setup,
        &["ls-files", "--stage", "-z", "--", path],
        Some(index),
    )?;
    let Some((info, actual_path)) = entry.strip_suffix('\0').and_then(|e| e.split_once('\t'))
    else {
        return Ok(None);
    };
    let fields: Vec<_> = info.split(' ').collect();
    if actual_path != path || fields.len() != 3 || fields[0] != mode || fields[2] != "0" {
        return Ok(None);
    }
    let flags = git(
        env,
        setup,
        &["ls-files", "-v", "-z", "--", path],
        Some(index),
    )?;
    if flags != format!("H {path}\0") {
        return Ok(None);
    }
    Ok(Some(fields[1].to_owned()))
}

fn validate_append_transaction(
    setup: &Setup,
    env: &Environment,
    tx: &CommitTransaction,
    directory: &OwnedDirectory,
) -> Result<(), Error> {
    if !setup.scaffold.values().any(|record| {
        record.action == Some(ScaffoldAction::Append) && record.manual_resolution.is_none()
    }) {
        return Ok(());
    }
    let parents = git(
        env,
        setup,
        &["rev-list", "--parents", "-n", "1", &tx.candidate],
        None,
    )?;
    let mut fields = parents.split_whitespace();
    if fields.next() != Some(tx.candidate.as_str())
        || fields.next() != tx.parent.as_deref()
        || fields.next().is_some()
    {
        return Err(conflict());
    }
    let mut scratch = CommitScratch::create(directory)?;
    scratch.write("validation-index", &tx.new_index)?;
    let index = scratch.path("validation-index");
    for (path, record) in &setup.scaffold {
        if record.action != Some(ScaffoldAction::Append) || record.manual_resolution.is_some() {
            continue;
        }
        let evidence = record.append.as_ref().ok_or_else(conflict)?;
        if tx.parent.as_ref() != evidence.head_commit.as_ref() {
            return Err(conflict());
        }
        let tree_oid =
            committed_blob(setup, env, &tx.candidate, path, &record.mode)?.ok_or_else(conflict)?;
        let index_oid =
            indexed_blob(setup, env, &index, path, &record.mode)?.ok_or_else(conflict)?;
        let expected_tree = blob_with_suffix(
            setup,
            env,
            evidence.head_blob.as_deref().ok_or_else(conflict)?,
            &evidence.suffix,
        )?;
        let expected_index = blob_with_suffix(
            setup,
            env,
            evidence.index_blob.as_deref().ok_or_else(conflict)?,
            &evidence.suffix,
        )?;
        let tree_blob = output(env, setup, &["cat-file", "blob", &tree_oid], None)?;
        let index_blob = output(env, setup, &["cat-file", "blob", &index_oid], None)?;
        if !tree_blob.status.success()
            || !index_blob.status.success()
            || tree_blob.stdout.as_bytes() != expected_tree
            || index_blob.stdout.as_bytes() != expected_index
        {
            return Err(conflict());
        }
    }
    Ok(())
}

fn revalidate_append_inputs(
    setup: &Setup,
    env: &Environment,
    include_head: bool,
) -> Result<(), Error> {
    for (path, record) in &setup.scaffold {
        if record.action != Some(ScaffoldAction::Append) || record.manual_resolution.is_some() {
            continue;
        }
        let evidence = record.append.as_ref().ok_or_else(conflict)?;
        if include_head {
            scaffold::revalidate_append_baseline(setup, env, path, evidence)?;
        } else {
            scaffold::revalidate_append_index(setup, env, path, evidence)?;
        }
    }
    Ok(())
}

pub(crate) fn verify_starting_head(setup: &Setup, env: &Environment) -> Result<(), Error> {
    if setup.origin == state::Origin::Adopted
        && let Some(start) = &setup.starting_head
        && !head(env, setup)?
            .as_ref()
            .map(|h| ancestor(env, setup, start, h))
            .transpose()?
            .unwrap_or(false)
    {
        return Err(state::conflict(
            "Current history no longer descends from the adoption starting HEAD; restore the recorded branch history before resuming init.",
        ));
    }
    Ok(())
}

/// Create or recover the recorded setup commit.
///
/// # Errors
///
/// Returns `state_conflict` when HEAD, the index, generated paths or attribution
/// conflict with the record; `initial_commit_required` when a required manual commit
/// is absent; `credential_required` when Git signing fails; and `tool_failed` when
/// commit creation fails without signing. Passes through filesystem, Git execution,
/// scaffold validation, journal and checkpoint errors.
#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
pub fn ensure_commit(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    verify_starting_head(setup, env)?;
    let current = head(env, setup)?;
    for record in setup.scaffold.values() {
        if let Some(resolution) = &record.manual_resolution
            && !current
                .as_ref()
                .map(|h| ancestor(env, setup, resolution, h))
                .transpose()?
                .unwrap_or(false)
        {
            return Err(conflict());
        }
    }
    if let Some(initial) = &setup.initial_commit {
        if current.as_ref().is_some_and(|h| h == initial)
            || match &current {
                Some(h) => ancestor(env, setup, initial, h)?,
                None => false,
            }
        {
            return Ok(());
        }
        return Err(conflict());
    }
    if setup.origin == state::Origin::Created {
        attribution(setup, env)?;
    }
    branch(env, setup)?;
    if setup.origin == state::Origin::Adopted {
        if setup.choices.no_commit && setup.scaffold.values().any(record_adds_setup) {
            let warning = "Generated setup additions remain local and may be uncommitted; review and manually commit and push them to share the guidance.";
            if !setup.warnings.iter().any(|w| w == warning) {
                setup.warnings.push(warning.into());
                setup.save()?;
            }
        }
        if setup.choices.no_commit || setup.scaffold.values().all(|r| !record_adds_setup(r)) {
            attribution(setup, env)?;
            return match current {
                Some(h) => complete(setup, h),
                None => Err(Error::new(
                    crate::report::ErrorCode::InitialCommitRequired,
                    "An initial Git commit is required before Radicle initialization. Commit your chosen project files, then resume weforge init; your index has been left unchanged.",
                )),
            };
        }
    }
    if setup.choices.no_commit {
        return match current {
            Some(h) if manual_commit(setup, env, &h)? => complete(setup, h),
            _ => Err(Error::new(
                crate::report::ErrorCode::InitialCommitRequired,
                "An initial Git commit containing every selected, non-skipped scaffold path with its required file/link mode is required before Radicle initialization. Review and commit the selected files and the relative Claude skill link with its in-project target, then resume; --no-commit leaves your index alone.",
            )),
        };
    }
    if let Some(tx) = setup.commit_transaction.clone() {
        if let Some(h) = &current
            && !ancestor(env, setup, &tx.candidate, h)?
            && Some(h) != tx.parent.as_ref()
            && manual_commit(setup, env, h)?
        {
            return complete_automatic_manual_resolution(setup, env, h.clone());
        }
        return publish(setup, env, &tx);
    }
    if let Some(h) = current.as_ref()
        && manual_commit(setup, env, h)?
    {
        return complete_automatic_manual_resolution(setup, env, h.clone());
    }
    if setup.transitions.contains_key("commit") {
        return Err(state::conflict(
            "Commit preparation has uncertain effects without a recorded candidate. Inspect Git objects/signing and commit the intended setup paths manually, then resume; preparation will not be replayed.",
        ));
    }
    worktree_unchanged(setup, env)?;
    env.checkpoint(Boundary::BeforeIndexLock, setup)?;
    let mut lock = IndexLock::acquire(setup)?;
    env.checkpoint(Boundary::IndexLocked, setup)?;
    let old_index = lock.index()?;
    // Preserve the existing rejection of unresolved index stages without
    // serializing unrelated paths through the text capture API.
    if !output(
        env,
        setup,
        &[
            "diff",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--diff-filter=U",
            "--",
        ],
        None,
    )?
    .status
    .success()
    {
        return Err(conflict());
    }
    for (path, record) in &setup.scaffold {
        if !record_adds_setup(record) {
            continue;
        }
        if record.action == Some(ScaffoldAction::Append) {
            let evidence = record.append.as_ref().ok_or_else(conflict)?;
            scaffold::revalidate_append_baseline(setup, env, path, evidence)?;
            scaffold::verify_append_worktree(setup, path, record)?;
        } else if scaffold_path_owned(setup, env, path)? {
            return Err(conflict());
        }
    }
    if setup.origin == state::Origin::Adopted {
        attribution(setup, env)?;
    }
    env.checkpoint(Boundary::BeforeCommitScratch, setup)?;
    let mut temp = CommitScratch::create(&lock.directory)?;
    env.checkpoint(Boundary::CommitScratchCreated, setup)?;
    let tree_index = temp.path("tree-index");
    let real_index = temp.path("real-index");
    if let Some(bytes) = &old_index {
        temp.write("real-index", bytes)?;
    }
    setup.transition("commit", Transition::Intent)?;
    env.checkpoint(Boundary::CommitIntent, setup)?;
    setup.transition("commit", Transition::Uncertain)?;
    if let Some(h) = &current {
        git(env, setup, &["read-tree", h], Some(&tree_index))?;
    } else {
        git(env, setup, &["read-tree", "--empty"], Some(&tree_index))?;
    }
    if old_index.is_none() {
        git(env, setup, &["read-tree", "--empty"], Some(&real_index))?;
    }
    // Convert any split index in the private copy into a self-contained snapshot.
    git(
        env,
        setup,
        &["update-index", "--no-split-index"],
        Some(&real_index),
    )?;
    for (number, (path, record)) in setup.scaffold.iter().enumerate() {
        if !record_adds_setup(record) {
            continue;
        }
        let (tree_content, index_content) = if record.action == Some(ScaffoldAction::Append) {
            let evidence = record.append.as_ref().ok_or_else(conflict)?;
            (
                blob_with_suffix(
                    setup,
                    env,
                    evidence.head_blob.as_deref().ok_or_else(conflict)?,
                    &evidence.suffix,
                )?,
                blob_with_suffix(
                    setup,
                    env,
                    evidence.index_blob.as_deref().ok_or_else(conflict)?,
                    &evidence.suffix,
                )?,
            )
        } else {
            let content = record.content.as_bytes().to_vec();
            (content.clone(), content)
        };
        for (kind, index, content) in [
            ("tree", &tree_index, tree_content),
            ("real", &real_index, index_content),
        ] {
            let name = format!("blob-{number}-{kind}");
            temp.write(&name, &content)?;
            let blob = temp.path(&name);
            let oid = git(
                env,
                setup,
                &[
                    "hash-object",
                    "-w",
                    "--no-filters",
                    blob.to_str().ok_or_else(conflict)?,
                ],
                None,
            )?;
            git(
                env,
                setup,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &record.mode,
                    &oid,
                    path,
                ],
                Some(index),
            )?;
        }
    }
    let tree = git(env, setup, &["write-tree"], Some(&tree_index))?;
    let signing = output(
        env,
        setup,
        &["config", "--type=bool", "--get", "commit.gpgsign"],
        None,
    )?;
    let sign = if signing.status.success() {
        signing.stdout.trim() == "true"
    } else if signing.status.code() == Some(1) {
        false
    } else {
        return Err(conflict());
    };
    let mut args = vec![
        "commit-tree",
        &tree,
        "-m",
        "chore: initialize WeForge collaboration",
    ];
    if let Some(h) = &current {
        args.extend(["-p", h]);
    }
    if sign {
        args.push("-S");
    }
    let out = output(env, setup, &args, None).map_err(|error| {
        if sign && error.code == "tool_failed" {
            Error::new(crate::report::ErrorCode::CredentialRequired, "Git signing could not finish noninteractively. Unlock the configured credential and commit the intended setup paths manually, then resume.")
        } else {
            error
        }
    })?;
    if !out.status.success() {
        return Err(Error::new(
            if sign {
                crate::report::ErrorCode::CredentialRequired
            } else {
                crate::report::ErrorCode::ToolFailed
            },
            "Git could not create the setup commit. Unlock the configured signing credential and commit the intended setup paths manually, then resume. Hooks and clean filters are bypassed only for WeForge setup commits.",
        ));
    }
    env.checkpoint(Boundary::CommitCreated, setup)?;
    let candidate = out.stdout.trim().to_owned();
    if git(
        env,
        setup,
        &["rev-parse", &format!("{candidate}^{{tree}}")],
        None,
    )? != tree
    {
        return Err(conflict());
    }
    let commit = git(env, setup, &["cat-file", "commit", &candidate], None)?;
    for role in ["author", "committer"] {
        let expected = format!(
            "{role} {} <{}> ",
            setup.attribution["name"], setup.attribution["email"]
        );
        if !commit
            .lines()
            .take_while(|line| !line.is_empty())
            .any(|line| line.starts_with(&expected))
        {
            return Err(state::conflict(
                "Candidate attribution differs from recorded Git attribution. Restore the recorded config or commit setup manually, then resume.",
            ));
        }
    }
    let bytes = temp.directory.read("real-index")?.ok_or_else(conflict)?;
    let tx = CommitTransaction {
        parent: current,
        candidate,
        old_index_digest: index_digest(old_index.as_deref()),
        new_index_digest: scaffold::digest(&bytes),
        new_index: bytes,
    };
    setup.commit_transaction = Some(tx.clone());
    setup.save()?;
    env.checkpoint(Boundary::CommitPrepared, setup)?;
    publish_locked(setup, env, &tx, &mut lock)
}
fn publish(setup: &mut Setup, env: &mut Environment, tx: &CommitTransaction) -> Result<(), Error> {
    env.checkpoint(Boundary::BeforeIndexLock, setup)?;
    let mut lock = IndexLock::acquire(setup)?;
    env.checkpoint(Boundary::IndexLocked, setup)?;
    publish_locked(setup, env, tx, &mut lock)
}
fn publish_locked(
    setup: &mut Setup,
    env: &mut Environment,
    tx: &CommitTransaction,
    lock: &mut IndexLock,
) -> Result<(), Error> {
    if scaffold::digest(&tx.new_index) != tx.new_index_digest {
        return Err(conflict());
    }
    validate_append_transaction(setup, env, tx, &lock.directory)?;
    let reference = branch(env, setup)?;
    let observed = head(env, setup)?;
    let digest = index_digest(lock.index()?.as_deref());
    let published = match &observed {
        Some(h) => ancestor(env, setup, &tx.candidate, h)?,
        None => false,
    };
    if published {
        // A later user commit supersedes the pending index snapshot. Preserve
        // its staging verbatim; the candidate is already in recorded history.
        if observed.as_ref() != Some(&tx.candidate)
            || digest.as_deref() == Some(&tx.new_index_digest)
        {
            return complete(setup, tx.candidate.clone());
        }
        // Only exact old HEAD/index evidence permits completing a pending rename.
        if observed.as_ref() != Some(&tx.candidate) {
            return Err(conflict());
        }
        revalidate_append_inputs(setup, env, false)?;
        if digest != tx.old_index_digest {
            return Err(conflict());
        }
        worktree_unchanged(setup, env)?;
    } else {
        revalidate_append_inputs(setup, env, true)?;
        if observed != tx.parent || digest != tx.old_index_digest {
            return Err(conflict());
        }
        worktree_unchanged(setup, env)?;
        lock.verify()?;
        let zero = "0".repeat(tx.candidate.len());
        git(
            env,
            setup,
            &[
                "update-ref",
                &reference,
                &tx.candidate,
                tx.parent.as_deref().unwrap_or(&zero),
            ],
            None,
        )?;
        env.checkpoint(Boundary::RefPublished, setup)?;
        if head(env, setup)?.as_ref() != Some(&tx.candidate) {
            return Err(conflict());
        }
    }
    if index_digest(lock.index()?.as_deref()) != tx.old_index_digest {
        return Err(conflict());
    }
    lock.publish(&tx.new_index, setup, env)?;
    env.checkpoint(Boundary::IndexPublished, setup)?;
    if index_digest(lock.index()?.as_deref()).as_deref() != Some(&tx.new_index_digest) {
        return Err(conflict());
    }
    // The index readback is anchored to the original directory. Also ensure
    // the operation's published path still names it before claiming completion.
    OwnedDirectory::git(setup)?;
    complete(setup, tx.candidate.clone())
}
