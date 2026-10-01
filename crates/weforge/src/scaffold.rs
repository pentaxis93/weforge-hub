//! Embedded collaboration content and exclusive, per-path publication.
use crate::{
    report::Error,
    setup::{Boundary, Environment},
    state::{self, AppendEvidence, ScaffoldAction, ScaffoldPath, Setup, Transition},
};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
};

const MAX_DOCUMENT_BYTES: u64 = 1024 * 1024;

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn templates(name: &str) -> Vec<(&'static str, String, &'static str)> {
    let escaped: String = name
        .chars()
        .flat_map(|c| {
            if c.is_ascii_punctuation() {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect();
    vec![
        (
            "README.md",
            include_str!("../assets/scaffold/README.md").replacen("my-project", &escaped, 1),
            "100644",
        ),
        (
            "CONTRIBUTING.md",
            include_str!("../assets/scaffold/CONTRIBUTING.md").into(),
            "100644",
        ),
        (
            "AGENTS.md",
            include_str!("../assets/scaffold/AGENTS.md").into(),
            "100644",
        ),
        (
            "CLAUDE.md",
            include_str!("../assets/scaffold/CLAUDE.md").into(),
            "100644",
        ),
        (
            ".agents/skills/weforge-radicle/SKILL.md",
            include_str!("../assets/scaffold/weforge-radicle/SKILL.md").into(),
            "100644",
        ),
        (
            ".claude/skills/weforge-radicle",
            "../../.agents/skills/weforge-radicle".into(),
            "120000",
        ),
    ]
}
fn collision(path: &str) -> Error {
    state::conflict(&format!(
        "Generated path {path} is occupied, changed, ignored, or has an unsafe ancestor. Preserve it and move the conflicting content aside, or commit the intended setup paths manually before resuming."
    ))
}

// All descendant traversal uses directory descriptors and O_NOFOLLOW. An ancestor
// swapped for a symlink cannot redirect a write into its target.
struct Parent {
    dir: File,
    leaf: CString,
}
struct ObservedFile {
    bytes: Vec<u8>,
    mode: String,
    device: u64,
    inode: u64,
}
impl Parent {
    fn open(setup: &Setup, path: &str, create: bool) -> Result<Option<Self>, Error> {
        let root = CString::new(setup.path.as_os_str().as_bytes()).map_err(|_| collision(path))?;
        let fd = unsafe {
            libc::open(
                root.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(collision(path));
        }
        let mut dir = unsafe { File::from_raw_fd(fd) };
        let meta = dir.metadata().map_err(state::io_error)?;
        if setup
            .directory
            .as_ref()
            .is_none_or(|id| id.device != meta.dev() || id.inode != meta.ino())
        {
            return Err(collision(path));
        }
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            if matches!(part, "" | "." | "..") {
                return Err(collision(path));
            }
            let part = CString::new(part).map_err(|_| collision(path))?;
            if parts.peek().is_none() {
                return Ok(Some(Self { dir, leaf: part }));
            }
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            let mut fd = unsafe { libc::openat(dir.as_raw_fd(), part.as_ptr(), flags) };
            if fd < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
                if !create {
                    return Ok(None);
                }
                let result = unsafe { libc::mkdirat(dir.as_raw_fd(), part.as_ptr(), 0o755) };
                if result < 0
                    && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(collision(path));
                }
                dir.sync_all().map_err(state::io_error)?;
                fd = unsafe { libc::openat(dir.as_raw_fd(), part.as_ptr(), flags) };
            }
            if fd < 0 {
                return Err(collision(path));
            }
            dir = unsafe { File::from_raw_fd(fd) };
        }
        Err(collision(path))
    }
    fn read(&self, path: &str, mode: &str) -> Result<Option<Vec<u8>>, Error> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(collision(path))
            };
        }
        let stat = unsafe { stat.assume_init() };
        if mode == "120000" && stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
            let mut buf = vec![0; 4096];
            let n = unsafe {
                libc::readlinkat(
                    self.dir.as_raw_fd(),
                    self.leaf.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 || n as usize == buf.len() {
                return Err(collision(path));
            }
            buf.truncate(n as usize);
            return Ok(Some(buf));
        }
        if mode != "100644"
            || stat.st_mode & libc::S_IFMT != libc::S_IFREG
            || stat.st_mode & 0o111 != 0
            || stat.st_nlink != 1
            || stat.st_size < 0
            || stat.st_size as u64 > MAX_DOCUMENT_BYTES
        {
            return Err(collision(path));
        }
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(collision(path));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata().map_err(state::io_error)?;
        if !meta.is_file()
            || meta.ino() != stat.st_ino
            || meta.dev() != stat.st_dev
            || meta.nlink() != 1
            || meta.len() > MAX_DOCUMENT_BYTES
        {
            return Err(collision(path));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(state::io_error)?;
        if bytes.len() as u64 != meta.len() {
            return Err(collision(path));
        }
        Ok(Some(bytes))
    }
    fn create(&self, path: &str, record: &ScaffoldPath) -> Result<(), Error> {
        if record.mode == "120000" {
            let target = CString::new(record.content.as_str()).map_err(|_| collision(path))?;
            if unsafe { libc::symlinkat(target.as_ptr(), self.dir.as_raw_fd(), self.leaf.as_ptr()) }
                < 0
            {
                return Err(collision(path));
            }
        } else {
            let fd = unsafe {
                libc::openat(
                    self.dir.as_raw_fd(),
                    self.leaf.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o644,
                )
            };
            if fd < 0 {
                return Err(collision(path));
            }
            let mut file = unsafe { File::from_raw_fd(fd) };
            file.write_all(record.content.as_bytes())
                .map_err(state::io_error)?;
            file.sync_all().map_err(state::io_error)?;
        }
        self.dir.sync_all().map_err(state::io_error)
    }
    fn regular(&self, path: &str) -> Result<Option<ObservedFile>, Error> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(collision(path))
            };
        }
        let stat = unsafe { stat.assume_init() };
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG
            || stat.st_nlink != 1
            || stat.st_size < 0
            || stat.st_size as u64 > MAX_DOCUMENT_BYTES
        {
            return Err(collision(path));
        }
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(collision(path));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata().map_err(state::io_error)?;
        if !meta.is_file()
            || meta.ino() != stat.st_ino
            || meta.dev() != stat.st_dev
            || meta.nlink() != 1
            || meta.len() > MAX_DOCUMENT_BYTES
        {
            return Err(collision(path));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(state::io_error)?;
        if bytes.len() as u64 != meta.len() || bytes.len() as u64 > MAX_DOCUMENT_BYTES {
            return Err(collision(path));
        }
        let mode = if meta.mode() & 0o111 == 0 {
            "100644"
        } else {
            "100755"
        };
        Ok(Some(ObservedFile {
            bytes,
            mode: mode.into(),
            device: meta.dev(),
            inode: meta.ino(),
        }))
    }
    fn append(&self, path: &str, mode: &str, evidence: &AppendEvidence) -> Result<(), Error> {
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
                libc::O_RDWR | libc::O_APPEND | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(append_conflict(
                path,
                "working file could not be reopened safely",
            ));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata().map_err(state::io_error)?;
        let expected_mode = if meta.mode() & 0o111 == 0 {
            "100644"
        } else {
            "100755"
        };
        let append_size = u64::try_from(evidence.suffix.len())
            .ok()
            .and_then(|suffix| meta.len().checked_add(suffix));
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.dev() != evidence.device
            || meta.ino() != evidence.inode
            || expected_mode != mode
            || !self.same_entry(&file)?
        {
            return Err(append_conflict(
                path,
                "working file identity or mode changed",
            ));
        }
        if meta.len() > MAX_DOCUMENT_BYTES
            || append_size.is_none_or(|size| size > MAX_DOCUMENT_BYTES)
        {
            return Err(append_conflict(
                path,
                "working file exceeds the safe size bound before append",
            ));
        }
        let before = read_bounded_descriptor(&mut file, path)?;
        if before != evidence.working_before.as_bytes() {
            return Err(append_conflict(path, "working content changed"));
        }
        file.write_all(evidence.suffix.as_bytes())
            .map_err(state::io_error)?;
        file.sync_all().map_err(state::io_error)?;
        if file.metadata().map_err(state::io_error)?.len() > MAX_DOCUMENT_BYTES {
            return Err(append_conflict(
                path,
                "working file exceeds the safe size bound after append",
            ));
        }
        let after = read_bounded_descriptor(&mut file, path)?;
        if after != evidence.working_after.as_bytes() || !self.same_entry(&file)? {
            return Err(append_conflict(
                path,
                "working content changed during append",
            ));
        }
        Ok(())
    }
    fn same_entry(&self, file: &File) -> Result<bool, Error> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            return Ok(false);
        }
        let stat = unsafe { stat.assume_init() };
        let held = file.metadata().map_err(state::io_error)?;
        Ok(stat.st_dev == held.dev() && stat.st_ino == held.ino())
    }
}

fn read_bounded_descriptor(file: &mut File, path: &str) -> Result<Vec<u8>, Error> {
    file.seek(SeekFrom::Start(0)).map_err(state::io_error)?;
    let mut bytes = Vec::new();
    file.take(MAX_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(state::io_error)?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(append_conflict(
            path,
            "working file exceeds the safe size bound during readback",
        ));
    }
    Ok(bytes)
}
// Only link to the selected shared skill. A skipped custom target is not part
// of our commit, even if its pathname currently looks like an ordinary file.
fn link_target_ready(setup: &Setup) -> bool {
    let path = ".agents/skills/weforge-radicle/SKILL.md";
    let Some(record) = setup.scaffold.get(path) else {
        return false;
    };
    if record.skipped || record.transition != Transition::Complete {
        return false;
    }
    let expected = if record.action == Some(ScaffoldAction::Satisfied) {
        include_str!("../assets/scaffold/weforge-radicle/SKILL.md").as_bytes()
    } else {
        record.content.as_bytes()
    };
    matches!(Parent::open(setup, path, false).and_then(|parent| parent.map(|p| p.read(path, "100644")).unwrap_or(Ok(None))), Ok(Some(bytes)) if bytes == expected)
}
pub fn matches(setup: &Setup, path: &str, record: &ScaffoldPath) -> Result<bool, Error> {
    if record.mode == "120000" && !link_target_ready(setup) {
        return Ok(false);
    }
    Ok(match Parent::open(setup, path, false)? {
        Some(parent) => parent.read(path, &record.mode)?.is_some_and(|bytes| {
            digest(&bytes) == record.digest && bytes == record.content.as_bytes()
        }),
        None => false,
    })
}
fn ignored(setup: &Setup, env: &Environment, path: &str) -> Result<bool, Error> {
    let out = env.processes.git(
        &setup.path,
        &["check-ignore", "--no-index", "-q", "--", path],
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(state::conflict(&format!(
            "Git could not inspect ignore rules for {path}; correct the Git configuration or repository state before resuming init."
        ))),
    }
}
pub fn check_ignored(setup: &Setup, env: &Environment, path: &str) -> Result<(), Error> {
    if ignored(setup, env, path)? {
        Err(collision(path))
    } else {
        Ok(())
    }
}
fn check_unowned(setup: &Setup, env: &Environment, path: &str) -> Result<(), Error> {
    if setup.origin == state::Origin::Adopted && crate::git::scaffold_path_owned(setup, env, path)?
    {
        return Err(collision(path));
    }
    check_ignored(setup, env, path)
}
fn reconcile_owned_write(setup: &mut Setup, env: &Environment, path: &str) -> Result<(), Error> {
    let record = &setup.scaffold[path];
    if setup.origin == state::Origin::Adopted
        && record.manual_resolution.is_none()
        && crate::git::scaffold_path_owned(setup, env, path)?
    {
        let resolution =
            crate::git::scaffold_resolution(setup, env, path, record, record.content.as_bytes())?
                .ok_or_else(|| collision(path))?;
        setup.scaffold.get_mut(path).unwrap().manual_resolution = Some(resolution);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recognition {
    Absent,
    Present,
    Ambiguous,
}

#[derive(Clone)]
struct GitEntry {
    mode: String,
    oid: String,
}

struct IndexEntry {
    entry: GitEntry,
    flags: String,
}

fn git_stdout(
    setup: &Setup,
    env: &Environment,
    args: &[&str],
    path: &str,
) -> Result<String, Error> {
    let output = env.processes.git(&setup.path, args)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(state::conflict(&format!(
            "Git could not inspect {path}; repair the repository state before resuming init."
        )))
    }
}

fn parse_entry(output: &str, path: &str, tree: bool) -> Result<Option<GitEntry>, Error> {
    if output.is_empty() {
        return Ok(None);
    }
    let entries: Vec<_> = output.split_terminator('\0').collect();
    if entries.len() != 1 {
        return Err(append_conflict(path, "staging has multiple entries"));
    }
    let (metadata, observed_path) = entries[0]
        .split_once('\t')
        .ok_or_else(|| append_conflict(path, "Git returned malformed path evidence"))?;
    if observed_path != path {
        return Err(append_conflict(path, "Git returned a different path"));
    }
    let fields: Vec<_> = metadata.split_ascii_whitespace().collect();
    let valid = if tree {
        fields.len() == 3 && fields[1] == "blob"
    } else {
        fields.len() == 3 && fields[2] == "0"
    };
    if !valid {
        return Err(append_conflict(
            path,
            "Git entry is not an ordinary stage-zero blob",
        ));
    }
    Ok(Some(GitEntry {
        mode: fields[0].into(),
        oid: if tree { fields[2] } else { fields[1] }.into(),
    }))
}

fn head_entry(
    setup: &Setup,
    env: &Environment,
    head: &str,
    path: &str,
) -> Result<Option<GitEntry>, Error> {
    parse_entry(
        &git_stdout(setup, env, &["ls-tree", "-z", head, "--", path], path)?,
        path,
        true,
    )
}

fn index_entry(setup: &Setup, env: &Environment, path: &str) -> Result<Option<IndexEntry>, Error> {
    let staged = git_stdout(setup, env, &["ls-files", "--stage", "-z", "--", path], path)?;
    let Some(entry) = parse_entry(&staged, path, false)? else {
        return Ok(None);
    };
    let tagged = git_stdout(setup, env, &["ls-files", "-v", "-z", "--", path], path)?;
    let debug = git_stdout(setup, env, &["ls-files", "--debug", "--", path], path)?;
    let raw_flags = debug
        .lines()
        .last()
        .and_then(|line| line.rsplit_once("flags: ").map(|(_, flags)| flags))
        .and_then(|flags| u32::from_str_radix(flags, 16).ok())
        .ok_or_else(|| {
            state::conflict(&format!(
                "Git returned malformed index flags for {path}; repair the repository state before resuming init."
            ))
        })?;
    let expected = format!("H {path}\0");
    let intent_to_add = raw_flags & 0x2000_0000 != 0;
    let flags =
        if tagged == expected && !entry.oid.bytes().all(|byte| byte == b'0') && !intent_to_add {
            "ordinary"
        } else {
            "exceptional"
        };
    Ok(Some(IndexEntry {
        entry,
        flags: flags.into(),
    }))
}

fn blob(setup: &Setup, env: &Environment, oid: &str, path: &str) -> Result<Option<String>, Error> {
    let size = git_stdout(setup, env, &["cat-file", "-s", oid], path)?;
    let size = size
        .trim_end_matches('\n')
        .parse::<u64>()
        .map_err(|_| state::conflict("Git returned a malformed blob size."))?;
    if size > MAX_DOCUMENT_BYTES {
        return Ok(None);
    }
    match env.processes.git(&setup.path, &["cat-file", "blob", oid]) {
        Ok(output) if output.status.success() => Ok(Some(output.stdout)),
        Ok(_) => Err(state::conflict(&format!(
            "Git could not inspect {path}; repair the repository state before resuming init."
        ))),
        Err(error)
            if error.code == crate::report::ErrorCode::ToolFailed
                && error.message.ends_with(" returned non-UTF-8 output.") =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn current_head(setup: &Setup, env: &Environment, path: &str) -> Result<Option<String>, Error> {
    let output = env
        .processes
        .git(&setup.path, &["rev-parse", "--verify", "HEAD"])?;
    match output.status.code() {
        Some(0) => Ok(Some(output.stdout.trim_end_matches('\n').into())),
        Some(128) => Ok(None),
        _ => Err(state::conflict(&format!(
            "Git could not inspect HEAD for {path}; repair the repository state before resuming init."
        ))),
    }
}

fn normalized(content: &str) -> String {
    content.replace("\r\n", "\n")
}

struct ClaudeImportScan {
    count: usize,
    mentioned: bool,
}

fn scan_claude_imports(content: &str) -> ClaudeImportScan {
    let mut fence: Option<(char, usize)> = None;
    let mut count = 0;
    let mut mentioned = false;
    for line in normalized(content).lines() {
        let trimmed = line.trim_matches([' ', '\t']);
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |kind| trimmed.chars().take_while(|c| *c == kind).count());
        if let Some((open_kind, open_length)) = fence {
            if marker == Some(open_kind) && run >= open_length && trimmed[run..].is_empty() {
                fence = None;
            }
            mentioned |= line.contains("@AGENTS.md");
            continue;
        }
        if let Some(kind) = marker
            && run >= 3
        {
            fence = Some((kind, run));
            mentioned |= line.contains("@AGENTS.md");
            continue;
        }
        if trimmed == "@AGENTS.md" {
            count += 1;
        }
        mentioned |= line.contains("@AGENTS.md");
    }
    ClaudeImportScan { count, mentioned }
}

fn recognize(path: &str, content: &str) -> Recognition {
    if path == "CLAUDE.md" {
        let scan = scan_claude_imports(content);
        return if scan.count > 0 {
            Recognition::Present
        } else if scan.mentioned {
            Recognition::Ambiguous
        } else {
            Recognition::Absent
        };
    }
    let canonical = if path == "CONTRIBUTING.md" {
        include_str!("../assets/scaffold/append/CONTRIBUTING.md")
    } else {
        include_str!("../assets/scaffold/append/AGENTS.md")
    };
    let starter = if path == "CONTRIBUTING.md" {
        include_str!("../assets/scaffold/CONTRIBUTING.md")
    } else {
        include_str!("../assets/scaffold/AGENTS.md")
    };
    let text = normalized(content);
    if text.contains(normalized(canonical).trim_end())
        || text.contains(normalized(starter).trim_end())
    {
        Recognition::Present
    } else if normalized(canonical)
        .lines()
        .chain(normalized(starter).lines())
        .map(str::trim)
        .filter(|line| line.len() >= 12)
        .any(|line| text.contains(line))
        || text.contains("Radicle")
        || text.contains("weforge-radicle")
        || text.contains(".agents/skills/")
    {
        Recognition::Ambiguous
    } else {
        Recognition::Absent
    }
}

fn append_suffix(path: &str) -> Option<String> {
    let asset = match path {
        "CONTRIBUTING.md" => include_str!("../assets/scaffold/append/CONTRIBUTING.md"),
        "AGENTS.md" => include_str!("../assets/scaffold/append/AGENTS.md"),
        "CLAUDE.md" => include_str!("../assets/scaffold/CLAUDE.md"),
        _ => return None,
    };
    Some(format!("\n\n{asset}"))
}

fn appended_size_fits(content: &str, suffix: &str) -> bool {
    u64::try_from(content.len())
        .ok()
        .and_then(|size| size.checked_add(u64::try_from(suffix.len()).ok()?))
        .is_some_and(|size| size <= MAX_DOCUMENT_BYTES)
}

fn record(
    action: ScaffoldAction,
    content: String,
    mode: &str,
    skipped: bool,
    transition: Transition,
    append: Option<AppendEvidence>,
) -> ScaffoldPath {
    let content = if action == ScaffoldAction::Append {
        String::new()
    } else {
        content
    };
    ScaffoldPath {
        action: Some(action),
        append,
        manual_resolution: None,
        digest: digest(content.as_bytes()),
        content,
        mode: mode.into(),
        skipped,
        transition,
    }
}

fn append_conflict(path: &str, difference: &str) -> Error {
    state::conflict(&format!(
        "Cannot safely append guidance to {path}: {difference}. Review the preserved file and its HEAD/index state, add or repair the required section exactly once, manually commit the intended resolution, then rerun weforge init from the repository."
    ))
}

fn skip_record(
    setup: &mut Setup,
    path: &str,
    content: String,
    mode: &str,
    reason: &str,
) -> ScaffoldPath {
    let warning = format!(
        "Skipped {path}: {reason}; collaboration guidance may be unavailable. Review the preserved path and add the required guidance manually."
    );
    if !setup.warnings.contains(&warning) {
        setup.warnings.push(warning);
    }
    record(
        ScaffoldAction::Skip,
        content,
        mode,
        true,
        Transition::Complete,
        None,
    )
}

fn exact_shared_path(
    setup: &Setup,
    env: &Environment,
    path: &str,
    content: &str,
    mode: &str,
) -> Result<bool, Error> {
    let Some(head) = current_head(setup, env, path)? else {
        return Ok(false);
    };
    let Some(head_entry) = head_entry(setup, env, &head, path)? else {
        return Ok(false);
    };
    let Some(index) = index_entry(setup, env, path)? else {
        return Ok(false);
    };
    let observed = match Parent::open(setup, path, false)? {
        Some(parent) => parent.read(path, mode)?,
        None => None,
    };
    Ok(head_entry.mode == mode
        && index.entry.mode == mode
        && index.flags == "ordinary"
        && blob(setup, env, &head_entry.oid, path)?.as_deref() == Some(content)
        && blob(setup, env, &index.entry.oid, path)?.as_deref() == Some(content)
        && observed.as_deref() == Some(content.as_bytes()))
}

fn plan_guidance(
    setup: &mut Setup,
    env: &Environment,
    path: &str,
    content: String,
) -> Result<ScaffoldPath, Error> {
    if ignored(setup, env, path)? {
        return Ok(skip_record(
            setup,
            path,
            content,
            "100644",
            "the path is ignored by Git",
        ));
    }
    let parent = match Parent::open(setup, path, false) {
        Ok(parent) => parent,
        Err(_) => {
            return Ok(skip_record(
                setup,
                path,
                content,
                "100644",
                "the path has an unsafe ancestor",
            ));
        }
    };
    let working = match parent
        .as_ref()
        .map(|parent| parent.regular(path))
        .transpose()
    {
        Ok(observed) => observed.flatten(),
        Err(_) => {
            return Ok(skip_record(
                setup,
                path,
                content,
                "100644",
                "the target is not a bounded single-link UTF-8 regular file",
            ));
        }
    };
    let Some(working) = working else {
        if crate::git::scaffold_path_owned(setup, env, path)? {
            return Ok(skip_record(
                setup,
                path,
                content,
                "100644",
                "the tracked or staged document is deleted",
            ));
        }
        return Ok(record(
            ScaffoldAction::Create,
            content,
            "100644",
            false,
            Transition::Intent,
            None,
        ));
    };
    let working_text = match String::from_utf8(working.bytes.clone()) {
        Ok(text) => text,
        Err(_) => {
            return Ok(skip_record(
                setup,
                path,
                content,
                &working.mode,
                "the working document is not UTF-8 text",
            ));
        }
    };
    if setup.choices.no_commit {
        let unmerged = git_stdout(
            setup,
            env,
            &["ls-files", "--unmerged", "-z", "--", path],
            path,
        )?;
        if !unmerged.is_empty() {
            return Ok(skip_record(
                setup,
                path,
                content,
                &working.mode,
                "the index has unresolved stages for this document",
            ));
        }
        if index_entry(setup, env, path)?.is_some_and(|entry| entry.flags != "ordinary") {
            return Ok(skip_record(
                setup,
                path,
                content,
                &working.mode,
                "the target has exceptional index flags",
            ));
        }
        return append_or_satisfied(setup, path, content, &working, working_text, None);
    }
    let head = current_head(setup, env, path)?;
    let head_view = head
        .as_deref()
        .map(|head| head_entry(setup, env, head, path))
        .transpose()?
        .flatten();
    let index = index_entry(setup, env, path)?;
    match (&head_view, &index) {
        (None, None) => {
            return Err(append_conflict(
                path,
                "the occupied document is untracked and has no committed baseline; commit the intended original document, then resume before any append intent is recorded",
            ));
        }
        (None, Some(_)) => {
            return Err(append_conflict(
                path,
                "the occupied document is staged as new and has no committed baseline; commit the intended original document, then resume before any append intent is recorded",
            ));
        }
        (Some(_), None) => {
            return Ok(skip_record(
                setup,
                path,
                content,
                &working.mode,
                "the tracked document is deleted from the index",
            ));
        }
        (Some(_), Some(_)) => {}
    }
    let head_view = head_view.unwrap();
    let index = index.unwrap();
    if index.flags != "ordinary"
        || !matches!(head_view.mode.as_str(), "100644" | "100755")
        || head_view.mode != index.entry.mode
        || head_view.mode != working.mode
    {
        return Ok(skip_record(
            setup,
            path,
            content,
            &working.mode,
            "HEAD, index and working modes or index flags are not ordinary and equal",
        ));
    }
    let Some(head_text) = blob(setup, env, &head_view.oid, path)? else {
        return Ok(skip_record(
            setup,
            path,
            content,
            &working.mode,
            "the HEAD document is non-UTF-8 or exceeds the safe size bound",
        ));
    };
    let Some(index_text) = blob(setup, env, &index.entry.oid, path)? else {
        return Ok(skip_record(
            setup,
            path,
            content,
            &working.mode,
            "the staged document is non-UTF-8 or exceeds the safe size bound",
        ));
    };
    let recognitions = [
        ("HEAD", recognize(path, &head_text)),
        ("index", recognize(path, &index_text)),
        ("working file", recognize(path, &working_text)),
    ];
    if recognitions
        .iter()
        .any(|(_, state)| *state == Recognition::Ambiguous)
    {
        let views = recognitions
            .iter()
            .filter(|(_, state)| *state == Recognition::Ambiguous)
            .map(|(view, _)| *view)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(append_conflict(
            path,
            &format!("guidance is ambiguous in {views}"),
        ));
    }
    if recognitions
        .iter()
        .all(|(_, state)| *state == Recognition::Present)
    {
        return Ok(record(
            ScaffoldAction::Satisfied,
            String::new(),
            &working.mode,
            false,
            Transition::Complete,
            None,
        ));
    }
    if !recognitions
        .iter()
        .all(|(_, state)| *state == Recognition::Absent)
    {
        let views = recognitions
            .iter()
            .map(|(view, state)| format!("{view}={state:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(append_conflict(
            path,
            &format!("guidance presence differs across views ({views})"),
        ));
    }
    let suffix =
        append_suffix(path).ok_or_else(|| append_conflict(path, "the path has no append asset"))?;
    if !appended_size_fits(&head_text, &suffix) {
        return Ok(skip_record(
            setup,
            path,
            content,
            &working.mode,
            "the HEAD document with appended guidance would exceed the safe size bound",
        ));
    }
    if !appended_size_fits(&index_text, &suffix) {
        return Ok(skip_record(
            setup,
            path,
            content,
            &working.mode,
            "the index document with appended guidance would exceed the safe size bound",
        ));
    }
    append_or_satisfied(
        setup,
        path,
        content,
        &working,
        working_text,
        Some((head.unwrap(), head_view, index)),
    )
}

fn append_or_satisfied(
    setup: &mut Setup,
    path: &str,
    template: String,
    working: &ObservedFile,
    working_text: String,
    baseline: Option<(String, GitEntry, IndexEntry)>,
) -> Result<ScaffoldPath, Error> {
    match recognize(path, &working_text) {
        Recognition::Present => Ok(record(
            ScaffoldAction::Satisfied,
            String::new(),
            &working.mode,
            false,
            Transition::Complete,
            None,
        )),
        Recognition::Ambiguous => Err(append_conflict(path, "working guidance is ambiguous")),
        Recognition::Absent => {
            let suffix = append_suffix(path)
                .ok_or_else(|| append_conflict(path, "the path has no append asset"))?;
            let Some(total) = working_text.len().checked_add(suffix.len()) else {
                return Ok(skip_record(
                    setup,
                    path,
                    template,
                    &working.mode,
                    "the appended document size would overflow its safe bound",
                ));
            };
            if total as u64 > MAX_DOCUMENT_BYTES {
                return Ok(skip_record(
                    setup,
                    path,
                    template,
                    &working.mode,
                    "the appended document would exceed the safe size bound",
                ));
            }
            let after = format!("{working_text}{suffix}");
            let (head_commit, head_blob, head_mode, index_blob, index_mode, index_flags) =
                match baseline {
                    Some((head, head_entry, index)) => (
                        Some(head),
                        Some(head_entry.oid),
                        Some(head_entry.mode),
                        Some(index.entry.oid),
                        Some(index.entry.mode),
                        index.flags,
                    ),
                    None => (None, None, None, None, None, "manual".into()),
                };
            Ok(record(
                ScaffoldAction::Append,
                String::new(),
                &working.mode,
                false,
                Transition::Intent,
                Some(AppendEvidence {
                    head_commit,
                    head_blob,
                    head_mode,
                    index_blob,
                    index_mode,
                    index_flags,
                    working_before_digest: digest(working_text.as_bytes()),
                    working_before: working_text,
                    working_after_digest: digest(after.as_bytes()),
                    working_after: after,
                    suffix_digest: digest(suffix.as_bytes()),
                    suffix,
                    device: working.device,
                    inode: working.inode,
                }),
            ))
        }
    }
}

fn plan_path(
    setup: &mut Setup,
    env: &Environment,
    path: &str,
    content: String,
    mode: &str,
) -> Result<ScaffoldPath, Error> {
    if matches!(path, "CONTRIBUTING.md" | "AGENTS.md" | "CLAUDE.md") {
        return plan_guidance(setup, env, path, content);
    }
    let occupied = match Parent::open(setup, path, false) {
        Ok(Some(parent)) => !matches!(parent.read(path, mode), Ok(None)),
        Ok(None) => false,
        Err(_) => true,
    };
    if path == "README.md" && (occupied || crate::git::scaffold_path_owned(setup, env, path)?) {
        return Ok(skip_record(
            setup,
            path,
            content,
            mode,
            "existing README content is always preserved",
        ));
    }
    if occupied {
        if exact_shared_path(setup, env, path, &content, mode)? {
            return Ok(record(
                ScaffoldAction::Satisfied,
                String::new(),
                mode,
                false,
                Transition::Complete,
                None,
            ));
        }
        return Ok(skip_record(
            setup,
            path,
            content,
            mode,
            "occupied shared guidance differs or is not safely committed",
        ));
    }
    if crate::git::scaffold_path_owned(setup, env, path)? {
        return Ok(skip_record(
            setup,
            path,
            content,
            mode,
            "the missing path collides with a HEAD or index entry, including a deletion",
        ));
    }
    if ignored(setup, env, path)? {
        return Ok(skip_record(
            setup,
            path,
            content,
            mode,
            "the missing path is ignored by Git",
        ));
    }
    if mode == "120000" && !link_target_selected(setup) {
        return Ok(skip_record(
            setup,
            path,
            content,
            mode,
            "the shared skill target was not safely selected",
        ));
    }
    Ok(record(
        ScaffoldAction::Create,
        content,
        mode,
        false,
        Transition::Intent,
        None,
    ))
}

fn link_target_selected(setup: &Setup) -> bool {
    setup
        .scaffold
        .get(".agents/skills/weforge-radicle/SKILL.md")
        .is_some_and(|record| {
            !record.skipped
                && matches!(
                    record.action,
                    Some(ScaffoldAction::Create | ScaffoldAction::Satisfied)
                )
        })
}

pub(crate) fn revalidate_append_baseline(
    setup: &Setup,
    env: &Environment,
    path: &str,
    evidence: &AppendEvidence,
) -> Result<(), Error> {
    if setup.choices.no_commit {
        return Ok(());
    }
    let current = current_head(setup, env, path)?;
    if current != evidence.head_commit {
        return Err(append_conflict(path, "HEAD changed after append selection"));
    }
    let head = current
        .as_deref()
        .ok_or_else(|| append_conflict(path, "HEAD disappeared"))?;
    let head_entry = head_entry(setup, env, head, path)?;
    if head_entry.as_ref().map(|entry| (&entry.oid, &entry.mode))
        != evidence.head_blob.as_ref().zip(evidence.head_mode.as_ref())
    {
        return Err(append_conflict(path, "HEAD changed after append selection"));
    }
    revalidate_append_index(setup, env, path, evidence)
}

pub(crate) fn revalidate_append_index(
    setup: &Setup,
    env: &Environment,
    path: &str,
    evidence: &AppendEvidence,
) -> Result<(), Error> {
    let index = index_entry(setup, env, path)?;
    if index
        .as_ref()
        .map(|entry| (&entry.entry.oid, &entry.entry.mode, entry.flags.as_str()))
        != evidence
            .index_blob
            .as_ref()
            .zip(evidence.index_mode.as_ref())
            .map(|(oid, mode)| (oid, mode, evidence.index_flags.as_str()))
    {
        return Err(append_conflict(
            path,
            "staging changed after append selection",
        ));
    }
    Ok(())
}

pub(crate) fn verify_append_worktree(
    setup: &Setup,
    path: &str,
    record: &ScaffoldPath,
) -> Result<(), Error> {
    let evidence = record
        .append
        .as_ref()
        .ok_or_else(|| append_conflict(path, "recorded append evidence is incomplete"))?;
    let parent = Parent::open(setup, path, false).map_err(|_| {
        append_conflict(
            path,
            "working file identity or incomplete write could not be verified",
        )
    })?;
    let observed = parent
        .ok_or_else(|| {
            append_conflict(
                path,
                "working file identity or incomplete write differs from the recorded append result",
            )
        })?
        .regular(path)
        .map_err(|_| {
            append_conflict(
                path,
                "working file identity or incomplete write could not be verified",
            )
        })?
        .ok_or_else(|| {
            append_conflict(
                path,
                "working file identity or incomplete write differs from the recorded append result",
            )
        })?;
    if observed.mode != record.mode {
        return Err(append_conflict(
            path,
            "working mode changed after append selection",
        ));
    }
    if observed.device != evidence.device || observed.inode != evidence.inode {
        return Err(append_conflict(
            path,
            "working file identity changed after append selection",
        ));
    }
    if observed.bytes != evidence.working_after.as_bytes() {
        return Err(append_conflict(
            path,
            "working content or incomplete write differs from the recorded append result",
        ));
    }
    Ok(())
}

fn commit_descends_from(
    setup: &Setup,
    env: &Environment,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, Error> {
    let output = env.processes.git(
        &setup.path,
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(state::conflict(
            "Git could not verify manual-resolution history; repair the repository before resuming init.",
        )),
    }
}

fn guidance_count(path: &str, content: &str) -> usize {
    if path == "CLAUDE.md" {
        return scan_claude_imports(content).count;
    }
    let canonical = if path == "CONTRIBUTING.md" {
        include_str!("../assets/scaffold/append/CONTRIBUTING.md")
    } else {
        include_str!("../assets/scaffold/append/AGENTS.md")
    };
    normalized(content)
        .match_indices(normalized(canonical).trim_end())
        .count()
}

pub(crate) fn create_has_required_content(path: &str, bytes: &[u8]) -> bool {
    match path {
        "README.md" => true,
        "CONTRIBUTING.md" | "AGENTS.md" | "CLAUDE.md" => std::str::from_utf8(bytes)
            .is_ok_and(|content| recognize(path, content) == Recognition::Present),
        ".agents/skills/weforge-radicle/SKILL.md" => {
            bytes == include_bytes!("../assets/scaffold/weforge-radicle/SKILL.md")
        }
        ".claude/skills/weforge-radicle" => bytes == b"../../.agents/skills/weforge-radicle",
        _ => false,
    }
}

pub(crate) fn commit_has_resolved_append(
    setup: &Setup,
    env: &Environment,
    commit: &str,
    path: &str,
    mode: &str,
) -> Result<bool, Error> {
    let Some(entry) = head_entry(setup, env, commit, path)? else {
        return Ok(false);
    };
    if entry.mode != mode {
        return Ok(false);
    }
    let Some(content) = blob(setup, env, &entry.oid, path)? else {
        return Ok(false);
    };
    Ok(guidance_count(path, &content) == 1)
}

fn verify_recorded_append_resolution(
    setup: &Setup,
    env: &Environment,
    path: &str,
    mode: &str,
    resolution: &str,
) -> Result<(), Error> {
    let current = current_head(setup, env, path)?
        .ok_or_else(|| append_conflict(path, "the recorded resolution history disappeared"))?;
    if !commit_descends_from(setup, env, resolution, &current)?
        || !commit_has_resolved_append(setup, env, resolution, path, mode)?
    {
        return Err(append_conflict(
            path,
            "the recorded manual resolution is not retained with exactly one required guidance section and the expected mode",
        ));
    }
    Ok(())
}

fn find_manual_append_resolution(
    setup: &Setup,
    env: &Environment,
    path: &str,
    mode: &str,
    evidence: &AppendEvidence,
) -> Result<Option<String>, Error> {
    let Some(current) = current_head(setup, env, path)? else {
        return Ok(None);
    };
    let Some(starting) = evidence
        .head_commit
        .as_ref()
        .or(setup.starting_head.as_ref())
    else {
        return Ok(None);
    };
    if &current == starting || !commit_descends_from(setup, env, starting, &current)? {
        return Ok(None);
    }
    if commit_has_resolved_append(setup, env, &current, path, mode)? {
        Ok(Some(current))
    } else {
        Ok(None)
    }
}

// Task 2 validates the candidate/ref/index transaction and action-aware worktree
// readback. Once that evidence exists, scaffold recovery must not reapply the
// obsolete pre-commit HEAD/index baseline.
fn setup_candidate_controls_append_recovery(setup: &Setup, record: &ScaffoldPath) -> bool {
    record.transition == Transition::Complete && setup.commit_transaction.is_some()
}

fn ensure_append(setup: &mut Setup, env: &mut Environment, path: &str) -> Result<(), Error> {
    let record = setup.scaffold[path].clone();
    let evidence = record
        .append
        .as_ref()
        .ok_or_else(|| append_conflict(path, "recorded append evidence is missing"))?;
    if let Some(resolution) = &record.manual_resolution {
        return verify_recorded_append_resolution(setup, env, path, &record.mode, resolution);
    }
    if setup_candidate_controls_append_recovery(setup, &record) {
        return Ok(());
    }
    if let Some(resolution) =
        find_manual_append_resolution(setup, env, path, &record.mode, evidence)?
    {
        let record = setup.scaffold.get_mut(path).unwrap();
        record.manual_resolution = Some(resolution);
        record.transition = Transition::Complete;
        setup.save()?;
        return Ok(());
    }
    let observed = Parent::open(setup, path, false)
        .map_err(|_| append_conflict(path, "working file ancestor or project identity changed"))?
        .ok_or_else(|| append_conflict(path, "working file disappeared"))?
        .regular(path)?
        .ok_or_else(|| append_conflict(path, "working file disappeared"))?;
    let identity_matches = observed.device == evidence.device
        && observed.inode == evidence.inode
        && observed.mode == record.mode;
    if record.transition == Transition::Complete {
        if identity_matches && observed.bytes == evidence.working_after.as_bytes() {
            return Ok(());
        }
        return Err(append_conflict(
            path,
            "the working file no longer matches the recorded append result",
        ));
    }
    if record.transition == Transition::Uncertain {
        if identity_matches && observed.bytes == evidence.working_after.as_bytes() {
            revalidate_append_baseline(setup, env, path, evidence)?;
            setup.scaffold.get_mut(path).unwrap().transition = Transition::Complete;
            setup.save()?;
            return Ok(());
        }
        return Err(append_conflict(
            path,
            "the write is uncertain and the exact recorded result is not present",
        ));
    }
    revalidate_append_baseline(setup, env, path, evidence)?;
    if !identity_matches || observed.bytes != evidence.working_before.as_bytes() {
        return Err(append_conflict(
            path,
            "working content, identity, or mode changed",
        ));
    }
    env.checkpoint(Boundary::ScaffoldIntent, setup)?;
    revalidate_append_baseline(setup, env, path, evidence)?;
    setup.scaffold.get_mut(path).unwrap().transition = Transition::Uncertain;
    setup.save()?;
    env.checkpoint(Boundary::BeforeScaffoldAppend, setup)?;
    Parent::open(setup, path, false)
        .map_err(|_| append_conflict(path, "working file ancestor or project identity changed"))?
        .ok_or_else(|| append_conflict(path, "working file disappeared"))?
        .append(path, &record.mode, evidence)?;
    env.checkpoint(Boundary::ScaffoldWritten, setup)?;
    let observed = Parent::open(setup, path, false)
        .map_err(|_| append_conflict(path, "working file ancestor or project identity changed"))?
        .ok_or_else(|| append_conflict(path, "working file disappeared"))?
        .regular(path)?
        .ok_or_else(|| append_conflict(path, "working file disappeared"))?;
    if observed.device != evidence.device
        || observed.inode != evidence.inode
        || observed.mode != record.mode
        || observed.bytes != evidence.working_after.as_bytes()
    {
        return Err(append_conflict(
            path,
            "append result changed before completion",
        ));
    }
    setup.scaffold.get_mut(path).unwrap().transition = Transition::Complete;
    setup.save()
}

fn ensure_create_action(setup: &mut Setup, env: &mut Environment, path: &str) -> Result<(), Error> {
    let record = setup.scaffold[path].clone();
    if record.transition == Transition::Complete {
        return Ok(());
    }
    if !matches(setup, path, &record)? {
        let observed = Parent::open(setup, path, false)?
            .map(|parent| parent.read(path, &record.mode))
            .transpose()?
            .flatten();
        match observed {
            None => {
                if record.transition == Transition::Uncertain {
                    return Err(state::conflict(&format!(
                        "Generated path {path} is absent after an uncertain write and may have been deleted by you. Restore the intended file or link and commit any resolved edits manually, then resume init; WeForge will not recreate it automatically."
                    )));
                }
                env.checkpoint(Boundary::ScaffoldIntent, setup)?;
                check_unowned(setup, env, path)?;
                if record.mode == "120000" && !link_target_ready(setup) {
                    return Err(collision(path));
                }
                setup.scaffold.get_mut(path).unwrap().transition = Transition::Uncertain;
                setup.save()?;
                Parent::open(setup, path, true)?
                    .ok_or_else(|| collision(path))?
                    .create(path, &setup.scaffold[path])?;
                env.checkpoint(Boundary::ScaffoldWritten, setup)?;
                if !matches(setup, path, &setup.scaffold[path])? {
                    return Err(collision(path));
                }
            }
            Some(bytes) => {
                let commit = crate::git::scaffold_resolution(setup, env, path, &record, &bytes)?
                    .ok_or_else(|| collision(path))?;
                let record = setup.scaffold.get_mut(path).unwrap();
                record.manual_resolution = Some(commit);
            }
        }
    }
    reconcile_owned_write(setup, env, path)?;
    setup.scaffold.get_mut(path).unwrap().transition = Transition::Complete;
    setup.save()
}

fn shadow_warnings(setup: &mut Setup) {
    for path in [
        "AGENTS.override.md",
        ".agents/AGENTS.md",
        ".agents/AGENTS.override.md",
        ".agents/skills/AGENTS.md",
        ".agents/skills/AGENTS.override.md",
        ".agents/skills/weforge-radicle/AGENTS.md",
        ".agents/skills/weforge-radicle/AGENTS.override.md",
        ".claude/CLAUDE.md",
        ".claude/skills/CLAUDE.md",
    ] {
        if !matches!(
            Parent::open(setup, path, false)
                .and_then(|parent| parent.map(|p| p.read(path, "100644")).unwrap_or(Ok(None))),
            Ok(None)
        ) {
            let warning = format!(
                "{path} may shadow generated guidance; inspect agent instruction discovery manually."
            );
            if !setup.warnings.contains(&warning) {
                setup.warnings.push(warning);
            }
        }
    }
}

fn ensure_actions(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    if setup
        .template_version
        .as_deref()
        .is_some_and(|version| version != "1")
    {
        return Err(state::conflict(
            "Unknown scaffold version; resume with the matching build.",
        ));
    }
    setup.template_version = Some("1".into());
    for (path, content, mode) in templates(&setup.name) {
        if !setup.scaffold.contains_key(path) {
            let selected = plan_path(setup, env, path, content, mode)?;
            setup.scaffold.insert(path.into(), selected);
        }
    }
    setup.save()?;
    for (path, _, _) in templates(&setup.name) {
        match setup.scaffold[path]
            .action
            .ok_or_else(|| state::conflict("Recorded scaffold action is missing."))?
        {
            ScaffoldAction::Create => ensure_create_action(setup, env, path)?,
            ScaffoldAction::Append => ensure_append(setup, env, path)?,
            ScaffoldAction::Satisfied | ScaffoldAction::Skip => {}
        }
    }
    shadow_warnings(setup);
    setup.transition("scaffold", Transition::Complete)?;
    env.checkpoint(Boundary::ScaffoldComplete, setup)
}

pub fn ensure(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    if setup.schema_version == 2 || (setup.schema_version == 6 && !setup.choices.no_update_existing)
    {
        ensure_actions(setup, env)
    } else {
        ensure_legacy(setup, env)
    }
}

fn ensure_legacy(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    if setup.template_version.as_deref().is_some_and(|v| v != "1") {
        return Err(state::conflict(
            "Unknown scaffold version; resume with the matching build.",
        ));
    }
    setup.template_version = Some("1".into());
    for (path, content, mode) in templates(&setup.name) {
        if let Some(record) = setup.scaffold.get(path) {
            if record.skipped || record.transition == Transition::Complete {
                continue;
            }
            if !matches(setup, path, record)? {
                let observed = Parent::open(setup, path, false)?
                    .map(|p| p.read(path, &record.mode))
                    .transpose()?
                    .flatten();
                match observed {
                    None => {
                        if setup.origin == state::Origin::Adopted
                            && record.transition == Transition::Uncertain
                        {
                            return Err(state::conflict(&format!(
                                "Generated path {path} is absent after an uncertain write and may have been deleted by you. Restore the intended file or link and commit any resolved edits manually, then resume init; WeForge will not recreate it automatically."
                            )));
                        }
                        check_unowned(setup, env, path)?;
                        if record.mode == "120000" && !link_target_ready(setup) {
                            return Err(collision(path));
                        }
                        setup.scaffold.get_mut(path).unwrap().transition = Transition::Uncertain;
                        setup.save()?;
                        Parent::open(setup, path, true)?
                            .ok_or_else(|| collision(path))?
                            .create(path, &setup.scaffold[path])?;
                        if !matches(setup, path, &setup.scaffold[path])? {
                            return Err(collision(path));
                        }
                    }
                    Some(bytes) => {
                        let commit =
                            crate::git::scaffold_resolution(setup, env, path, record, &bytes)?
                                .ok_or_else(|| collision(path))?;
                        let record = setup.scaffold.get_mut(path).unwrap();
                        record.content = String::from_utf8(bytes).map_err(|_| collision(path))?;
                        record.digest = digest(record.content.as_bytes());
                        record.manual_resolution = Some(commit);
                    }
                }
            }
            reconcile_owned_write(setup, env, path)?;
            setup.scaffold.get_mut(path).unwrap().transition = Transition::Complete;
            setup.save()?;
            continue;
        }
        let unsafe_target = mode == "120000" && !link_target_ready(setup);
        let occupied = unsafe_target
            || match Parent::open(setup, path, false) {
                Ok(Some(parent)) => !matches!(parent.read(path, mode), Ok(None)),
                Ok(None) => false,
                Err(_) => true,
            };
        let skip_reason = if setup.origin == state::Origin::Adopted {
            // Git failures are errors, even if the worktree also has an obstacle.
            let owned = crate::git::scaffold_path_owned(setup, env, path)?;
            if unsafe_target {
                Some("the shared skill target was not safely generated")
            } else if occupied {
                Some("the path is occupied or has an unsafe ancestor")
            } else if owned {
                Some("the path collides with a HEAD or index entry, including a deletion")
            } else if ignored(setup, env, path)? {
                Some("the missing path is ignored by Git")
            } else {
                None
            }
        } else {
            None
        };
        let skipped = occupied || skip_reason.is_some();
        if skipped && !setup.choices.no_update_existing {
            return Err(collision(path));
        }
        if !skipped {
            check_ignored(setup, env, path)?;
        }
        setup.scaffold.insert(
            path.into(),
            ScaffoldPath {
                action: None,
                append: None,
                manual_resolution: None,
                digest: digest(content.as_bytes()),
                content,
                mode: mode.into(),
                skipped,
                transition: Transition::Intent,
            },
        );
        if skipped {
            setup.warnings.push(if let Some(reason) = skip_reason {
                format!("Skipped {path}: {reason}; generated collaboration guidance may be unavailable. Inspect agent instruction discovery manually.")
            } else if unsafe_target {
                format!("Skipped {path}: the shared skill target is skipped, changed, or has unsafe ancestors; no link to external or uncommitted guidance was created.")
            } else {
                format!("Skipped occupied {path}; generated collaboration guidance may be unavailable. Inspect agent instruction discovery manually.")
            });
            setup.scaffold.get_mut(path).unwrap().transition = Transition::Complete;
            setup.save()?;
            continue;
        }
        setup.save()?;
        env.checkpoint(Boundary::ScaffoldIntent, setup)?;
        if setup.origin == state::Origin::Adopted {
            check_unowned(setup, env, path)?;
        }
        if mode == "120000" && !link_target_ready(setup) {
            return Err(collision(path));
        }
        setup.scaffold.get_mut(path).unwrap().transition = Transition::Uncertain;
        setup.save()?;
        Parent::open(setup, path, true)?
            .ok_or_else(|| collision(path))?
            .create(path, &setup.scaffold[path])?;
        env.checkpoint(Boundary::ScaffoldWritten, setup)?;
        if !matches(setup, path, &setup.scaffold[path])? {
            return Err(collision(path));
        }
        reconcile_owned_write(setup, env, path)?;
        setup.scaffold.get_mut(path).unwrap().transition = Transition::Complete;
        setup.save()?;
    }
    for path in [
        "AGENTS.override.md",
        ".agents/AGENTS.md",
        ".agents/AGENTS.override.md",
        ".agents/skills/AGENTS.md",
        ".agents/skills/AGENTS.override.md",
        ".agents/skills/weforge-radicle/AGENTS.md",
        ".agents/skills/weforge-radicle/AGENTS.override.md",
        ".claude/CLAUDE.md",
        ".claude/skills/CLAUDE.md",
    ] {
        // Read-only traversal; a symlink is also a reason to warn, never follow it.
        if !matches!(
            Parent::open(setup, path, false)
                .and_then(|p| p.map(|p| p.read(path, "100644")).unwrap_or(Ok(None))),
            Ok(None)
        ) {
            let warning = format!(
                "{path} may shadow generated guidance; inspect agent instruction discovery manually."
            );
            if !setup.warnings.contains(&warning) {
                setup.warnings.push(warning);
            }
        }
    }
    setup.transition("scaffold", Transition::Complete)?;
    env.checkpoint(Boundary::ScaffoldComplete, setup)
}
