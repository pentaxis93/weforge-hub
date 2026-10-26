//! `cargo xtask check-versions`: that the repository's version follows the
//! rules in docs/release.md's Versions section, read against its release
//! tags and the main line, and that no v1 fixture on the main line changed.
//! It reads the history and the tags, so it is a command and not a test:
//! ops tests from a Git archive.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::git::{Git, scratch_file};
use crate::tags::{self, Tag};
use crate::versions::{self, GRAMMAR, Version};

/// The v1 baseline's fixtures, which only grow.
pub(crate) const FIXTURES: &str = "crates/registry-api/tests/v1/";

/// The root manifest, whose `[workspace.package]` carries the version.
const MANIFEST: &str = "Cargo.toml";

/// The install script, whose block of allowed signers names the keys that
/// sign releases.
pub(crate) const INSTALL_SCRIPT: &str = "release/install.sh";

const BEGIN_SIGNERS: &str = "# BEGIN allowed signers";
const END_SIGNERS: &str = "# END allowed signers";

const DEFAULT_MAIN: &str = "rad/main";
const USAGE: &str = "usage: cargo xtask check-versions [--main REF]";

/// One side of a comparison: the working tree's tracked files, or a commit.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Side<'a> {
    WorkingTree,
    Commit(&'a str),
}

impl Side<'_> {
    /// The bytes of `path` on this side, or `None` when it has no such file.
    pub(crate) fn read(self, git: &Git, path: &str) -> Result<Option<Vec<u8>>, String> {
        match self {
            Side::WorkingTree => match std::fs::read(git.root().join(path)) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(format!("cannot read {path}: {error}")),
            },
            Side::Commit(commit) => git.file_at(commit, path),
        }
    }
}

pub(crate) fn check(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match run(arguments) {
        Ok((version, defects)) if defects.is_empty() => {
            eprintln!("version check passed for {version}");
            ExitCode::SUCCESS
        }
        Ok((_, defects)) => {
            for defect in defects {
                eprintln!("version check failed: {defect}");
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("version check failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The version in the working tree, as text, and what is wrong.
fn run(arguments: impl Iterator<Item = OsString>) -> Result<(String, Vec<String>), String> {
    let main = parse(arguments)?;
    let git = Git::new(&workspace()?);
    let defects = defects(&git, &main)?;
    let version = working_version(&git)?
        .map_or_else(|| "no version".to_owned(), |version| version.to_string());
    Ok((version, defects))
}

/// The repository root, the workspace's.
pub(crate) fn workspace() -> Result<PathBuf, String> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "xtask manifest has no workspace parent".to_owned())
}

/// `--main REF`, at most once; `rad/main` without it.
fn parse(arguments: impl Iterator<Item = OsString>) -> Result<String, String> {
    let mut main = None;
    let mut arguments = arguments.map(|argument| argument.to_string_lossy().into_owned());
    while let Some(argument) = arguments.next() {
        match (argument.as_str(), &main) {
            ("--main", None) => {
                main = Some(
                    arguments
                        .next()
                        .ok_or_else(|| format!("--main needs a ref; {USAGE}"))?,
                );
            }
            _ => return Err(format!("unexpected argument {argument}; {USAGE}")),
        }
    }
    Ok(main.unwrap_or_else(|| DEFAULT_MAIN.to_owned()))
}

/// The version the working tree's root manifest carries, if it has one in
/// the grammar.
fn working_version(git: &Git) -> Result<Option<Version>, String> {
    let bytes = Side::WorkingTree
        .read(git, MANIFEST)?
        .ok_or_else(|| format!("{MANIFEST} is missing"))?;
    Ok(parsed(&bytes))
}

/// The version of the root manifest in `bytes`, if it has one in the
/// grammar.
fn parsed(bytes: &[u8]) -> Option<Version> {
    versions::workspace_version(&String::from_utf8_lossy(bytes))
        .as_deref()
        .and_then(Version::parse)
}

/// Everything wrong with the version in the working tree, read against the
/// release tags and `main`.
pub(crate) fn defects(git: &Git, main: &str) -> Result<Vec<String>, String> {
    let remote = tags::remote_of(main);
    let verified = git.test(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{main}^{{commit}}"),
    ])?;
    if !verified {
        return Err(format!(
            "cannot read {main}; fetch it with git fetch {}, or name the main line with --main",
            remote.unwrap_or("its remote")
        ));
    }
    // The block must be there to be maintained, whatever the version.
    signers_at(git, Side::WorkingTree)?;
    let mut defects = Vec::new();
    let tags = tags::release_tags(git, remote)?;
    match working_version(git)? {
        None => defects.push(format!(
            "{MANIFEST}'s [workspace.package] has no version in the grammar {GRAMMAR}"
        )),
        Some(version) => {
            if let Some(tag) = tags.iter().find(|tag| tag.version == version) {
                // A release is signed by a key its own install script lists,
                // as cargo xtask tag checks, so a later edit to the block
                // reads as a change since the tag, not a bad signature.
                let allowed = signers_at(git, Side::Commit(&tag.commit))?;
                defects.extend(released_defects(git, tag, Side::WorkingTree, &allowed)?);
            } else {
                defects.extend(tags::order_defect(version, &tags));
                if version.is_released() && reached(git, version, main)? {
                    defects.push(format!(
                        "{version} is on {main} but not tagged; tag the release commit with \
                         cargo xtask tag, or, if it was tagged, fetch the tags with git fetch {}",
                        remote.unwrap_or("its remote")
                    ));
                }
            }
        }
    }
    defects.extend(fixture_defects(git, main)?);
    if !defects.is_empty() && !git.test(&["merge-base", "--is-ancestor", main, "HEAD"])? {
        defects.push(format!(
            "HEAD does not contain {main}, whose tags and versions may have moved on since \
             this branch left it; rebase onto {main} and check again before acting on the \
             above"
        ));
    }
    Ok(defects)
}

/// The lines of `script` strictly between its begin and end markers, each
/// newline-terminated, or `None` when either marker is missing.
pub(crate) fn allowed_signers(script: &str) -> Option<String> {
    let mut lines = script.lines();
    lines.find(|line| *line == BEGIN_SIGNERS)?;
    let mut block = String::new();
    for line in lines {
        if line == END_SIGNERS {
            return Some(block);
        }
        block.push_str(line);
        block.push('\n');
    }
    None
}

/// The allowed signers of the install script on `side`.
pub(crate) fn signers_at(git: &Git, side: Side<'_>) -> Result<String, String> {
    side.read(git, INSTALL_SCRIPT)?
        .and_then(|bytes| allowed_signers(&String::from_utf8_lossy(&bytes)))
        .ok_or_else(|| {
            format!(
                "{INSTALL_SCRIPT} has no block between `{BEGIN_SIGNERS}` and `{END_SIGNERS}`, \
                 which names the keys that sign releases"
            )
        })
}

/// Whether `version` is on `main`: its root manifest says so there, or the
/// commit on HEAD's history that set it is an ancestor of `main`, which has
/// since moved past it.
fn reached(git: &Git, version: Version, main: &str) -> Result<bool, String> {
    if version_at(git, main)? == Some(version) {
        return Ok(true);
    }
    match setter(git, version)? {
        Some(commit) => git.test(&["merge-base", "--is-ancestor", &commit, main]),
        None => Ok(false),
    }
}

/// The newest commit on HEAD's history after which the root manifest
/// carries `version` where its parent's does not: the commit that set it.
fn setter(git: &Git, version: Version) -> Result<Option<String>, String> {
    for commit in git
        .text(&["log", "--format=%H", "HEAD", "--", MANIFEST])?
        .lines()
    {
        if version_at(git, commit)? == Some(version)
            && version_at(git, &format!("{commit}^"))? != Some(version)
        {
            return Ok(Some(commit.to_owned()));
        }
    }
    Ok(None)
}

/// What is wrong with a released version that `tag` names, seen from
/// `now`: the tag must be annotated, signed by a key in `allowed`, and on a
/// commit whose root manifest carries that version, and that commit must be the last change to the
/// repository at that version, so `now` must not differ from it in any
/// tracked file.
pub(crate) fn released_defects(
    git: &Git,
    tag: &Tag,
    now: Side<'_>,
    allowed: &str,
) -> Result<Option<String>, String> {
    if let Some(defect) = tag_defect(git, tag)? {
        return Ok(Some(defect));
    }
    if let Some(defect) = signature_defect(git, tag, allowed)? {
        return Ok(Some(defect));
    }
    let mut arguments = vec!["diff", "--quiet", tag.commit.as_str()];
    if let Side::Commit(commit) = now {
        arguments.push(commit);
    }
    arguments.push("--");
    if git.test(&arguments)? {
        return Ok(None);
    }
    arguments[1] = "--name-only";
    let changed = git.text(&arguments)?;
    Ok(Some(format!(
        "the repository changed since {} ({}); {}",
        tag.name,
        changed.lines().next().unwrap_or_default(),
        tag.version.raise_advice()
    )))
}

/// What is wrong with `tag` as a release tag: it must be annotated and on a
/// commit whose root manifest carries its version.
fn tag_defect(git: &Git, tag: &Tag) -> Result<Option<String>, String> {
    if !tag.annotated {
        return Ok(Some(format!(
            "{} is a lightweight tag; a release tag is annotated, as cargo xtask tag makes it: \
             delete it and tag again",
            tag.name
        )));
    }
    let at_tag = version_at(git, &tag.commit)?;
    Ok((at_tag != Some(tag.version)).then(|| {
        format!(
            "{} is on commit {}, whose {MANIFEST} says {}, not {}",
            tag.name,
            &tag.commit[..12.min(tag.commit.len())],
            at_tag.map_or_else(|| "no version".to_owned(), |version| version.to_string()),
            tag.version
        )
    }))
}

/// Whether `tag` carries an SSH signature by one of the `allowed` signers.
/// Git finds the principal itself: the block holds only release keys, so a
/// verified signature means a release key signed it. The tag is read by its
/// object ID, which a tag fetched from the remote has without a local ref.
///
/// Git picks the verifier from the signature's own format, and the allowed
/// signers file governs SSH signatures only, so a PGP or X.509
/// signature by a key in the local keyring would pass. The programs that
/// verify those two are set to `false`, which fails them, so that only an
/// SSH signature can pass.
fn signature_defect(git: &Git, tag: &Tag, allowed: &str) -> Result<Option<String>, String> {
    let file = scratch_file(allowed.as_bytes())?;
    let path = file
        .path
        .to_str()
        .ok_or_else(|| "the temporary directory's path is not UTF-8".to_owned())?;
    let signers = format!("gpg.ssh.allowedSignersFile={path}");
    let arguments = [
        "-c",
        &signers,
        "-c",
        "gpg.program=false",
        "-c",
        "gpg.openpgp.program=false",
        "-c",
        "gpg.x509.program=false",
        "verify-tag",
        &tag.object,
    ];
    let output = git.output(&arguments)?;
    match output.status.code() {
        Some(0) => return Ok(None),
        Some(1) => {}
        _ => {
            return Err(format!(
                "git {} failed with {}: {}",
                arguments.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(String::new, |line| format!(" (git: {line})"));
    let advice = if tag.published {
        "it is published, and a published tag never moves; release a new version instead"
    } else {
        "delete it and tag again with cargo xtask tag"
    };
    Ok(Some(format!(
        "{} is not signed by a key between the allowed signers lines of \
         {INSTALL_SCRIPT}{reason}; {advice}",
        tag.name
    )))
}

/// The release tag at `version`, resolved as `check-versions` and `tag`
/// resolve one: read locally and from `remote`'s fetched tags with no
/// disagreement between the two, annotated, and on a commit whose root
/// manifest carries `version`. Its signature is not verified here; that is
/// done when the tag is made and by `check-versions`. Whatever checks a
/// deployment against a release uses this, after fetching the tags.
pub(crate) fn release_tag(
    git: &Git,
    remote: Option<&str>,
    version: Version,
) -> Result<Tag, String> {
    let name = tags::tag_name(version);
    let tag = tags::release_tags(git, remote)?
        .into_iter()
        .find(|tag| tag.version == version)
        .ok_or_else(|| match remote {
            Some(remote) => format!("there is no tag {name}, locally or fetched from {remote}"),
            None => format!("there is no tag {name}"),
        })?;
    match tag_defect(git, &tag)? {
        Some(defect) => Err(defect),
        None => Ok(tag),
    }
}

/// The version in the root manifest at `commit`.
pub(crate) fn version_at(git: &Git, commit: &str) -> Result<Option<Version>, String> {
    Ok(git.file_at(commit, MANIFEST)?.as_deref().and_then(parsed))
}

/// Each v1 fixture on `main` must be byte-identical in the working tree; a
/// new one passes. The fixtures are read where HEAD left `main`, so that a
/// fixture `main` gained since is not reported as deleted on a branch that
/// predates it.
fn fixture_defects(git: &Git, main: &str) -> Result<Vec<String>, String> {
    let base = git.text(&["merge-base", "HEAD", main])?;
    let listing = git.text(&["ls-tree", "-r", "--name-only", &base, "--", FIXTURES])?;
    let mut defects = Vec::new();
    for path in listing.lines() {
        let before = git.file_at(&base, path)?;
        let change = match Side::WorkingTree.read(git, path)? {
            None => "deleted",
            Some(now) if Some(&now) != before.as_ref() => "edited",
            Some(_) => continue,
        };
        defects.push(format!(
            "{path} was {change}; a v1 fixture never changes once it is on {main}: a change \
             to a v1 reply's shape needs a new wire contract version \
             (contracts/registry-api.md#evolution)"
        ));
    }
    Ok(defects)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{FIXTURES, allowed_signers, defects, parse, release_tag};
    use crate::testing::Repo;
    use crate::versions::Version;

    fn check(repo: &Repo) -> Vec<String> {
        defects(&repo.handle(), "rad/main").unwrap()
    }

    fn one(repo: &Repo) -> String {
        let defects = check(repo);
        assert_eq!(defects.len(), 1, "{defects:?}");
        defects.into_iter().next().unwrap()
    }

    #[test]
    fn main_defaults_to_rad_main_and_is_given_once() {
        let parsed = |arguments: &[&str]| parse(arguments.iter().map(Into::into));
        assert_eq!(parsed(&[]).unwrap(), "rad/main");
        assert_eq!(parsed(&["--main", "origin/main"]).unwrap(), "origin/main");
        assert!(parsed(&["--main"]).is_err());
        assert!(parsed(&["--main", "a", "--main", "b"]).is_err());
        assert!(parsed(&["--verbose"]).is_err());
    }

    #[test]
    fn an_unreleased_version_above_its_tags_passes() {
        let repo = Repo::new();
        repo.workspace();
        assert_eq!(check(&repo), Vec::<String>::new());
    }

    #[test]
    fn a_pending_release_passes_until_it_reaches_main() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        repo.commit("release 0.1.0");
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.push_main();
        assert_eq!(
            one(&repo),
            "0.1.0 is on rad/main but not tagged; tag the release commit with \
             cargo xtask tag, or, if it was tagged, fetch the tags with git fetch rad"
        );
    }

    #[test]
    fn a_release_main_has_moved_past_is_still_untagged() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.set_version("0.2.0-dev");
        repo.commit("begin 0.2.0");
        repo.push_main();
        repo.git(&["checkout", "--quiet", "-b", "feature", &release]);
        let defects = check(&repo);
        assert_eq!(
            defects[0],
            "0.1.0 is on rad/main but not tagged; tag the release commit with \
             cargo xtask tag, or, if it was tagged, fetch the tags with git fetch rad"
        );
        // The branch is behind rad/main, so the failure ends by saying so.
        assert_eq!(defects.len(), 2, "{defects:?}");
        assert!(defects[1].starts_with("HEAD does not contain rad/main"));
    }

    #[test]
    fn a_tagged_commit_is_the_last_at_its_version() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.tag("releases/0.1.0", &release);
        assert_eq!(check(&repo), Vec::<String>::new());
        // Untracked: still the same tree.
        repo.write("notes.txt", "untracked\n");
        assert_eq!(check(&repo), Vec::<String>::new());
        // A tracked change at 0.1.0.
        repo.write("README.md", "Later.\n");
        assert_eq!(
            check(&repo),
            [
                "the repository changed since releases/0.1.0 (README.md); set the version to \
                 0.1.1-dev, or 0.2.0-dev if the change breaks a contract"
            ]
        );
        repo.commit("later without a raise");
        repo.push_main();
        assert_eq!(check(&repo).len(), 1);
        repo.set_version("0.1.1-dev");
        repo.commit("raise");
        assert_eq!(check(&repo), Vec::<String>::new());
    }

    #[test]
    fn a_changed_candidate_returns_to_its_base_s_development_line() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.2.0-rc.1");
        let candidate = repo.commit("release 0.2.0-rc.1");
        repo.push_main();
        repo.tag("releases/0.2.0-rc.1", &candidate);
        repo.write("README.md", "Later.\n");
        assert_eq!(
            one(&repo),
            "the repository changed since releases/0.2.0-rc.1 (README.md); set the version to \
             0.2.0-dev"
        );
        repo.set_version("0.2.0-dev");
        assert_eq!(check(&repo), Vec::<String>::new());
    }

    #[test]
    fn the_allowed_signers_are_the_lines_between_the_markers() {
        let script = "#!/bin/sh\nallowed_signers() {\n  cat <<'EOF'\n# BEGIN allowed signers\n\
                      # babbie\nweforge ssh-ed25519 AAAA\n# END allowed signers\nEOF\n}\n";
        assert_eq!(
            allowed_signers(script).as_deref(),
            Some("# babbie\nweforge ssh-ed25519 AAAA\n")
        );
        assert_eq!(allowed_signers("# BEGIN allowed signers\n"), None);
        assert_eq!(allowed_signers(""), None);
    }

    /// The start of the signature defect of a tag on `releases/0.1.0`, before
    /// any reason Git gave, and the advice that ends it.
    const UNSIGNED: &str = "releases/0.1.0 is not signed by a key between the allowed signers \
                            lines of release/install.sh";
    const RETAG: &str = "; delete it and tag again with cargo xtask tag";
    const PUBLISHED: &str =
        "; it is published, and a published tag never moves; release a new version instead";

    /// The only defect of `repo` is a signature defect that ends with `advice`.
    fn unsigned(repo: &Repo, advice: &str) -> String {
        let defect = one(repo);
        assert!(defect.starts_with(UNSIGNED), "{defect}");
        assert!(defect.ends_with(advice), "{defect}");
        defect
    }

    #[test]
    fn a_tag_signed_by_a_listed_key_passes_and_any_other_fails() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.tag("releases/0.1.0", &release);
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.unsigned_tag("releases/0.1.0", &release);
        let defect = unsigned(&repo, RETAG);
        assert!(defect.contains(" (git: "), "{defect}");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        let stranger = repo.stranger_key_path();
        repo.tag_with("releases/0.1.0", &release, &stranger);
        unsigned(&repo, RETAG);
    }

    #[test]
    fn a_published_tag_with_a_bad_signature_is_replaced_by_a_new_version() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        let stranger = repo.stranger_key_path();
        repo.tag_with("releases/0.1.0", &release, &stranger);
        unsigned(&repo, RETAG);
        repo.push_tag("releases/0.1.0");
        unsigned(&repo, PUBLISHED);
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        unsigned(&repo, PUBLISHED);
    }

    #[test]
    fn a_pgp_signature_fails_even_when_the_local_verifier_accepts_it() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.pgp_tag("releases/0.1.0", &release);
        // The stand-in program, still configured, calls the signature good.
        assert!(
            repo.handle()
                .test(&["verify-tag", "releases/0.1.0"])
                .unwrap()
        );
        unsigned(&repo, RETAG);
    }

    #[test]
    fn a_tag_only_the_remote_has_is_verified_by_its_object_id() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.tag("releases/0.1.0", &release);
        repo.push_tag("releases/0.1.0");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.git(&["push", "--quiet", "rad", "--delete", "releases/0.1.0"]);
        repo.git(&["update-ref", "-d", "refs/remotes/rad/tags/releases/0.1.0"]);
        repo.unsigned_tag("releases/0.1.0", &release);
        repo.push_tag("releases/0.1.0");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        unsigned(&repo, PUBLISHED);
    }

    #[test]
    fn an_install_script_without_the_signers_block_is_an_error() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.tag("releases/0.1.0", &release);
        repo.write("release/install.sh", "#!/bin/sh\n");
        let error = defects(&repo.handle(), "rad/main").unwrap_err();
        assert_eq!(
            error,
            "release/install.sh has no block between `# BEGIN allowed signers` and \
             `# END allowed signers`, which names the keys that sign releases"
        );
        // The tag is verified against its own commit's signers, so an edit
        // to the block since then is a change to raise for.
        repo.write(
            "release/install.sh",
            "# BEGIN allowed signers\n# END allowed signers\n",
        );
        let defect = one(&repo);
        assert!(
            defect.starts_with("the repository changed since releases/0.1.0 (release/install.sh)"),
            "{defect}"
        );
        // An empty block accepts no key.
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.set_version("0.1.1");
        let empty = repo.commit("release 0.1.1 with no signers");
        repo.push_main();
        repo.tag("releases/0.1.1", &empty);
        let defect = one(&repo);
        assert!(
            defect.starts_with("releases/0.1.1 is not signed by a key between the allowed signers"),
            "{defect}"
        );
    }

    #[test]
    fn a_clone_without_the_tags_fails_rather_than_passes() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.tag("releases/0.1.0", &release);
        repo.push_tag("releases/0.1.0");
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.git(&["update-ref", "-d", "refs/remotes/rad/tags/releases/0.1.0"]);
        assert!(one(&repo).contains("fetch the tags with git fetch rad"));
    }

    #[test]
    fn a_lightweight_tag_or_one_on_another_version_fails() {
        let repo = Repo::new();
        let unreleased = repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        repo.lightweight_tag("releases/0.1.0", &release);
        assert_eq!(
            one(&repo),
            "releases/0.1.0 is a lightweight tag; a release tag is annotated, as cargo xtask \
             tag makes it: delete it and tag again"
        );
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.tag("releases/0.1.0", &unreleased);
        let short = &unreleased[..12];
        assert_eq!(
            one(&repo),
            format!(
                "releases/0.1.0 is on commit {short}, whose Cargo.toml says 0.1.0-dev, not 0.1.0"
            )
        );
    }

    #[test]
    fn a_release_tag_resolves_only_when_annotated_on_its_version_s_commit() {
        let repo = Repo::new();
        let unreleased = repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
        repo.push_main();
        let version = Version::parse("0.1.0").unwrap();
        let resolve = || release_tag(&repo.handle(), Some("rad"), version);
        assert_eq!(
            resolve().unwrap_err(),
            "there is no tag releases/0.1.0, locally or fetched from rad"
        );
        repo.lightweight_tag("releases/0.1.0", &release);
        assert!(resolve().unwrap_err().contains("is a lightweight tag"));
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.tag("releases/0.1.0", &unreleased);
        assert!(resolve().unwrap_err().contains("says 0.1.0-dev, not 0.1.0"));
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.tag("releases/0.1.0", &release);
        assert_eq!(resolve().unwrap().commit, release);
        repo.push_tag("releases/0.1.0");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.tag("releases/0.1.0", &unreleased);
        assert!(resolve().unwrap_err().contains("one of them is wrong"));
    }

    #[test]
    fn an_unreleased_version_below_a_tag_fails() {
        let repo = Repo::new();
        let commit = repo.workspace();
        repo.tag("releases/0.1.0", &commit);
        assert!(one(&repo).starts_with("0.1.0-dev is not above releases/0.1.0, already released"));
    }

    #[test]
    fn a_missing_main_line_is_an_error_naming_the_fetch() {
        let repo = Repo::new();
        repo.workspace();
        repo.git(&["update-ref", "-d", "refs/remotes/rad/main"]);
        let error = defects(&repo.handle(), "rad/main").unwrap_err();
        assert_eq!(
            error,
            "cannot read rad/main; fetch it with git fetch rad, or name the main line with --main"
        );
    }

    #[test]
    fn a_fixture_on_main_never_changes_and_a_new_one_passes() {
        let repo = Repo::new();
        repo.workspace();
        repo.write(&format!("{FIXTURES}status.json"), "{\"registered\":true}\n");
        repo.write(&format!("{FIXTURES}error.json"), "{\"error\":{}}\n");
        repo.commit("fixtures");
        repo.push_main();
        repo.write(&format!("{FIXTURES}discovery.json"), "{\"contracts\":[]}\n");
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.write(&format!("{FIXTURES}status.json"), "{\"listed\":true}\n");
        std::fs::remove_file(repo.work.join(format!("{FIXTURES}error.json"))).unwrap();
        assert_eq!(
            check(&repo),
            [
                format!(
                    "{FIXTURES}error.json was deleted; a v1 fixture never changes once it is \
                     on rad/main: a change to a v1 reply's shape needs a new wire contract \
                     version (contracts/registry-api.md#evolution)"
                ),
                format!(
                    "{FIXTURES}status.json was edited; a v1 fixture never changes once it is \
                     on rad/main: a change to a v1 reply's shape needs a new wire contract \
                     version (contracts/registry-api.md#evolution)"
                ),
            ]
        );
    }

    #[test]
    fn a_branch_behind_main_is_told_to_rebase_and_not_charged_with_main_s_fixtures() {
        let repo = Repo::new();
        let branch_point = repo.workspace();
        repo.write(&format!("{FIXTURES}status.json"), "{\"registered\":true}\n");
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0 with a fixture");
        repo.push_main();
        repo.tag("releases/0.1.0", &release);
        repo.push_tag("releases/0.1.0");
        repo.git(&["checkout", "--quiet", "--detach", &branch_point]);
        repo.write("crates/app/src/lib.rs", "//! A package, changed.\n");
        let defects = check(&repo);
        assert_eq!(defects.len(), 2, "{defects:?}");
        assert!(defects[0].starts_with("0.1.0-dev is not above releases/0.1.0, already released"));
        assert_eq!(
            defects[1],
            "HEAD does not contain rad/main, whose tags and versions may have moved on since \
             this branch left it; rebase onto rad/main and check again before acting on the \
             above"
        );
        repo.git(&["checkout", "--quiet", "main"]);
        repo.git(&["reset", "--quiet", "--hard", &release]);
        assert_eq!(check(&repo), Vec::<String>::new());
    }
}
