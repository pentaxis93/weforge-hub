//! `cargo xtask tag`: tags the repository's released version at the
//! release commit, which must be checked out, after the checks
//! `check-versions` makes. It creates the one missing tag, never moves or
//! recreates one, and pushes nothing: it prints the push.

use std::ffi::OsString;
use std::process::{Command, ExitCode};
use std::time::Duration;

use crate::check_versions::{
    INSTALL_SCRIPT, Side, released_defects, signers_at, version_at, workspace,
};
use crate::git::Git;
use crate::tags;
use crate::versions::Version;

const USAGE: &str = "usage: cargo xtask tag [--commit COMMIT] [--main REF]";

/// What a run did: the tag it created, and the release tag at the commit
/// when the remote does not have it yet, created now or before.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    created: Option<String>,
    unpublished: Option<String>,
}

pub(crate) fn tag(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let result =
        parse(arguments).and_then(|(commit, main)| Ok((Git::new(&workspace()?), commit, main)));
    let (git, commit, main) = match result {
        Ok(parts) => parts,
        Err(error) => {
            eprintln!("tag refused: {error}");
            return ExitCode::FAILURE;
        }
    };
    let remote = tags::remote_of(&main).unwrap_or("rad");
    let signer = match radicle_key() {
        Ok(signer) => signer,
        Err(error) => {
            eprintln!("tag refused: cannot read the Radicle key: {error}");
            eprintln!("no tag was created");
            return ExitCode::FAILURE;
        }
    };
    match run_tag(&git, commit.as_deref(), &main, &signer) {
        Ok(outcome) => {
            if let Some(name) = &outcome.created {
                eprintln!("created {name}");
            }
            if let Some(name) = &outcome.unpublished {
                println!("git push {remote} {name}");
            } else {
                // A run succeeds only with the tagged commit checked out.
                let name = version_at(&git, "HEAD").ok().flatten().map_or_else(
                    || "the release tag at this commit".to_owned(),
                    tags::tag_name,
                );
                eprintln!("nothing to push: {remote} has {name}");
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

/// The public key line, key type and key, that `rad self --ssh-key` prints:
/// the key Radicle signs with, which Git must sign with too.
fn radicle_key() -> Result<String, String> {
    let output = crate::command_output(
        Command::new("rad").args(["self", "--ssh-key"]),
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        return Err(format!(
            "rad self --ssh-key failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let fields: Vec<&str> = stdout.split_whitespace().take(2).collect();
    if let [kind, key] = fields[..] {
        Ok(format!("{kind} {key}"))
    } else {
        Err("rad self --ssh-key printed no public key".to_owned())
    }
}

/// Why a tag made now would not verify: Git does not sign with the
/// Radicle key `signer`, or `allowed`, the allowed signers block, does not
/// list it. `None` when `git tag --sign` makes a tag `check-versions`
/// accepts.
fn signing_defect(git: &Git, signer: &str, allowed: &str) -> Result<Option<String>, String> {
    let format = git.config("gpg.format")?;
    if format.as_deref() != Some("ssh") {
        return Ok(Some(format!(
            "git's gpg.format is {}, not ssh; run git config gpg.format ssh",
            format.as_deref().unwrap_or("unset")
        )));
    }
    let wanted = format!("key::{signer}");
    let key = git.config("user.signingKey")?;
    if key.as_deref() != Some(wanted.as_str()) {
        return Ok(Some(format!(
            "git's user.signingKey is {}, not {wanted}, the Radicle key rad self --ssh-key \
             prints; run git config user.signingKey '{wanted}'",
            key.as_deref().unwrap_or("unset")
        )));
    }
    let listed = allowed.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().skip(1).take(2).collect();
        fields.join(" ") == signer
    });
    Ok((!listed).then(|| {
        format!(
            "the Radicle key {signer} is not between the allowed signers lines of \
             {INSTALL_SCRIPT}; a tag it signs fails check-versions, so add the key there first"
        )
    }))
}

/// Tag `commit`, or `main`'s head, which must be checked out, when its
/// version is a released form without a tag. `signer` is the Radicle key
/// the tag is signed with.
fn run_tag(
    git: &Git,
    commit: Option<&str>,
    main: &str,
    signer: &str,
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
    let given = commit.unwrap_or(main);
    let commit = git
        .text(&["rev-parse", "--verify", &format!("{given}^{{commit}}")])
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
            "the checkout is at {head}, not {commit}; check out {commit} first \
             (git checkout --detach {commit})"
        )));
    }
    let allowed = signers_at(git, Side::Commit(&commit)).map_err(refuse)?;
    let tags = tags::release_tags(git, Some(remote)).map_err(refuse)?;
    let version = version_at(git, &commit).map_err(refuse)?.ok_or_else(|| {
        refuse(format!(
            "Cargo.toml at {commit} has no version in the grammar"
        ))
    })?;
    if !version.is_released() {
        return Err(refuse(format!(
            "{given} carries {version}, which is not a released form; nothing to tag"
        )));
    }
    let name = tags::tag_name(version);
    let created = if let Some(existing) = tags.iter().find(|tag| tag.version == version) {
        if let Some(defect) =
            released_defects(git, existing, Side::Commit(&commit), &allowed).map_err(refuse)?
        {
            return Err(refuse(defect));
        }
        None
    } else {
        if let Some(defect) = tags::order_defect(version, &tags) {
            return Err(refuse(defect));
        }
        // Checked only when there is a tag to sign, so a run with nothing
        // to do says so whatever Git's signing configuration.
        if let Some(defect) = signing_defect(git, signer, &allowed).map_err(refuse)? {
            return Err(refuse(defect));
        }
        create(git, version, &commit).map_err(refuse)?;
        Some(name.clone())
    };
    let fetched = format!("refs/remotes/{remote}/tags/{name}");
    let published = git
        .test(&["rev-parse", "--verify", "--quiet", &fetched])
        .map_err(refuse)?;
    Ok(Outcome {
        created,
        unpublished: (!published).then_some(name),
    })
}

/// Create the annotated, signed release tag of `version` on `commit`.
fn create(git: &Git, version: Version, commit: &str) -> Result<(), String> {
    let name = tags::tag_name(version);
    git.text(&[
        "tag",
        "--annotate",
        "--sign",
        "--message",
        &format!("Release {version}"),
        &name,
        commit,
    ])
    .map(|_| ())
    .map_err(|error| format!("cannot create {name}: {error}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Outcome, parse, run_tag};
    use crate::testing::Repo;

    /// The tag of the release [`released`] makes.
    const TAG: &str = "releases/0.1.0";

    fn tag(repo: &Repo, commit: Option<&str>, signer: &str) -> Result<Outcome, Vec<String>> {
        run_tag(&repo.handle(), commit, "rad/main", signer)
    }

    /// The tag a run created, which must succeed.
    fn created(repo: &Repo, commit: Option<&str>, signer: &str) -> Option<String> {
        tag(repo, commit, signer).unwrap().created
    }

    /// The commit a tag resolves to, and its message.
    fn tagged(repo: &Repo, name: &str) -> (String, String) {
        (
            repo.git(&["rev-parse", &format!("{name}^{{commit}}")]),
            repo.git(&["tag", "--list", "--format=%(contents:subject)", name]),
        )
    }

    /// A workspace released at 0.1.0 and merged.
    fn released() -> (Repo, String) {
        let repo = Repo::new();
        repo.workspace();
        repo.set_version("0.1.0");
        let release = repo.commit("release 0.1.0");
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
    fn the_signing_configuration_is_checked_before_anything_is_tagged() {
        let (mut repo, _) = released();
        let signer = repo.public_key();
        // user.signingKey is a path, not key::<rad key>.
        let refusals = run_tag(&repo.handle(), None, "rad/main", &signer).unwrap_err();
        assert!(
            refusals[0].starts_with("git's user.signingKey is "),
            "{refusals:?}"
        );
        assert!(
            refusals[0].ends_with(&format!(
                ", not key::{signer}, the Radicle key rad self --ssh-key prints; \
                 run git config user.signingKey 'key::{signer}'"
            )),
            "{refusals:?}"
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
        let signer = repo.agent();
        repo.git(&["config", "gpg.format", "openpgp"]);
        assert_eq!(
            run_tag(&repo.handle(), None, "rad/main", &signer).unwrap_err(),
            ["git's gpg.format is openpgp, not ssh; run git config gpg.format ssh"]
        );
        repo.git(&["config", "gpg.format", "ssh"]);
        let stranger = repo.stranger_key();
        assert_eq!(
            run_tag(&repo.handle(), None, "rad/main", &stranger).unwrap_err(),
            [format!(
                "git's user.signingKey is key::{signer}, not key::{stranger}, the Radicle key \
                 rad self --ssh-key prints; run git config user.signingKey 'key::{stranger}'"
            )]
        );
    }

    #[test]
    fn a_radicle_key_outside_the_allowed_signers_is_refused() {
        let (mut repo, _) = released();
        let signer = repo.agent();
        repo.write(
            "release/install.sh",
            "# BEGIN allowed signers\n# END allowed signers\n",
        );
        repo.commit("drop the signers");
        repo.push_main();
        assert_eq!(
            run_tag(&repo.handle(), None, "rad/main", &signer).unwrap_err(),
            [format!(
                "the Radicle key {signer} is not between the allowed signers lines of \
                 release/install.sh; a tag it signs fails check-versions, so add the key there first"
            )]
        );
    }

    #[test]
    fn the_tag_is_signed_by_the_radicle_key() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        let outcome = run_tag(&repo.handle(), None, "rad/main", &signer).unwrap();
        assert_eq!(outcome.created.as_deref(), Some("releases/0.1.0"));
        assert_eq!(
            tagged(&repo, "releases/0.1.0"),
            (release, "Release 0.1.0".to_owned())
        );
        assert!(
            repo.git(&[
                "for-each-ref",
                "--format=%(contents:signature)",
                "refs/tags/releases/0.1.0"
            ])
            .starts_with("-----BEGIN SSH SIGNATURE-----")
        );
        assert_eq!(
            crate::check_versions::defects(&repo.handle(), "rad/main").unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn main_s_head_is_tagged_by_default_with_an_annotated_tag_to_push() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        let outcome = tag(&repo, None, &signer).unwrap();
        assert_eq!(outcome.created, Some(TAG.to_owned()));
        assert_eq!(outcome.unpublished, Some(TAG.to_owned()));
        assert_eq!(
            tagged(&repo, "releases/0.1.0"),
            (release, "Release 0.1.0".to_owned())
        );
        assert_eq!(repo.git(&["cat-file", "-t", "releases/0.1.0"]), "tag");
    }

    #[test]
    fn the_release_commit_is_tagged_when_it_is_checked_out() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        repo.write("README.md", "Later.\n");
        let later = repo.commit("later");
        repo.push_main();
        assert_eq!(
            tag(&repo, Some(&release), &signer).unwrap_err(),
            [format!(
                "the checkout is at {later}, not {release}; check out {release} first \
                 (git checkout --detach {release})"
            )]
        );
        repo.git(&["checkout", "--quiet", "--detach", &release]);
        assert_eq!(
            created(&repo, Some(&release), &signer),
            Some(TAG.to_owned())
        );
        assert_eq!(tagged(&repo, "releases/0.1.0").0, release);
    }

    #[test]
    fn an_unreleased_version_is_refused() {
        let mut repo = Repo::new();
        let signer = repo.agent();
        repo.workspace();
        assert_eq!(
            tag(&repo, None, &signer).unwrap_err(),
            ["rad/main carries 0.1.0-dev, which is not a released form; nothing to tag"]
        );
        let stranger = repo.stranger_key();
        assert_eq!(
            tag(&repo, None, &stranger).unwrap_err(),
            ["rad/main carries 0.1.0-dev, which is not a released form; nothing to tag"]
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
    }

    #[test]
    fn a_rerun_creates_nothing_and_names_the_push_until_it_is_made() {
        let (mut repo, _) = released();
        let signer = repo.agent();
        assert_eq!(created(&repo, None, &signer), Some(TAG.to_owned()));
        assert_eq!(
            tag(&repo, None, &signer).unwrap(),
            Outcome {
                created: None,
                unpublished: Some(TAG.to_owned()),
            }
        );
        repo.push_tag("releases/0.1.0");
        assert_eq!(tag(&repo, None, &signer).unwrap(), Outcome::default());
        // With nothing to sign, Git's signing configuration is not consulted.
        let stranger = repo.stranger_key();
        assert_eq!(tag(&repo, None, &stranger).unwrap(), Outcome::default());
    }

    #[test]
    fn a_tag_only_the_remote_has_is_kept() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        assert_eq!(created(&repo, None, &signer), Some(TAG.to_owned()));
        repo.push_tag("releases/0.1.0");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        assert_eq!(tag(&repo, None, &signer).unwrap(), Outcome::default());
        assert!(repo.git(&["tag", "--list", "releases/0.1.0"]).is_empty());
        assert_eq!(
            repo.git(&["rev-parse", "refs/remotes/rad/tags/releases/0.1.0^{commit}"]),
            release
        );
    }

    #[test]
    fn a_release_commit_without_the_signers_block_is_refused() {
        let mut repo = Repo::new();
        let signer = repo.agent();
        repo.workspace();
        repo.set_version("0.1.0");
        repo.write("release/install.sh", "#!/bin/sh\n");
        repo.commit("release 0.1.0 without signers");
        repo.push_main();
        assert_eq!(
            tag(&repo, None, &signer).unwrap_err(),
            [
                "release/install.sh has no block between `# BEGIN allowed signers` and \
                 `# END allowed signers`, which names the keys that sign releases"
            ]
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
    }

    #[test]
    fn a_commit_not_on_main_is_refused() {
        let (mut repo, _) = released();
        let signer = repo.agent();
        repo.write("README.md", "Unmerged.\n");
        let unmerged = repo.commit("unmerged");
        assert_eq!(
            tag(&repo, Some(&unmerged), &signer).unwrap_err(),
            [format!(
                "{unmerged} is not on rad/main; tag only a commit main has, after the merge"
            )]
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
    }

    #[test]
    fn a_dirty_tree_is_refused() {
        let (mut repo, _) = released();
        let signer = repo.agent();
        repo.write("crates/app/src/lib.rs", "//! Uncommitted.\n");
        assert_eq!(
            tag(&repo, None, &signer).unwrap_err(),
            ["the working tree has uncommitted changes to tracked files; commit or discard them"]
        );
    }

    #[test]
    fn unreadable_remote_tags_are_refused() {
        let (mut repo, _) = released();
        let signer = repo.agent();
        std::fs::remove_dir_all(&repo.remote).unwrap();
        let refusals = tag(&repo, None, &signer).unwrap_err();
        assert_eq!(refusals.len(), 1);
        assert!(
            refusals[0].starts_with("cannot read the tags of rad:"),
            "{refusals:?}"
        );
        assert!(repo.git(&["tag", "--list"]).is_empty());
    }

    #[test]
    fn a_local_and_a_remote_tag_that_disagree_are_refused() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        assert_eq!(created(&repo, None, &signer), Some(TAG.to_owned()));
        repo.push_tag("releases/0.1.0");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.tag("releases/0.1.0", &format!("{release}~1"));
        let refusals = tag(&repo, None, &signer).unwrap_err();
        assert!(refusals[0].contains("one of them is wrong"), "{refusals:?}");
    }

    #[test]
    fn a_transition_check_versions_would_refuse_is_refused() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        repo.tag("releases/0.2.0", &release);
        repo.set_version("0.1.5");
        repo.commit("backwards");
        repo.push_main();
        assert_eq!(
            tag(&repo, None, &signer).unwrap_err(),
            ["0.1.5 is not above releases/0.2.0, already released"]
        );
    }

    #[test]
    fn a_later_commit_keeping_a_tagged_version_is_refused() {
        let (mut repo, _) = released();
        let signer = repo.agent();
        assert_eq!(created(&repo, None, &signer), Some(TAG.to_owned()));
        repo.write("README.md", "Later.\n");
        repo.commit("change the repository without a raise");
        repo.push_main();
        let refusals = tag(&repo, None, &signer).unwrap_err();
        assert!(
            refusals[0].starts_with("the repository changed since releases/0.1.0"),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_local_lightweight_tag_is_refused_even_when_the_remote_tag_is_annotated() {
        let (mut repo, release) = released();
        let signer = repo.agent();
        repo.tag("releases/0.1.0", &release);
        repo.push_tag("releases/0.1.0");
        repo.git(&["tag", "--delete", "releases/0.1.0"]);
        repo.lightweight_tag("releases/0.1.0", &release);
        let refusals = tag(&repo, None, &signer).unwrap_err();
        assert!(refusals[0].contains("one of them is wrong"), "{refusals:?}");
    }
}
