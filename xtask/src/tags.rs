//! A package's release tags, `<package>-<version>`, and the order its
//! versions keep. docs/release.md's Versions section states the rules.

use std::collections::BTreeMap;

use crate::git::Git;
use crate::versions::{Form, Version};

/// A release tag of one package, local or fetched from the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tag {
    pub(crate) name: String,
    pub(crate) version: Version,
    /// Whether it is an annotated tag of a commit.
    pub(crate) annotated: bool,
    /// The commit it resolves to.
    pub(crate) commit: String,
}

/// The tag of `package` at `version`: `registry-0.1.0`.
pub(crate) fn tag_name(package: &str, version: Version) -> String {
    format!("{package}-{version}")
}

/// Fetch the branches and tags of `source`, a remote's name or a URL, into
/// `refs/remotes/<name>/` and `refs/remotes/<name>/tags/`, pruning what it
/// no longer has, whatever a remote's configured refspecs. A source that
/// cannot be read is an error, so a missing tag never reads as permission
/// to create one.
pub(crate) fn fetch(git: &Git, source: &str, name: &str) -> Result<(), String> {
    let output = git.output(&[
        "fetch",
        "--quiet",
        "--prune",
        "--no-tags",
        source,
        &format!("+refs/heads/*:refs/remotes/{name}/*"),
        &format!("+refs/tags/*:refs/remotes/{name}/tags/*"),
    ])?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "cannot read the tags of {source}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The remote whose tags go with a branch of it: `rad` for `rad/main` or
/// `refs/remotes/rad/main`, and `None` for a local branch.
pub(crate) fn remote_of(main: &str) -> Option<&str> {
    let main = match main.strip_prefix("refs/remotes/") {
        Some(rest) => rest,
        None if main.starts_with("refs/") => return None,
        None => main,
    };
    main.split_once('/')
        .map(|(remote, _)| remote)
        .filter(|remote| !remote.is_empty())
}

/// `package`'s release tags, the local ones and, with `remote`, those
/// fetched from it to `refs/remotes/<remote>/tags/`, in version order.
/// A name whose rest is not a released form belongs to another package,
/// such as `weforge-conventions-0.1.0` beside `weforge`, or is no release.
/// A local and a fetched tag of one name must resolve to one commit and be
/// of one kind.
pub(crate) fn package_tags(
    git: &Git,
    remote: Option<&str>,
    package: &str,
) -> Result<Vec<Tag>, String> {
    let local_prefix = "refs/tags/".to_owned();
    let remote_prefix = remote.map(|remote| format!("refs/remotes/{remote}/tags/"));
    let mut arguments = vec![
        "for-each-ref".to_owned(),
        "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)"
            .to_owned(),
        format!("{local_prefix}{package}-*"),
    ];
    if let Some(prefix) = &remote_prefix {
        arguments.push(format!("{prefix}{package}-*"));
    }
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let mut found: BTreeMap<String, (Tag, bool)> = BTreeMap::new();
    for line in git.text(&arguments)?.lines() {
        let fields: Vec<&str> = line.split('\0').collect();
        let [reference, kind, object, peeled_kind, peeled] = fields[..] else {
            return Err(format!("git for-each-ref wrote {line:?}"));
        };
        let (name, fetched) = match reference.strip_prefix(&local_prefix) {
            Some(name) => (name, false),
            None => match remote_prefix
                .as_deref()
                .and_then(|prefix| reference.strip_prefix(prefix))
            {
                Some(name) => (name, true),
                None => continue,
            },
        };
        let version = name
            .strip_prefix(package)
            .and_then(|rest| rest.strip_prefix('-'))
            .and_then(Version::parse)
            .filter(|version| version.is_released());
        let Some(version) = version else {
            continue;
        };
        let tag = Tag {
            name: name.to_owned(),
            version,
            annotated: kind == "tag" && peeled_kind == "commit",
            commit: if kind == "tag" { peeled } else { object }.to_owned(),
        };
        match found.get(name) {
            Some((existing, existing_fetched)) if existing.commit != tag.commit => {
                let (local, fetched_commit) = if *existing_fetched {
                    (&tag.commit, &existing.commit)
                } else {
                    (&existing.commit, &tag.commit)
                };
                return Err(format!(
                    "the local tag {name} resolves to {local} and the one fetched from {} to \
                     {fetched_commit}; one of them is wrong: delete it before releasing",
                    remote.unwrap_or("the remote")
                ));
            }
            Some((existing, existing_fetched)) if existing.annotated != tag.annotated => {
                let kind = |annotated: bool| {
                    if annotated {
                        "annotated"
                    } else {
                        "lightweight"
                    }
                };
                let (local, fetched_kind) = if *existing_fetched {
                    (kind(tag.annotated), kind(existing.annotated))
                } else {
                    (kind(existing.annotated), kind(tag.annotated))
                };
                return Err(format!(
                    "the local tag {name} is {local} and the one fetched from {} is \
                     {fetched_kind}; one of them is wrong: delete it before releasing",
                    remote.unwrap_or("the remote")
                ));
            }
            Some(_) => {}
            None => {
                found.insert(name.to_owned(), (tag, fetched));
            }
        }
    }
    let mut tags: Vec<Tag> = found.into_values().map(|(tag, _)| tag).collect();
    tags.sort_by_key(|tag| tag.version);
    Ok(tags)
}

/// Why `version`, which has no tag, cannot be `package`'s version given
/// its `tags`, or `None` when it can. An unreleased version's base is above
/// every release and at least the highest development release's base. A
/// development release is above every tag and is the next of its base. A
/// release is above every tag.
pub(crate) fn order_defect(package: &str, version: Version, tags: &[Tag]) -> Option<String> {
    let highest = tags.iter().max_by_key(|tag| tag.version);
    let next = || {
        highest.map_or(version, |highest| match highest.version.form {
            Form::Release => Version {
                patch: highest.version.patch + 1,
                form: Form::Unreleased,
                ..highest.version
            },
            _ => Version {
                form: Form::Unreleased,
                ..highest.version
            },
        })
    };
    let not_above = |blocking: &Tag| {
        format!(
            "{package} {version} is not above {}, already released; set its version to {}",
            blocking.name,
            next()
        )
    };
    match version.form {
        Form::Unreleased => tags
            .iter()
            .filter(|tag| match tag.version.form {
                Form::Release => tag.version.base() >= version.base(),
                _ => tag.version.base() > version.base(),
            })
            .max_by_key(|tag| tag.version)
            .map(not_above),
        Form::Development(n) => {
            if let Some(blocking) = highest.filter(|tag| tag.version >= version) {
                return Some(not_above(blocking));
            }
            let last = tags
                .iter()
                .filter_map(|tag| match tag.version.form {
                    Form::Development(m) if tag.version.base() == version.base() => Some(m),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            (n != last + 1).then(|| {
                format!(
                    "{package} {version} is not the next development release of {}: that is {}",
                    version.base(),
                    Version {
                        form: Form::Development(last + 1),
                        ..version
                    }
                )
            })
        }
        Form::Release => highest
            .filter(|tag| tag.version >= version)
            .map(|blocking| {
                format!(
                    "{package} {version} is not above {}, already released",
                    blocking.name
                )
            }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Tag, order_defect, package_tags, remote_of, tag_name};
    use crate::testing::Repo;
    use crate::versions::Version;

    fn tagged(versions: &[&str]) -> Vec<Tag> {
        versions
            .iter()
            .map(|text| {
                let version = Version::parse(text).unwrap();
                Tag {
                    name: tag_name("registry", version),
                    version,
                    annotated: true,
                    commit: "0".repeat(40),
                }
            })
            .collect()
    }

    fn defect(version: &str, tags: &[&str]) -> Option<String> {
        order_defect("registry", Version::parse(version).unwrap(), &tagged(tags))
    }

    #[test]
    fn an_unreleased_base_is_above_every_release_and_at_least_every_development_base() {
        assert_eq!(defect("0.1.0-dev", &[]), None);
        assert_eq!(defect("0.2.0-dev", &["0.2.0-dev.1"]), None);
        assert_eq!(defect("0.2.0-dev", &["0.1.0", "0.2.0-dev.2"]), None);
        assert_eq!(
            defect("0.2.0-dev", &["0.3.0-dev.1"]).unwrap(),
            "registry 0.2.0-dev is not above registry-0.3.0-dev.1, already released; \
             set its version to 0.3.0-dev"
        );
        assert_eq!(
            defect("0.2.0-dev", &["0.2.0-dev.1", "0.2.0"]).unwrap(),
            "registry 0.2.0-dev is not above registry-0.2.0, already released; \
             set its version to 0.2.1-dev"
        );
        assert!(defect("0.1.0-dev", &["0.2.0"]).is_some());
    }

    #[test]
    fn a_development_release_is_above_every_tag_and_numbered_in_turn() {
        assert_eq!(defect("0.1.0-dev.1", &[]), None);
        assert_eq!(defect("0.2.0-dev.1", &["0.1.0"]), None);
        assert_eq!(defect("0.2.0-dev.3", &["0.2.0-dev.1", "0.2.0-dev.2"]), None);
        assert_eq!(
            defect("0.2.0-dev.1", &["0.3.0-dev.1"]).unwrap(),
            "registry 0.2.0-dev.1 is not above registry-0.3.0-dev.1, already released; \
             set its version to 0.3.0-dev"
        );
        assert_eq!(
            defect("0.2.0-dev.3", &["0.2.0-dev.1"]).unwrap(),
            "registry 0.2.0-dev.3 is not the next development release of 0.2.0: \
             that is 0.2.0-dev.2"
        );
        // Repeating an earlier number, or reusing a released base.
        assert!(defect("0.2.0-dev.1", &["0.2.0-dev.1", "0.2.0-dev.2"]).is_some());
        assert!(defect("0.2.0-dev.1", &["0.2.0"]).is_some());
        assert!(defect("0.1.0-dev.2", &[]).is_some());
    }

    #[test]
    fn a_release_is_above_every_tag() {
        assert_eq!(defect("0.2.0", &["0.1.0", "0.2.0-dev.4"]), None);
        assert_eq!(
            defect("0.2.5", &["0.3.0"]).unwrap(),
            "registry 0.2.5 is not above registry-0.3.0, already released"
        );
    }

    #[test]
    fn the_remote_is_the_main_lines_first_component() {
        assert_eq!(remote_of("rad/main"), Some("rad"));
        assert_eq!(remote_of("refs/remotes/rad/main"), Some("rad"));
        assert_eq!(remote_of("main"), None);
        assert_eq!(remote_of("refs/heads/main"), None);
    }

    #[test]
    fn tags_are_read_locally_and_from_the_remote_with_their_kind() {
        let repo = Repo::new();
        let first = repo.workspace();
        let second = repo.commit("second");
        repo.tag("registry-0.1.0", &first);
        repo.push_tag("registry-0.1.0");
        repo.git(&["tag", "--delete", "registry-0.1.0"]);
        repo.lightweight_tag("registry-0.2.0-dev.1", &second);
        // Not a release form, so not a release tag.
        repo.tag("registry-0.3.0-dev", &second);
        let tags = package_tags(&repo.handle(), Some("rad"), "registry").unwrap();
        assert_eq!(
            tags.iter()
                .map(|tag| (tag.name.as_str(), tag.annotated, tag.commit.as_str()))
                .collect::<Vec<_>>(),
            [
                ("registry-0.1.0", true, first.as_str()),
                ("registry-0.2.0-dev.1", false, second.as_str()),
            ]
        );
    }

    #[test]
    fn a_tag_of_another_package_sharing_the_prefix_is_not_this_packages() {
        let repo = Repo::new();
        let commit = repo.workspace();
        repo.tag("weforge-conventions-0.1.0", &commit);
        repo.tag("weforge-registry-api-0.1.0", &commit);
        repo.tag("weforge-0.1.0", &commit);
        let names: Vec<String> = package_tags(&repo.handle(), Some("rad"), "weforge")
            .unwrap()
            .into_iter()
            .map(|tag| tag.name)
            .collect();
        assert_eq!(names, ["weforge-0.1.0"]);
    }

    #[test]
    fn a_local_and_a_remote_tag_of_one_name_on_different_commits_is_an_error() {
        let repo = Repo::new();
        let first = repo.workspace();
        let second = repo.commit("second");
        repo.tag("registry-0.1.0", &first);
        repo.push_tag("registry-0.1.0");
        repo.git(&["tag", "--delete", "registry-0.1.0"]);
        repo.tag("registry-0.1.0", &second);
        let error = package_tags(&repo.handle(), Some("rad"), "registry").unwrap_err();
        assert!(
            error.contains("registry-0.1.0") && error.contains(&first) && error.contains(&second),
            "{error}"
        );
    }

    #[test]
    fn a_local_lightweight_tag_does_not_hide_behind_an_annotated_remote_one() {
        let repo = Repo::new();
        let first = repo.workspace();
        repo.tag("registry-0.1.0", &first);
        repo.push_tag("registry-0.1.0");
        repo.git(&["tag", "--delete", "registry-0.1.0"]);
        repo.lightweight_tag("registry-0.1.0", &first);
        let error = package_tags(&repo.handle(), Some("rad"), "registry").unwrap_err();
        assert!(
            error.contains("registry-0.1.0")
                && error.contains("lightweight")
                && error.contains("annotated")
                && error.contains("one of them is wrong"),
            "{error}"
        );
    }
}
