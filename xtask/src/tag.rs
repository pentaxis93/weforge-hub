//! `cargo xtask tag`: tags each versioned package's released version at the
//! qualified commit, which must be checked out, after the checks
//! `check-versions` makes. It creates every tag or none, never moves or
//! recreates one, and pushes nothing: it prints the push.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::process::ExitCode;

use crate::check_versions::{released_defects, version_at, workspace};
use crate::git::Git;
use crate::inputs::{Package, Side};
use crate::tags;

const USAGE: &str = "usage: cargo xtask tag [--commit COMMIT] [--main REF]";

/// What a run did: the tags it created, and every release tag at the
/// commit that the remote does not have yet, created now or before.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    created: Vec<String>,
    unpublished: Vec<String>,
}

pub(crate) fn tag(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let result = parse(arguments).and_then(|(commit, main)| {
        let (root, packages) = workspace()?;
        Ok((Git::new(&root), packages, commit, main))
    });
    let (git, packages, commit, main) = match result {
        Ok(parts) => parts,
        Err(error) => {
            eprintln!("tag refused: {error}");
            return ExitCode::FAILURE;
        }
    };
    let remote = tags::remote_of(&main).unwrap_or("rad");
    match run_tag(&git, &packages, commit.as_deref(), &main) {
        Ok(outcome) => {
            for name in &outcome.created {
                eprintln!("created {name}");
            }
            if outcome.unpublished.is_empty() {
                eprintln!("nothing to push: {remote} has every release tag at this commit");
            } else {
                println!("git push {remote} {}", outcome.unpublished.join(" "));
            }
            ExitCode::SUCCESS
        }
        Err(refusals) => {
            for refusal in refusals {
                eprintln!("tag refused: {refusal}");
            }
            eprintln!("no tag was created");
            ExitCode::FAILURE
        }
    }
}

/// `--commit COMMIT` and `--main REF`, each at most once.
fn parse(arguments: impl Iterator<Item = OsString>) -> Result<(Option<String>, String), String> {
    let mut commit = None;
    let mut main = None;
    let mut arguments = arguments.map(|argument| argument.to_string_lossy().into_owned());
    while let Some(argument) = arguments.next() {
        let slot = match argument.as_str() {
            "--commit" if commit.is_none() => &mut commit,
            "--main" if main.is_none() => &mut main,
            _ => return Err(format!("unexpected argument {argument}; {USAGE}")),
        };
        *slot = Some(
            arguments
                .next()
                .ok_or_else(|| format!("{argument} needs a value; {USAGE}"))?,
        );
    }
    Ok((commit, main.unwrap_or_else(|| "rad/main".to_owned())))
}

/// Tag `commit`, or `main`'s head, which must be checked out, for every
/// package whose version there is a released form without a tag.
fn run_tag(
    git: &Git,
    packages: &[Package],
    commit: Option<&str>,
    main: &str,
) -> Result<Outcome, Vec<String>> {
    let refuse = |reason: String| vec![reason];
    let dirty = git
        .text(&["status", "--porcelain", "--untracked-files=no"])
        .map_err(refuse)?;
    if !dirty.is_empty() {
        return Err(refuse(
            "the working tree has uncommitted changes to tracked files; commit or discard them"
                .to_owned(),
        ));
    }
    let remote = tags::remote_of(main)
        .ok_or_else(|| refuse(format!("{main} is not a remote's branch, such as rad/main")))?;
    tags::fetch(git, remote, remote).map_err(refuse)?;
    let commit = git
        .text(&[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", commit.unwrap_or(main)),
        ])
        .map_err(refuse)?;
    if !git
        .test(&["merge-base", "--is-ancestor", &commit, main])
        .map_err(refuse)?
    {
        return Err(refuse(format!(
            "{commit} is not on {main}; tag only a commit main has, after the merge"
        )));
    }
    let head = git.text(&["rev-parse", "HEAD"]).map_err(refuse)?;
    if head != commit {
        return Err(refuse(format!(
            "the checkout is at {head}, not {commit}; the packages' inputs are read from the \
             checkout, so check out {commit} first (git checkout --detach {commit})"
        )));
    }
    let mut refusals = Vec::new();
    let mut create = Vec::new();
    let mut intended = Vec::new();
    for package in packages {
        let (tags, version) = match (
            tags::package_tags(git, Some(remote), &package.name),
            version_at(git, &commit, package),
        ) {
            (Ok(tags), Ok(Some(version))) => (tags, version),
            (Err(error), _) | (_, Err(error)) => {
                refusals.push(error);
                continue;
            }
            (_, Ok(None)) => {
                refusals.push(format!(
                    "{}/Cargo.toml at {commit} has no version in the grammar",
                    package.dir
                ));
                continue;
            }
        };
        if !version.is_released() {
            continue;
        }
        let name = tags::tag_name(&package.name, version);
        if let Some(existing) = tags.iter().find(|tag| tag.version == version) {
            match released_defects(git, package, existing, Side::Commit(&commit)) {
                Ok(None) => intended.push(name),
                Ok(Some(defect)) | Err(defect) => refusals.push(defect),
            }
            continue;
        }
        if let Some(defect) = tags::order_defect(&package.name, version, &tags) {
            refusals.push(defect);
        } else {
            create.push((name.clone(), format!("{} {version}", package.name)));
            intended.push(name);
        }
    }
    if !refusals.is_empty() {
        return Err(refusals);
    }
    create_all(git, &commit, &create).map_err(refuse)?;
    let mut unpublished = Vec::new();
    for name in intended {
        let fetched = format!("refs/remotes/{remote}/tags/{name}");
        if !git
            .test(&["rev-parse", "--verify", "--quiet", &fetched])
            .map_err(refuse)?
        {
            unpublished.push(name);
        }
    }
    Ok(Outcome {
        created: create.into_iter().map(|(name, _)| name).collect(),
        unpublished,
    })
}

/// Create the annotated tags `tags`, each a name and message, on `commit`,
/// all or none: the tag objects first, which nothing refers to until the
/// refs exist, then every ref in one transaction.
fn create_all(git: &Git, commit: &str, tags: &[(String, String)]) -> Result<(), String> {
    if tags.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = tags.iter().map(|(name, _)| name.as_str()).collect();
    let failed = |error: String| format!("cannot create {}: {error}", names.join(", "));
    let tagger = git.text(&["var", "GIT_COMMITTER_IDENT"]).map_err(failed)?;
    let mut transaction = String::new();
    for (name, message) in tags {
        let object =
            format!("object {commit}\ntype commit\ntag {name}\ntagger {tagger}\n\n{message}\n");
        let id = git
            .text_with_input(&["mktag"], object.as_bytes())
            .map_err(failed)?;
        let _ = writeln!(transaction, "create refs/tags/{name} {id}");
    }
    git.text_with_input(&["update-ref", "--stdin"], transaction.as_bytes())
        .map_err(failed)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{parse, run_tag};
    use crate::inputs::Package;
    use crate::testing::Repo;

    fn packages() -> Vec<Package> {
        vec![
            Package {
                name: "app".to_owned(),
                dir: "crates/app".to_owned(),
                inputs: vec!["crates/app".to_owned(), "crates/lib".to_owned()],
                siblings: Vec::new(),
            },
            Package {
                name: "other".to_owned(),
                dir: "crates/other".to_owned(),
                inputs: vec!["crates/other".to_owned()],
                siblings: Vec::new(),
            },
        ]
    }

    fn tag(repo: &Repo, commit: Option<&str>) -> Result<super::Outcome, Vec<String>> {
        run_tag(&repo.handle(), &packages(), commit, "rad/main")
    }

    /// The tags a run created, which must succeed.
    fn created(repo: &Repo, commit: Option<&str>) -> Vec<String> {
        tag(repo, commit).unwrap().created
    }

    /// The commit a tag resolves to, and its message.
    fn tagged(repo: &Repo, name: &str) -> (String, String) {
        (
            repo.git(&["rev-parse", &format!("{name}^{{commit}}")]),
            repo.git(&["tag", "--list", "--format=%(contents:subject)", name]),
        )
    }

    /// A workspace whose `app` is released at 0.1.0 and merged.
    fn released() -> (Repo, String) {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        (repo, release)
    }

    #[test]
    fn arguments_are_a_commit_and_a_main_line_once_each() {
        let parsed = |arguments: &[&str]| parse(arguments.iter().map(Into::into));
        assert_eq!(parsed(&[]).unwrap(), (None, "rad/main".to_owned()));
        assert_eq!(
            parsed(&["--commit", "abc", "--main", "o/main"]).unwrap(),
            (Some("abc".to_owned()), "o/main".to_owned())
        );
        assert!(parsed(&["--commit"]).is_err());
        assert!(parsed(&["--commit", "a", "--commit", "b"]).is_err());
    }

    #[test]
    fn main_s_head_is_tagged_by_default_with_an_annotated_tag_to_push() {
        let (repo, release) = released();
        let outcome = tag(&repo, None).unwrap();
        assert_eq!(outcome.created, ["app-0.1.0"]);
        assert_eq!(outcome.unpublished, ["app-0.1.0"]);
        assert_eq!(
            tagged(&repo, "app-0.1.0"),
            (release, "app 0.1.0".to_owned())
        );
        assert_eq!(repo.git(&["cat-file", "-t", "app-0.1.0"]), "tag");
    }

    #[test]
    fn the_qualified_commit_is_tagged_when_it_is_checked_out() {
        let (repo, release) = released();
        repo.write("README.md", "Later.\n");
        let later = repo.commit("later");
        repo.push_main();
        assert_eq!(
            tag(&repo, Some(&release)).unwrap_err(),
            [format!(
                "the checkout is at {later}, not {release}; the packages' inputs are read from \
                 the checkout, so check out {release} first (git checkout --detach {release})"
            )]
        );
        repo.git(&["checkout", "--quiet", "--detach", &release]);
        assert_eq!(created(&repo, Some(&release)), ["app-0.1.0"]);
        assert_eq!(tagged(&repo, "app-0.1.0").0, release);
    }

    /// The checkout dropped a dependency the tagged commit still builds
    /// from; the commit is checked with its own graph, never the checkout's.
    #[test]
    fn a_commit_is_checked_against_its_own_dependency_graph() {
        let (repo, _) = released();
        assert_eq!(created(&repo, None), ["app-0.1.0"]);
        repo.write("crates/lib/src/lib.rs", "//! Changed.\n");
        let changed_library = repo.commit("change lib, keep app 0.1.0");
        repo.replace("crates/app/Cargo.toml", "lib.workspace = true\n", "");
        repo.commit("drop lib from app");
        repo.push_main();
        let refusals = tag(&repo, Some(&changed_library)).unwrap_err();
        assert!(
            refusals[0].starts_with("the checkout is at"),
            "{refusals:?}"
        );
        repo.git(&["checkout", "--quiet", "--detach", &changed_library]);
        assert_eq!(
            tag(&repo, Some(&changed_library)).unwrap_err(),
            [
                "app changed since app-0.1.0 (crates/lib/src/lib.rs); set its version to \
              0.1.1-dev, or 0.2.0-dev if the change breaks its contract"
            ]
        );
    }

    #[test]
    fn a_release_tagged_earlier_stays_where_it_is() {
        let (repo, first) = released();
        assert_eq!(created(&repo, None), ["app-0.1.0"]);
        repo.set_version("crates/other", "0.1.0");
        let second = repo.commit("release other 0.1.0");
        repo.push_main();
        let outcome = tag(&repo, None).unwrap();
        assert_eq!(outcome.created, ["other-0.1.0"]);
        assert_eq!(outcome.unpublished, ["app-0.1.0", "other-0.1.0"]);
        assert_eq!(tagged(&repo, "app-0.1.0").0, first);
        assert_eq!(tagged(&repo, "other-0.1.0").0, second);
    }

    #[test]
    fn a_rerun_creates_nothing_and_names_the_push_until_it_is_made() {
        let (repo, _) = released();
        assert_eq!(created(&repo, None), ["app-0.1.0"]);
        assert_eq!(
            tag(&repo, None).unwrap(),
            super::Outcome {
                created: vec![],
                unpublished: vec!["app-0.1.0".to_owned()],
            }
        );
        repo.push_tag("app-0.1.0");
        assert_eq!(tag(&repo, None).unwrap(), super::Outcome::default());
    }

    #[test]
    fn a_failed_creation_leaves_no_tag_and_a_rerun_creates_them_all() {
        let (repo, _) = released();
        repo.set_version("crates/other", "0.1.0");
        repo.commit("release other 0.1.0 beside app");
        repo.push_main();
        let lock = repo.work.join(".git/refs/tags/other-0.1.0.lock");
        std::fs::write(&lock, "").unwrap();
        let refusals = tag(&repo, None).unwrap_err();
        assert!(
            refusals[0].starts_with("cannot create app-0.1.0, other-0.1.0"),
            "{refusals:?}"
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
        std::fs::remove_file(&lock).unwrap();
        let outcome = tag(&repo, None).unwrap();
        assert_eq!(outcome.created, ["app-0.1.0", "other-0.1.0"]);
        assert_eq!(outcome.unpublished, ["app-0.1.0", "other-0.1.0"]);
    }

    #[test]
    fn a_tag_only_the_remote_has_is_kept() {
        let (repo, release) = released();
        assert_eq!(created(&repo, None), ["app-0.1.0"]);
        repo.push_tag("app-0.1.0");
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        assert_eq!(tag(&repo, None).unwrap(), super::Outcome::default());
        assert!(repo.git(&["tag", "--list", "app-0.1.0"]).is_empty());
        assert_eq!(
            repo.git(&["rev-parse", "refs/remotes/rad/tags/app-0.1.0^{commit}"]),
            release
        );
    }

    #[test]
    fn a_commit_not_on_main_is_refused() {
        let (repo, _) = released();
        repo.write("README.md", "Unmerged.\n");
        let unmerged = repo.commit("unmerged");
        assert_eq!(
            tag(&repo, Some(&unmerged)).unwrap_err(),
            [format!(
                "{unmerged} is not on rad/main; tag only a commit main has, after the merge"
            )]
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
    }

    #[test]
    fn a_dirty_tree_is_refused() {
        let (repo, _) = released();
        repo.write("crates/app/src/lib.rs", "//! Uncommitted.\n");
        assert_eq!(
            tag(&repo, None).unwrap_err(),
            ["the working tree has uncommitted changes to tracked files; commit or discard them"]
        );
    }

    #[test]
    fn unreadable_remote_tags_are_refused() {
        let (repo, _) = released();
        std::fs::remove_dir_all(&repo.remote).unwrap();
        let refusals = tag(&repo, None).unwrap_err();
        assert_eq!(refusals.len(), 1);
        assert!(
            refusals[0].starts_with("cannot read the tags of rad:"),
            "{refusals:?}"
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
    }

    #[test]
    fn a_local_and_a_remote_tag_that_disagree_are_refused() {
        let (repo, release) = released();
        assert_eq!(created(&repo, None), ["app-0.1.0"]);
        repo.push_tag("app-0.1.0");
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &format!("{release}~1"));
        let refusals = tag(&repo, None).unwrap_err();
        assert!(refusals[0].contains("one of them is wrong"), "{refusals:?}");
    }

    #[test]
    fn a_transition_check_versions_would_refuse_is_refused() {
        let (repo, release) = released();
        repo.tag("app-0.2.0", &release);
        repo.set_version("crates/app", "0.1.5");
        repo.commit("backwards");
        repo.push_main();
        assert_eq!(
            tag(&repo, None).unwrap_err(),
            ["app 0.1.5 is not above app-0.2.0, already released"]
        );
    }

    #[test]
    fn a_changed_package_keeping_a_tagged_version_is_refused() {
        let (repo, _) = released();
        assert_eq!(created(&repo, None), ["app-0.1.0"]);
        repo.write("crates/app/src/lib.rs", "//! Changed.\n");
        repo.commit("change app without a raise");
        repo.push_main();
        let refusals = tag(&repo, None).unwrap_err();
        assert!(
            refusals[0].starts_with("app changed since app-0.1.0"),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_local_lightweight_tag_is_refused_even_when_the_remote_tag_is_annotated() {
        let (repo, release) = released();
        repo.tag("app-0.1.0", &release);
        repo.push_tag("app-0.1.0");
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.lightweight_tag("app-0.1.0", &release);
        let refusals = tag(&repo, None).unwrap_err();
        assert!(refusals[0].contains("one of them is wrong"), "{refusals:?}");
    }
}
