//! The build script half of [`Version`](crate::Version): which commit a
//! build comes from, and whether its tree had uncommitted changes.
//!
//! A program's `build.rs` calls [`stamp`], which sets `WEFORGE_COMMIT` and
//! `WEFORGE_DIRTY` for the package's compilation, where
//! [`version!`](crate::version) reads them. The first source that applies
//! wins:
//!
//! 1. the `WEFORGE_COMMIT` environment variable, for a build from a source
//!    without `.git`, such as a Git archive or a Nix source;
//! 2. `.cargo_vcs_info.json`, which `cargo package` writes into every
//!    package;
//! 3. Git, when the repository it finds from the package directory tracks
//!    the package's own `Cargo.toml`;
//! 4. none: no commit, and a clean build.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

/// The variable that names the commit of a build without `.git`, and the
/// compile-time variable that carries the commit.
const VARIABLE: &str = "WEFORGE_COMMIT";

/// What a build script records: the commit, whether the tree was dirty,
/// and the paths whose change can change either.
#[derive(Debug, Default, PartialEq, Eq)]
struct Stamp {
    commit: Option<String>,
    dirty: bool,
    watched: Vec<PathBuf>,
}

impl Stamp {
    /// The build script's output: what Cargo watches, then the variables.
    fn instructions(&self) -> String {
        let mut text = format!("cargo::rerun-if-env-changed={VARIABLE}\n");
        for path in &self.watched {
            let _ = writeln!(text, "cargo::rerun-if-changed={}", path.display());
        }
        let commit = self.commit.as_deref().unwrap_or("");
        let _ = writeln!(text, "cargo::rustc-env={VARIABLE}={commit}");
        let _ = writeln!(text, "cargo::rustc-env=WEFORGE_DIRTY={}", self.dirty);
        text
    }
}

/// Record the commit this build comes from for the calling package's
/// [`version!`](crate::version), and tell Cargo when to record it again.
///
/// `sources` are the paths, relative to the package directory and besides
/// that directory itself, whose changes change this build: the directories
/// of the workspace members the package builds from, and the workspace's
/// `Cargo.toml` and `Cargo.lock`. Cargo watches them only when the commit
/// comes from Git.
///
/// # Panics
///
/// When `WEFORGE_COMMIT` holds anything but a full commit ID, which fails
/// the build: a build never records a value that is not a commit ID. Also when
/// `CARGO_MANIFEST_DIR` is unset, which Cargo always sets for a build
/// script.
pub fn stamp(sources: &[&str]) {
    let package = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .expect("Cargo sets CARGO_MANIFEST_DIR for a build script");
    let given = std::env::var_os(VARIABLE);
    match resolve(&package, given.as_deref(), OsStr::new("git"), sources) {
        Ok(stamp) => print!("{}", stamp.instructions()),
        Err(message) => panic!("{message}"),
    }
}

fn resolve(
    package: &Path,
    given: Option<&OsStr>,
    git: &OsStr,
    sources: &[&str],
) -> Result<Stamp, String> {
    // An empty value is unset, as the programs read their own variables.
    if let Some(given) = given.filter(|given| !given.is_empty()) {
        return match given.to_str().filter(|given| is_commit(given)) {
            Some(commit) => Ok(Stamp {
                commit: Some(commit.to_owned()),
                dirty: false,
                watched: Vec::new(),
            }),
            None => Err(format!(
                "{VARIABLE} must be a full commit ID, 40 lowercase hexadecimal digits, not {:?}",
                given.to_string_lossy()
            )),
        };
    }
    if let Some(stamp) = packaged(package) {
        return Ok(stamp);
    }
    Ok(checkout(package, git, sources).unwrap_or_default())
}

fn is_commit(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The record `cargo package` writes into a package: `git.sha1`, and
/// `git.dirty`, which it leaves out when false. A record without a full
/// commit is no record.
fn packaged(package: &Path) -> Option<Stamp> {
    let path = package.join(".cargo_vcs_info.json");
    let record: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let commit = record["git"]["sha1"]
        .as_str()
        .filter(|sha1| is_commit(sha1))?;
    Some(Stamp {
        commit: Some(commit.to_owned()),
        dirty: record["git"]["dirty"].as_bool().unwrap_or(false),
        watched: vec![path],
    })
}

/// The stamp of a Git repository that tracks the package. `None` when
/// `git` cannot run or the repository it finds does not track the
/// package's `Cargo.toml`, so a package unpacked inside an unrelated
/// repository never takes that repository's commit. A repository whose
/// HEAD cannot be read yet gives no commit, but is watched, so that its
/// first commit reruns the script.
fn checkout(package: &Path, git: &OsStr, sources: &[&str]) -> Option<Stamp> {
    let run = |arguments: &[&str]| -> Option<Output> {
        Command::new(git)
            .arg("-C")
            .arg(package)
            .args(arguments)
            // A build never writes the repository's index.
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    };
    let succeeded = |output: Option<Output>| output.filter(|output| output.status.success());
    let text = |output: Option<Output>| {
        succeeded(output)
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|text| text.trim_end_matches('\n').to_owned())
    };
    let git_path =
        |name: &str| text(run(&["rev-parse", "--git-path", name])).map(|path| package.join(path));
    succeeded(run(&["ls-files", "--error-unmatch", "--", "Cargo.toml"]))?;
    // Each rerun recompiles the package and its test binaries, so the script
    // watches only paths whose change can change the program or its commit.
    // The stamp records the tree when the script last ran: an edit
    // elsewhere, such as to a contract, changes whether the tree is dirty
    // without a rerun, and the next rerun corrects it. The index is not
    // watched. Git rewrites it on add, commit and often status, and it does
    // not decide whether the tree is dirty. Cargo reruns a script on every
    // build while a watched path is missing, so each one exists.
    let mut watched = vec![package.to_path_buf()];
    watched.extend(sources.iter().map(|source| package.join(source)));
    // HEAD holds the commit, or names the branch that holds it. While that
    // branch is a loose ref, only its file is watched, so a fetch, a push or
    // a commit to another branch leaves the stamp alone.
    watched.extend(git_path("HEAD").filter(|path| path.exists()));
    // A repository in Git's reftable format rewrites a stack on every ref
    // update: a linked worktree's own stack for its HEAD, and the common
    // one for branches.
    let common = text(run(&["rev-parse", "--git-common-dir"]))
        .map(|directory| package.join(directory).join("reftable"));
    let mut reftables: Vec<PathBuf> = [git_path("reftable"), common]
        .into_iter()
        .flatten()
        .filter(|path| path.exists())
        .collect();
    reftables.dedup();
    if !reftables.is_empty() {
        watched.extend(reftables);
    } else if let Some(loose) =
        text(run(&["symbolic-ref", "--quiet", "HEAD"])).and_then(|branch| git_path(&branch))
    {
        // While the branch is packed or not yet born, its next commit
        // creates this file, so the nearest directory above it that exists
        // is watched, and a commit to a sibling branch reruns the script.
        watched.extend(
            loose
                .ancestors()
                .find(|path| path.exists())
                .map(Path::to_path_buf),
        );
    }
    let unknown = Stamp {
        commit: None,
        dirty: false,
        watched,
    };
    let Some(commit) =
        text(run(&["rev-parse", "--verify", "--quiet", "HEAD"])).filter(|commit| is_commit(commit))
    else {
        return Some(unknown);
    };
    // Like `git describe --dirty`, `git status` compares a file's content
    // when only its recorded state differs, so a file that was only touched
    // is not a change; untracked files never are. Unlike `git diff`, it
    // does not write the refreshed index back under GIT_OPTIONAL_LOCKS=0.
    let Some(status) = succeeded(run(&["status", "--porcelain=v1", "--untracked-files=no"])) else {
        return Some(unknown);
    };
    let dirty = !status.stdout.is_empty();
    Some(Stamp {
        commit: Some(commit),
        dirty,
        ..unknown
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use test_fixture::{TempDir, git};

    use super::{Stamp, resolve};

    const COMMIT: &str = "1b7605c69ec770223971786978f7e85225016da1";
    const SOURCES: [&str; 1] = ["../Cargo.lock"];

    /// A repository at `root` with the package `pkg` committed. Returns
    /// the package directory and HEAD.
    fn checkout(root: &Path) -> (PathBuf, String) {
        let package = root.join("pkg");
        fs::create_dir(&package).expect("create the package");
        fs::write(package.join("Cargo.toml"), "[package]\n").expect("write the manifest");
        git(root, &["init", "-q"]);
        git(root, &["add", "pkg/Cargo.toml"]);
        git(root, &["commit", "-q", "-m", "package"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        (package, head)
    }

    fn stamp(package: &Path, given: Option<&str>) -> Stamp {
        resolve(package, given.map(OsStr::new), OsStr::new("git"), &SOURCES).expect("a stamp")
    }

    fn assert_git_paths_exist(stamp: &Stamp) {
        for path in &stamp.watched[1 + SOURCES.len()..] {
            assert!(path.exists(), "{}", path.display());
            assert!(!path.ends_with("index"), "{}", path.display());
        }
    }

    #[test]
    fn a_clean_checkout_stamps_its_head_and_watches_its_sources() {
        let root = TempDir::new();
        let (package, head) = checkout(&root.0);
        let stamp = stamp(&package, None);
        assert_eq!(stamp.commit, Some(head));
        assert!(!stamp.dirty);
        assert_eq!(stamp.watched[0], package);
        assert_eq!(stamp.watched[1], package.join("../Cargo.lock"));
        assert!(stamp.watched.iter().any(|path| path.ends_with(".git/HEAD")));
        let branch = git(&root.0, &["symbolic-ref", "HEAD"]);
        let loose = Path::new(".git").join(branch);
        assert!(stamp.watched.iter().any(|path| path.ends_with(&loose)));
        // A fresh repository has no packed-refs, and a missing path would
        // rerun the script on every build.
        assert!(
            !stamp
                .watched
                .iter()
                .any(|path| path.ends_with("packed-refs"))
        );
        assert_git_paths_exist(&stamp);
    }

    #[test]
    fn a_tracked_change_is_dirty_staged_or_not_and_an_untracked_file_is_not() {
        let root = TempDir::new();
        let (package, _) = checkout(&root.0);
        fs::write(package.join("notes.txt"), "untracked\n").expect("write");
        assert!(!stamp(&package, None).dirty);
        fs::write(package.join("Cargo.toml"), "[package]\nname = \"x\"\n").expect("write");
        assert!(stamp(&package, None).dirty);
        git(&root.0, &["add", "pkg/Cargo.toml"]);
        assert!(stamp(&package, None).dirty);
    }

    #[test]
    fn a_file_that_was_only_touched_is_not_a_change_and_the_index_is_not_written() {
        let root = TempDir::new();
        let (package, _) = checkout(&root.0);
        let index = root.0.join(".git/index");
        let written = || {
            fs::metadata(&index)
                .expect("the index")
                .modified()
                .expect("mtime")
        };
        fs::File::options()
            .write(true)
            .open(package.join("Cargo.toml"))
            .expect("open the manifest")
            .set_modified(SystemTime::now() + Duration::from_secs(60))
            .expect("touch the manifest");
        // The bare test, without the refresh `git describe --dirty` makes,
        // would call it a change.
        let bare = Command::new("git")
            .arg("-C")
            .arg(&root.0)
            .args(["diff-index", "--quiet", "HEAD", "--"])
            .status()
            .expect("run git diff-index");
        assert_eq!(bare.code(), Some(1));
        let before = written();
        assert!(!stamp(&package, None).dirty);
        assert_eq!(written(), before, "the stamp wrote the repository's index");
    }

    #[test]
    fn a_linked_worktree_stamps_its_own_head() {
        let root = TempDir::new();
        let (_, main) = checkout(&root.0);
        let elsewhere = TempDir::new();
        let worktree = elsewhere.0.join("wt");
        git(
            &root.0,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                worktree.to_str().expect("UTF-8"),
            ],
        );
        git(&worktree, &["commit", "-q", "--allow-empty", "-m", "side"]);
        let side = git(&worktree, &["rev-parse", "HEAD"]);
        assert_ne!(side, main);
        let stamp = stamp(&worktree.join("pkg"), None);
        assert_eq!(stamp.commit, Some(side));
        assert!(!stamp.dirty);
        assert!(
            stamp
                .watched
                .iter()
                .any(|path| path.ends_with("worktrees/wt/HEAD"))
        );
        assert_git_paths_exist(&stamp);
    }

    #[test]
    fn a_repository_that_does_not_track_the_package_gives_no_commit() {
        let root = TempDir::new();
        fs::create_dir(root.0.join("pkg")).expect("create the package");
        fs::write(root.0.join("pkg/Cargo.toml"), "[package]\n").expect("write");
        fs::write(root.0.join("dotfile"), "x\n").expect("write");
        git(&root.0, &["init", "-q"]);
        git(&root.0, &["add", "dotfile"]);
        git(&root.0, &["commit", "-q", "-m", "dotfiles"]);
        assert_eq!(stamp(&root.0.join("pkg"), None), Stamp::default());
    }

    /// As [`checkout`], in Git's reftable format; `None` when this Git
    /// cannot make such a repository, as before Git 2.45, and so cannot
    /// meet one either.
    fn reftable_checkout(root: &Path) -> Option<PathBuf> {
        let package = root.join("pkg");
        fs::create_dir(&package).expect("create the package");
        fs::write(package.join("Cargo.toml"), "[package]\n").expect("write the manifest");
        let made = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["init", "-q", "--ref-format=reftable"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("run git init")
            .status
            .success();
        if !made {
            eprintln!("skipped: this Git cannot make a reftable repository");
            return None;
        }
        git(root, &["add", "pkg/Cargo.toml"]);
        git(root, &["commit", "-q", "-m", "package"]);
        Some(package)
    }

    #[test]
    fn a_reftable_repository_watches_where_a_commit_moves_its_branch() {
        let root = TempDir::new();
        let Some(package) = reftable_checkout(&root.0) else {
            return;
        };
        let before = stamp(&package, None);
        assert_git_paths_exist(&before);
        assert!(reruns(&before, || commit(&root.0)), "{:?}", before.watched);
    }

    #[test]
    fn a_reftable_worktree_watches_the_branches_it_shares() {
        let root = TempDir::new();
        if reftable_checkout(&root.0).is_none() {
            return;
        }
        let elsewhere = TempDir::new();
        let worktree = elsewhere.0.join("wt");
        git(
            &root.0,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                worktree.to_str().expect("UTF-8"),
            ],
        );
        let stamp = stamp(&worktree.join("pkg"), None);
        assert_git_paths_exist(&stamp);
        // Moved from the main worktree, the branch changes only the common
        // stack, not the worktree's own.
        let next = git(
            &root.0,
            &["commit-tree", "-m", "next", "-p", "HEAD", "HEAD^{tree}"],
        );
        let moved = || {
            git(&root.0, &["update-ref", "refs/heads/side", &next]);
        };
        assert!(reruns(&stamp, moved), "{:?}", stamp.watched);
    }

    #[test]
    fn only_a_commit_to_the_checked_out_branch_reruns_the_script() {
        let root = TempDir::new();
        let (package, head) = checkout(&root.0);
        let loose = stamp(&package, None);
        assert_git_paths_exist(&loose);
        // What a fetch, a push and a commit in another worktree write.
        let elsewhere = || {
            git(&root.0, &["update-ref", "refs/remotes/rad/main", &head]);
            git(&root.0, &["update-ref", "refs/heads/side", &head]);
            git(&root.0, &["tag", "v1"]);
        };
        assert!(!reruns(&loose, elsewhere), "{:?}", loose.watched);
        assert!(reruns(&loose, || commit(&root.0)), "{:?}", loose.watched);

        // A packed branch moves when its next commit writes its loose ref.
        git(&root.0, &["pack-refs", "--all"]);
        let packed = stamp(&package, None);
        assert_git_paths_exist(&packed);
        assert!(reruns(&packed, || commit(&root.0)), "{:?}", packed.watched);

        // A detached HEAD holds the commit itself.
        git(&root.0, &["switch", "-q", "--detach"]);
        let detached = stamp(&package, None);
        assert_git_paths_exist(&detached);
        assert!(
            reruns(&detached, || commit(&root.0)),
            "{:?}",
            detached.watched
        );
    }

    fn commit(root: &Path) {
        git(root, &["commit", "-q", "--allow-empty", "-m", "next"]);
    }

    /// Whether `change` touches a path `stamp` watches: Cargo reruns the
    /// script only then, and otherwise keeps the old stamp.
    fn reruns(stamp: &Stamp, change: impl FnOnce()) -> bool {
        let newest = || {
            stamp
                .watched
                .iter()
                .filter_map(|path| newest_under(path))
                .max()
        };
        let built = newest();
        std::thread::sleep(Duration::from_millis(20));
        change();
        newest() > built
    }

    /// The newest modification time of `path` or of anything under it,
    /// which is what Cargo compares for a watched directory.
    fn newest_under(path: &Path) -> Option<SystemTime> {
        let metadata = fs::metadata(path).ok()?;
        let own = metadata.modified().ok();
        if !metadata.is_dir() {
            return own;
        }
        fs::read_dir(path)
            .ok()?
            .filter_map(|entry| newest_under(&entry.ok()?.path()))
            .chain(own)
            .max()
    }

    #[test]
    fn an_unborn_head_has_no_commit_but_is_watched_for_the_first() {
        let root = TempDir::new();
        fs::create_dir(root.0.join("pkg")).expect("create the package");
        fs::write(root.0.join("pkg/Cargo.toml"), "[package]\n").expect("write");
        git(&root.0, &["init", "-q"]);
        git(&root.0, &["add", "pkg/Cargo.toml"]);
        let stamp = stamp(&root.0.join("pkg"), None);
        assert_eq!(stamp.commit, None);
        assert!(!stamp.dirty);
        assert_git_paths_exist(&stamp);
        assert!(reruns(&stamp, || commit(&root.0)), "{:?}", stamp.watched);
    }

    #[test]
    fn without_a_repository_or_without_git_there_is_no_commit() {
        let root = TempDir::new();
        fs::write(root.0.join("Cargo.toml"), "[package]\n").expect("write");
        assert_eq!(stamp(&root.0, None), Stamp::default());

        let checked_out = TempDir::new();
        let (package, _) = checkout(&checked_out.0);
        let missing = resolve(&package, None, OsStr::new("/nonexistent/git"), &SOURCES);
        assert_eq!(missing, Ok(Stamp::default()));
    }

    #[test]
    fn a_given_commit_wins_over_every_other_source_and_is_clean() {
        let root = TempDir::new();
        let (package, _) = checkout(&root.0);
        fs::write(package.join("Cargo.toml"), "changed\n").expect("write");
        fs::write(
            package.join(".cargo_vcs_info.json"),
            r#"{"git":{"sha1":"0123456789abcdef0123456789abcdef01234567","dirty":true}}"#,
        )
        .expect("write");
        assert_eq!(
            stamp(&package, Some(COMMIT)),
            Stamp {
                commit: Some(COMMIT.to_owned()),
                dirty: false,
                watched: Vec::new(),
            }
        );
    }

    #[test]
    fn an_empty_given_commit_is_none_given() {
        let root = TempDir::new();
        let (package, head) = checkout(&root.0);
        assert_eq!(stamp(&package, Some("")).commit, Some(head));
    }

    #[test]
    fn a_malformed_given_commit_fails_the_build_naming_the_variable() {
        let root = TempDir::new();
        for given in [
            "1b7605c",
            "1B7605C69EC770223971786978F7E85225016DA1",
            "1b7605c69ec770223971786978f7e85225016da1-dirty",
            "1b7605c69ec770223971786978f7e85225016da10",
            "not a commit",
        ] {
            let refused = resolve(
                &root.0,
                Some(OsStr::new(given)),
                OsStr::new("git"),
                &SOURCES,
            );
            let message = refused.expect_err(given);
            assert!(message.contains("WEFORGE_COMMIT"), "{message}");
            assert!(message.contains(given), "{message}");
        }
    }

    #[test]
    fn a_packaged_copy_reads_cargos_record_before_git() {
        let root = TempDir::new();
        let (package, head) = checkout(&root.0);
        fs::write(package.join("Cargo.toml"), "changed\n").expect("write");
        let record = package.join(".cargo_vcs_info.json");
        for (contents, dirty) in [
            (
                format!(r#"{{"git":{{"sha1":"{COMMIT}"}},"path_in_vcs":"pkg"}}"#),
                false,
            ),
            (
                format!(r#"{{"git":{{"sha1":"{COMMIT}","dirty":false}}}}"#),
                false,
            ),
            (
                format!(r#"{{"git":{{"sha1":"{COMMIT}","dirty":true}}}}"#),
                true,
            ),
        ] {
            fs::write(&record, contents).expect("write the record");
            assert_eq!(
                stamp(&package, None),
                Stamp {
                    commit: Some(COMMIT.to_owned()),
                    dirty,
                    watched: vec![record.clone()],
                }
            );
        }
        // A record without a full commit is no record: Git answers.
        fs::write(&record, r#"{"git":{"sha1":"1b7605c"}}"#).expect("write the record");
        let fallen = stamp(&package, None);
        assert_eq!(fallen.commit, Some(head));
        assert!(fallen.dirty);
    }

    #[test]
    fn the_instructions_watch_and_then_set_both_variables() {
        let stamp = Stamp {
            commit: Some(COMMIT.to_owned()),
            dirty: true,
            watched: vec![PathBuf::from("/w/pkg"), PathBuf::from("/w/.git/HEAD")],
        };
        assert_eq!(
            stamp.instructions(),
            format!(
                "cargo::rerun-if-env-changed=WEFORGE_COMMIT\n\
                 cargo::rerun-if-changed=/w/pkg\n\
                 cargo::rerun-if-changed=/w/.git/HEAD\n\
                 cargo::rustc-env=WEFORGE_COMMIT={COMMIT}\n\
                 cargo::rustc-env=WEFORGE_DIRTY=true\n"
            )
        );
        assert_eq!(
            Stamp::default().instructions(),
            "cargo::rerun-if-env-changed=WEFORGE_COMMIT\n\
             cargo::rustc-env=WEFORGE_COMMIT=\n\
             cargo::rustc-env=WEFORGE_DIRTY=false\n"
        );
    }
}
