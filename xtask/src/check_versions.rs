//! `cargo xtask check-versions`: that each versioned package's version
//! follows the rules in docs/release.md's Versions section, read against
//! its tags and the main line, and that no v1 fixture on the main line
//! changed. It reads the history and the tags, so it is a command and not a
//! test: ops tests from a Git archive.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::Value;

use crate::git::Git;
use crate::inputs::{self, Package, Side};
use crate::tags::{self, Tag};
use crate::versions::{self, VERSIONED, Version};

/// The v1 baseline's fixtures, which only grow.
pub(crate) const FIXTURES: &str = "crates/registry-api/tests/v1/";

const DEFAULT_MAIN: &str = "rad/main";
const USAGE: &str = "usage: cargo xtask check-versions [--main REF]";

pub(crate) fn check(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match run(arguments) {
        Ok(defects) if defects.is_empty() => {
            eprintln!("version check passed for {}", VERSIONED.join(", "));
            ExitCode::SUCCESS
        }
        Ok(defects) => {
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

fn run(arguments: impl Iterator<Item = OsString>) -> Result<Vec<String>, String> {
    let main = parse(arguments)?;
    let (root, packages) = workspace()?;
    defects(&Git::new(&root), &packages, &main)
}

/// The repository root and the versioned packages, as `cargo metadata`
/// describes this workspace.
pub(crate) fn workspace() -> Result<(PathBuf, Vec<Package>), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| "xtask manifest has no workspace parent".to_owned())?
        .to_path_buf();
    let packages = packages(&super::publish::metadata(&root, true)?)?;
    Ok((root, packages))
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

/// The packages the seed's release build selects with `-p`.
fn release_selection() -> impl Iterator<Item = &'static str> {
    crate::RELEASE_PACKAGES
        .windows(2)
        .filter(|pair| pair[0] == "-p")
        .map(|pair| pair[1])
}

/// A package's directory, from its manifest's path in `cargo metadata`.
fn directory(package: &Value) -> PathBuf {
    Path::new(package["manifest_path"].as_str().unwrap_or_default())
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// The directories of the workspace packages `package` builds from, through
/// normal and build dependencies, optional ones included, without its own.
fn builds_from(package: &Value, by_directory: &BTreeMap<PathBuf, &Value>) -> BTreeSet<PathBuf> {
    let own = directory(package);
    let mut found = BTreeSet::new();
    let mut pending = vec![package];
    while let Some(current) = pending.pop() {
        for dependency in current["dependencies"].as_array().into_iter().flatten() {
            let builds_from = dependency["kind"].is_null() || dependency["kind"] == "build";
            let Some(path) = dependency["path"].as_str().filter(|_| builds_from) else {
                continue;
            };
            let path = PathBuf::from(path);
            if path != own
                && found.insert(path.clone())
                && let Some(&next) = by_directory.get(&path)
            {
                pending.push(next);
            }
        }
    }
    found
}

/// The versioned packages as `cargo metadata` describes the workspace:
/// each one's directory, those of the workspace packages it builds from,
/// through normal and build dependencies, optional ones included, and
/// those of the other packages its release build selects with it.
///
/// The retained packaging rules give packages marked `publish = true`
/// no siblings, modeling `weforge` and its libraries as built alone with
/// no other workspace member selecting their features. The seed's programs
/// ship from one build of several packages: the seed's release build,
/// which selects both programs and builds the workspace packages they
/// depend on with them. A member outside it, such as `xtask` or a test
/// crate, is no program's input.
///
/// A root manifest that patches or replaces a dependency with a local path
/// is refused: those sources would be no package's input.
pub(crate) fn packages(metadata: &Value) -> Result<Vec<Package>, String> {
    let root = PathBuf::from(
        metadata["workspace_root"]
            .as_str()
            .ok_or("cargo metadata names no workspace root")?,
    );
    let manifest = std::fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|error| format!("cannot read the root Cargo.toml: {error}"))?;
    let manifest: toml::Table = toml::from_str(&manifest)
        .map_err(|error| format!("cannot read the root Cargo.toml as TOML: {error}"))?;
    if let Some(entry) = local_patch(&manifest) {
        return Err(format!(
            "the root Cargo.toml's {entry} redirects a dependency to a local path, and \
             check-versions does not support local-path patches: the patched sources are no \
             package's input, and a path package has no checksum in Cargo.lock"
        ));
    }
    let all = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata lists no packages")?;
    let relative = |path: &Path| {
        path.strip_prefix(&root)
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .map_err(|_| format!("{} is outside the workspace", path.display()))
    };
    let by_directory: BTreeMap<PathBuf, &Value> = all
        .iter()
        .map(|package| (directory(package), package))
        .collect();
    // The seed's release build: the members it selects and the workspace
    // packages they build from, across all of which Cargo unifies features.
    let mut selected = BTreeSet::new();
    for name in release_selection() {
        let package = all
            .iter()
            .find(|package| package["name"] == name)
            .ok_or_else(|| {
                format!("the seed's release build selects {name}, which is not a workspace package")
            })?;
        selected.insert(relative(&directory(package))?);
        for path in builds_from(package, &by_directory) {
            selected.insert(relative(&path)?);
        }
    }
    let published = crate::publish::names();
    VERSIONED
        .iter()
        .map(|name| {
            let package = all
                .iter()
                .find(|package| package["name"] == *name)
                .ok_or_else(|| format!("{name} is not a workspace package"))?;
            let dir = relative(&directory(package))?;
            let mut inputs = vec![dir.clone()];
            for path in builds_from(package, &by_directory) {
                inputs.push(relative(&path)?);
            }
            let siblings = if published.contains(name) {
                Vec::new()
            } else {
                selected
                    .iter()
                    .filter(|other| **other != dir)
                    .cloned()
                    .collect()
            };
            Ok(Package {
                name: (*name).to_owned(),
                dir,
                inputs,
                siblings,
            })
        })
        .collect()
}

/// The first entry of a root manifest's `[patch.<source>]` or `[replace]`
/// tables that has a `path`, named as a table header:
/// `[patch.crates-io.serde]`.
fn local_patch(root: &toml::Table) -> Option<String> {
    let key = |key: &str| {
        if key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            key.to_owned()
        } else {
            format!("{key:?}")
        }
    };
    let has_path = |entry: &toml::Value| entry.get("path").is_some();
    let tables = |name: &str| root.get(name).and_then(toml::Value::as_table);
    for (source, entries) in tables("patch").into_iter().flatten() {
        for (name, entry) in entries.as_table().into_iter().flatten() {
            if has_path(entry) {
                return Some(format!("[patch.{}.{}]", key(source), key(name)));
            }
        }
    }
    tables("replace")
        .into_iter()
        .flatten()
        .find(|(_, entry)| has_path(entry))
        .map(|(spec, _)| format!("[replace.{}]", key(spec)))
}

/// Everything wrong with the versions in the working tree, read against
/// each package's tags and `main`.
pub(crate) fn defects(git: &Git, packages: &[Package], main: &str) -> Result<Vec<String>, String> {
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
    let mut defects = Vec::new();
    for package in packages {
        let tags = tags::package_tags(git, remote, &package.name)?;
        let manifest = format!("{}/Cargo.toml", package.dir);
        let bytes = Side::WorkingTree
            .read(git, &manifest)?
            .ok_or_else(|| format!("{manifest} is missing"))?;
        let Some(version) = versions::manifest_version(&String::from_utf8_lossy(&bytes))
            .as_deref()
            .and_then(Version::parse)
        else {
            defects.push(format!(
                "{manifest} has no version in the grammar X.Y.Z, X.Y.Z-dev or X.Y.Z-dev.N"
            ));
            continue;
        };
        if let Some(tag) = tags.iter().find(|tag| tag.version == version) {
            defects.extend(released_defects(git, package, tag, Side::WorkingTree)?);
            continue;
        }
        defects.extend(tags::order_defect(&package.name, version, &tags));
        if version.is_released() && reached(git, package, version, main)? {
            defects.push(format!(
                "{} {version} is on {main} but not tagged; tag the release commit with cargo \
                 xtask tag, or, if it was tagged, fetch the tags with git fetch {}",
                package.name,
                remote.unwrap_or("its remote")
            ));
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

/// Whether `version` of `package` is on `main`: its manifest says so there,
/// or the commit on HEAD's history that set it is an ancestor of `main`,
/// which has since moved past it.
fn reached(git: &Git, package: &Package, version: Version, main: &str) -> Result<bool, String> {
    if version_at(git, main, package)? == Some(version) {
        return Ok(true);
    }
    match setter(git, package, version)? {
        Some(commit) => git.test(&["merge-base", "--is-ancestor", &commit, main]),
        None => Ok(false),
    }
}

/// The newest commit on HEAD's history after which `package`'s manifest
/// carries `version` where its parent's does not: the commit that set it.
fn setter(git: &Git, package: &Package, version: Version) -> Result<Option<String>, String> {
    let manifest = format!("{}/Cargo.toml", package.dir);
    for commit in git
        .text(&["log", "--format=%H", "HEAD", "--", &manifest])?
        .lines()
    {
        if version_at(git, commit, package)? == Some(version)
            && version_at(git, &format!("{commit}^"), package)? != Some(version)
        {
            return Ok(Some(commit.to_owned()));
        }
    }
    Ok(None)
}

/// What is wrong with a released version that `tag` names, seen from
/// `now`: the tag must be annotated and on a commit whose manifest carries
/// that version, and the package's inputs must not have changed since that
/// commit.
pub(crate) fn released_defects(
    git: &Git,
    package: &Package,
    tag: &Tag,
    now: Side<'_>,
) -> Result<Option<String>, String> {
    if let Some(defect) = tag_defect(git, package, tag)? {
        return Ok(Some(defect));
    }
    Ok(
        inputs::changed(git, package, &tag.commit, now)?.map(|input| {
            format!(
                "{} changed since {} ({input}); {}",
                package.name,
                tag.name,
                tag.version.raise_advice()
            )
        }),
    )
}

/// What is wrong with `tag` as a release tag of `package`: it must be
/// annotated and on a commit whose manifest carries its version.
fn tag_defect(git: &Git, package: &Package, tag: &Tag) -> Result<Option<String>, String> {
    if !tag.annotated {
        return Ok(Some(format!(
            "{} is a lightweight tag; a release tag is annotated, as cargo xtask tag makes it: \
             delete it and tag again",
            tag.name
        )));
    }
    let at_tag = version_at(git, &tag.commit, package)?;
    Ok((at_tag != Some(tag.version)).then(|| {
        format!(
            "{} is on commit {}, whose {}/Cargo.toml says {}, not {}",
            tag.name,
            &tag.commit[..12.min(tag.commit.len())],
            package.dir,
            at_tag.map_or_else(|| "no version".to_owned(), |version| version.to_string()),
            tag.version
        )
    }))
}

/// `package`'s release tag at `version`, as `check-versions` and `tag`
/// accept one: read locally and from `remote`'s fetched tags with no
/// disagreement between the two, annotated, and on a commit whose manifest
/// carries `version`. Whatever checks a deployment against a release uses
/// this, after fetching the tags.
pub(crate) fn release_tag(
    git: &Git,
    remote: Option<&str>,
    package: &Package,
    version: Version,
) -> Result<Tag, String> {
    let name = tags::tag_name(&package.name, version);
    let tag = tags::package_tags(git, remote, &package.name)?
        .into_iter()
        .find(|tag| tag.version == version)
        .ok_or_else(|| match remote {
            Some(remote) => format!("there is no tag {name}, locally or fetched from {remote}"),
            None => format!("there is no tag {name}"),
        })?;
    match tag_defect(git, package, &tag)? {
        Some(defect) => Err(defect),
        None => Ok(tag),
    }
}

/// `package`'s version in its manifest at `commit`.
pub(crate) fn version_at(
    git: &Git,
    commit: &str,
    package: &Package,
) -> Result<Option<Version>, String> {
    let Some(bytes) = git.file_at(commit, &format!("{}/Cargo.toml", package.dir))? else {
        return Ok(None);
    };
    Ok(versions::manifest_version(&String::from_utf8_lossy(&bytes))
        .as_deref()
        .and_then(Version::parse))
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
    use std::path::{Component, Path, PathBuf};

    use super::{FIXTURES, defects, local_patch, packages, parse, release_tag};
    use crate::inputs::{Package, Side};
    use crate::testing::Repo;
    use crate::versions::Version;

    fn app() -> Package {
        Package {
            name: "app".to_owned(),
            dir: "crates/app".to_owned(),
            inputs: vec!["crates/app".to_owned(), "crates/lib".to_owned()],
            siblings: Vec::new(),
        }
    }

    fn check(repo: &Repo) -> Vec<String> {
        defects(&repo.handle(), &[app()], "rad/main").unwrap()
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
        repo.set_version("crates/app", "0.1.0");
        repo.commit("release app 0.1.0");
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.push_main();
        assert_eq!(
            one(&repo),
            "app 0.1.0 is on rad/main but not tagged; tag the release commit with \
             cargo xtask tag, or, if it was tagged, fetch the tags with git fetch rad"
        );
    }

    #[test]
    fn a_release_main_has_moved_past_is_still_untagged() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        repo.set_version("crates/app", "0.2.0-dev");
        repo.commit("begin app 0.2.0");
        repo.push_main();
        repo.git(&["checkout", "--quiet", "-b", "feature", &release]);
        let defects = check(&repo);
        assert_eq!(
            defects[0],
            "app 0.1.0 is on rad/main but not tagged; tag the release commit with \
             cargo xtask tag, or, if it was tagged, fetch the tags with git fetch rad"
        );
        // The branch is behind rad/main, so the failure ends by saying so.
        assert_eq!(defects.len(), 2, "{defects:?}");
        assert!(defects[1].starts_with("HEAD does not contain rad/main"));
    }

    #[test]
    fn a_tagged_unchanged_release_passes_and_a_change_fails_naming_the_raise() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        repo.tag("app-0.1.0", &release);
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.write("crates/lib/src/lib.rs", "//! Changed.\n");
        assert_eq!(
            one(&repo),
            "app changed since app-0.1.0 (crates/lib/src/lib.rs); set its version to \
             0.1.1-dev, or 0.2.0-dev if the change breaks its contract"
        );
        repo.set_version("crates/app", "0.1.1-dev");
        assert_eq!(check(&repo), Vec::<String>::new());
    }

    #[test]
    fn a_clone_without_the_tags_fails_rather_than_passes() {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        repo.tag("app-0.1.0", &release);
        repo.push_tag("app-0.1.0");
        assert_eq!(check(&repo), Vec::<String>::new());
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.git(&["update-ref", "-d", "refs/remotes/rad/tags/app-0.1.0"]);
        assert!(one(&repo).contains("fetch the tags with git fetch rad"));
    }

    #[test]
    fn a_lightweight_tag_or_one_on_another_version_fails() {
        let repo = Repo::new();
        let unreleased = repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        repo.lightweight_tag("app-0.1.0", &release);
        assert_eq!(
            one(&repo),
            "app-0.1.0 is a lightweight tag; a release tag is annotated, as cargo xtask tag \
             makes it: delete it and tag again"
        );
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &unreleased);
        let short = &unreleased[..12];
        assert_eq!(
            one(&repo),
            format!(
                "app-0.1.0 is on commit {short}, whose crates/app/Cargo.toml says 0.1.0-dev, \
                 not 0.1.0"
            )
        );
    }

    #[test]
    fn a_release_tag_resolves_only_when_check_versions_would_accept_it() {
        let repo = Repo::new();
        let unreleased = repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        let version = Version::parse("0.1.0").unwrap();
        let resolve = || release_tag(&repo.handle(), Some("rad"), &app(), version);
        assert_eq!(
            resolve().unwrap_err(),
            "there is no tag app-0.1.0, locally or fetched from rad"
        );
        repo.lightweight_tag("app-0.1.0", &release);
        assert!(resolve().unwrap_err().contains("is a lightweight tag"));
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &unreleased);
        assert!(resolve().unwrap_err().contains("says 0.1.0-dev, not 0.1.0"));
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &release);
        assert_eq!(resolve().unwrap().commit, release);
        repo.push_tag("app-0.1.0");
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &unreleased);
        assert!(resolve().unwrap_err().contains("one of them is wrong"));
    }

    #[test]
    fn an_unreleased_version_below_a_tag_fails() {
        let repo = Repo::new();
        let commit = repo.workspace();
        repo.tag("app-0.1.0", &commit);
        assert!(one(&repo).starts_with("app 0.1.0-dev is not above app-0.1.0, already released"));
    }

    #[test]
    fn a_missing_main_line_is_an_error_naming_the_fetch() {
        let repo = Repo::new();
        repo.workspace();
        repo.git(&["update-ref", "-d", "refs/remotes/rad/main"]);
        let error = defects(&repo.handle(), &[app()], "rad/main").unwrap_err();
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
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0 with a fixture");
        repo.push_main();
        repo.tag("app-0.1.0", &release);
        repo.push_tag("app-0.1.0");
        repo.git(&["checkout", "--quiet", "--detach", &branch_point]);
        repo.write("crates/app/src/lib.rs", "//! A package, changed.\n");
        let defects = check(&repo);
        assert_eq!(defects.len(), 2, "{defects:?}");
        assert!(defects[0].starts_with("app 0.1.0-dev is not above app-0.1.0, already released"));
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

    fn workspace_metadata() -> serde_json::Value {
        let output = std::process::Command::new(crate::cargo())
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[test]
    fn each_versioned_package_builds_from_the_directories_metadata_names() {
        let packages = packages(&workspace_metadata()).unwrap();
        let inputs = |name: &str| {
            packages
                .iter()
                .find(|package| package.name == name)
                .unwrap()
                .inputs
                .clone()
        };
        assert_eq!(
            inputs("weforge"),
            [
                "crates/weforge",
                "crates/conventions",
                "crates/registry-api",
                "crates/status-api",
            ]
        );
        assert_eq!(
            inputs("registry"),
            [
                "crates/registry",
                "crates/conventions",
                "crates/registry-api",
                "crates/registry-core",
                "crates/seed-radicle",
            ]
        );
        assert_eq!(inputs("weforge-conventions"), ["crates/conventions"]);
    }

    /// The seed's release build selects its two programs and builds the
    /// workspace packages they depend on with them; no other member is in
    /// it. The retained packaging rules model the client and its libraries,
    /// marked `publish = true`, as built alone.
    #[test]
    fn the_siblings_are_the_other_packages_of_the_seed_s_release_build() {
        let packages = packages(&workspace_metadata()).unwrap();
        let siblings = |name: &str| {
            packages
                .iter()
                .find(|package| package.name == name)
                .unwrap()
                .siblings
                .clone()
        };
        for published in crate::publish::names() {
            assert_eq!(siblings(published), Vec::<String>::new(), "{published}");
        }
        assert_eq!(
            siblings("registry"),
            [
                "crates/conventions",
                "crates/observatory",
                "crates/registry-api",
                "crates/registry-core",
                "crates/seed-radicle",
            ]
        );
        assert_eq!(
            siblings("observatory"),
            [
                "crates/conventions",
                "crates/registry",
                "crates/registry-api",
                "crates/registry-core",
                "crates/seed-radicle",
            ]
        );
    }

    /// A workspace of the versioned packages, each depending on
    /// `weforge-conventions` but the status API, the two programs on the
    /// registry API too and the command on both libraries,
    /// committed and pushed as `main`.
    fn versioned_workspace(repo: &Repo) -> String {
        repo.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n\n\
             [workspace.dependencies]\n\
             weforge-conventions = { path = \"crates/conventions\", version = \"0.1.0-dev\" }\n\
             weforge-registry-api = { path = \"crates/registry-api\", version = \"0.1.0-dev\" }\n\
             weforge-status-api = { path = \"crates/status-api\", version = \"0.1.0-dev\" }\n",
        );
        let mut lock = vec!["version = 4\n".to_owned()];
        for (dir, name, dependencies) in [
            ("conventions", "weforge-conventions", &[][..]),
            (
                "registry-api",
                "weforge-registry-api",
                &["weforge-conventions"][..],
            ),
            ("status-api", "weforge-status-api", &[][..]),
            (
                "weforge",
                "weforge",
                &[
                    "weforge-conventions",
                    "weforge-registry-api",
                    "weforge-status-api",
                ][..],
            ),
            (
                "registry",
                "registry",
                &["weforge-conventions", "weforge-registry-api"][..],
            ),
            ("observatory", "observatory", &["weforge-conventions"][..]),
        ] {
            let inherited = dependencies
                .iter()
                .map(|dependency| format!("{dependency}.workspace = true\n"))
                .collect::<Vec<_>>()
                .concat();
            let features = if name == "weforge-conventions" {
                "\n[features]\nbuild = []\n"
            } else {
                ""
            };
            repo.write(
                &format!("crates/{dir}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0-dev\"\nedition = \"2024\"\n\n\
                     [dependencies]\n{inherited}{features}"
                ),
            );
            repo.write(&format!("crates/{dir}/src/lib.rs"), "//! A package.\n");
            let listed = dependencies
                .iter()
                .map(|dependency| format!(" \"{dependency}\",\n"))
                .collect::<Vec<_>>()
                .concat();
            lock.push(format!(
                "[[package]]\nname = \"{name}\"\nversion = \"0.1.0-dev\"\n\
                 dependencies = [\n{listed}]\n"
            ));
        }
        let lock = lock.join("\n");
        repo.write("Cargo.lock", &lock);
        let commit = repo.commit("workspace");
        repo.push_main();
        commit
    }

    #[test]
    fn a_sibling_selecting_a_feature_counts_for_a_program_but_not_a_published_library() {
        let repo = Repo::new();
        let base = versioned_workspace(&repo);
        let packages = packages(&crate::publish::metadata(&repo.work, true).unwrap()).unwrap();
        repo.replace(
            "crates/observatory/Cargo.toml",
            "weforge-conventions.workspace = true",
            "weforge-conventions = { workspace = true, features = [\"build\"] }",
        );
        let changed = |name: &str| {
            let package = packages
                .iter()
                .find(|package| package.name == name)
                .unwrap();
            crate::inputs::changed(&repo.handle(), package, &base, Side::WorkingTree).unwrap()
        };
        assert_eq!(
            changed("registry").as_deref(),
            Some("crates/observatory/Cargo.toml")
        );
        for published in crate::publish::names() {
            assert_eq!(changed(published), None, "{published}");
        }
    }

    /// A member the seed's release build does not reach, as `xtask` and the
    /// test crates are not, selects no feature of a program.
    #[test]
    fn a_member_outside_the_release_build_counts_for_no_program() {
        let repo = Repo::new();
        versioned_workspace(&repo);
        repo.write(
            "crates/tool/Cargo.toml",
            "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             publish = false\n\n[dependencies]\nweforge-conventions.workspace = true\n",
        );
        repo.write("crates/tool/src/lib.rs", "//! A tool.\n");
        let base = repo.commit("tool");
        let packages = packages(&crate::publish::metadata(&repo.work, true).unwrap()).unwrap();
        repo.replace(
            "crates/tool/Cargo.toml",
            "weforge-conventions.workspace = true",
            "weforge-conventions = { workspace = true, features = [\"build\"] }",
        );
        for name in ["registry", "observatory"] {
            let package = packages
                .iter()
                .find(|package| package.name == name)
                .unwrap();
            assert_eq!(
                crate::inputs::changed(&repo.handle(), package, &base, Side::WorkingTree).unwrap(),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn a_local_path_patch_or_replacement_is_refused() {
        let local = |manifest: &str| local_patch(&toml::from_str(manifest).unwrap());
        assert_eq!(
            local("[patch.crates-io]\nserde = { git = \"https://example.invalid/serde\" }\n"),
            None
        );
        assert_eq!(local("[workspace]\nmembers = []\n"), None);
        for (manifest, entry) in [
            (
                "[patch.crates-io]\nserde = { path = \"vendor/serde\" }\n",
                "[patch.crates-io.serde]",
            ),
            (
                "[patch.crates-io.serde]\ngit = \"https://example.invalid/serde\"\n\n\
                 [patch.\"https://example.invalid/rand\".rand]\npath = \"../rand\"\n",
                "[patch.\"https://example.invalid/rand\".rand]",
            ),
            (
                "[replace]\n\"serde:1.0.0\" = { path = \"vendor/serde\" }\n",
                "[replace.\"serde:1.0.0\"]",
            ),
        ] {
            assert_eq!(local(manifest).as_deref(), Some(entry), "{manifest}");
        }
        let repo = Repo::new();
        repo.workspace();
        repo.replace(
            "Cargo.toml",
            "[profile.dev]",
            "[patch.crates-io]\nserde = { path = \"vendor/serde\" }\n\n[profile.dev]",
        );
        let metadata = serde_json::json!({ "workspace_root": repo.work, "packages": [] });
        assert_eq!(
            packages(&metadata).unwrap_err(),
            "the root Cargo.toml's [patch.crates-io.serde] redirects a dependency to a local \
             path, and check-versions does not support local-path patches: the patched \
             sources are no package's input, and a path package has no checksum in Cargo.lock"
        );
    }

    /// Every path a stamping build script declares is one of its package's
    /// inputs, or the root manifest or lockfile, which are inputs too.
    #[test]
    fn every_path_a_build_script_declares_is_an_input() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for package in packages(&workspace_metadata()).unwrap() {
            let Ok(script) = std::fs::read_to_string(root.join(&package.dir).join("build.rs"))
            else {
                continue;
            };
            let Some((_, after)) = script.split_once("conventions::build::stamp(&[") else {
                continue;
            };
            let (list, _) = after.split_once("])").unwrap();
            for listed in list.split('"').skip(1).step_by(2) {
                let path = normalize(&Path::new(&package.dir).join(listed));
                let path = path.to_string_lossy();
                assert!(
                    package.inputs.iter().any(|input| *input == path)
                        || path == "Cargo.toml"
                        || path == "Cargo.lock",
                    "{}'s build script declares {path}, which is not an input",
                    package.name
                );
            }
        }
    }

    /// Files a program's sources include from outside its package, each
    /// inside `#[cfg(test)]`, so none can change the program.
    const INCLUDED_IN_TESTS: [(&str, &str); 3] = [
        (
            "crates/registry/src/main.rs",
            "../../../examples/systemd/weforge-seed-worker.service",
        ),
        (
            "crates/registry/src/main.rs",
            "../../../examples/systemd/weforge-seed-registry.service",
        ),
        (
            "crates/registry/src/main.rs",
            "../../../examples/systemd/weforge-seed-observatory@.service",
        ),
    ];

    #[test]
    fn no_program_source_includes_a_file_outside_its_package() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut directories: Vec<String> = packages(&workspace_metadata())
            .unwrap()
            .into_iter()
            .flat_map(|package| package.inputs)
            .collect();
        directories.sort_unstable();
        directories.dedup();
        for directory in directories {
            let mut pending = vec![
                root.join(&directory).join("src"),
                root.join(&directory).join("build.rs"),
            ];
            while let Some(path) = pending.pop() {
                if path.is_dir() {
                    for entry in std::fs::read_dir(&path).unwrap() {
                        pending.push(entry.unwrap().path());
                    }
                    continue;
                }
                if path.extension().is_none_or(|extension| extension != "rs") {
                    continue;
                }
                let Ok(source) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let file = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                for marker in ["include_str!(\"", "include_bytes!(\"", "#[path = \""] {
                    for (at, _) in source.match_indices(marker) {
                        let literal = source[at + marker.len()..].split('"').next().unwrap();
                        let target = normalize(&Path::new(&file).parent().unwrap().join(literal));
                        let inside = target.starts_with(&directory);
                        assert!(
                            inside || INCLUDED_IN_TESTS.contains(&(file.as_str(), literal)),
                            "{file} includes {literal}, outside {directory}: make it an input or \
                             move it into the package"
                        );
                    }
                }
            }
        }
    }

    /// `path` without `.` and `..` components, lexically.
    fn normalize(path: &Path) -> PathBuf {
        let mut normal = PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    normal.pop();
                }
                Component::CurDir => {}
                other => normal.push(other),
            }
        }
        normal
    }
}
