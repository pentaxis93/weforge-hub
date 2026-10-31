//! What a package is built from, compared between a commit and the working
//! tree, untracked files included, or another commit. Anything that could
//! change the program counts, and a false alarm costs one version raise:
//!
//! - its directory and those of the workspace packages it builds from,
//!   which hold its sources, its build script and every path that script
//!   declares;
//! - the `Cargo.lock` entries it reaches through the lock's own dependency
//!   lists, which record every dependency whatever its target or kind but
//!   no feature, short of a workspace member it does not build from;
//! - for a package built together with others, as the seed's programs are,
//!   the tables in which those others select features: a build of several
//!   packages unifies each shared dependency's features across all of them,
//!   so a feature another member adds changes this package's program and
//!   appears nowhere else. The retained packaging rules model the client
//!   and its libraries, whose manifests carry `publish = true`, as built alone;
//! - the root `Cargo.toml`, except the `[workspace.dependencies]` entries
//!   none of those packages inherit and the member list entries that name
//!   none of their directories; and
//! - `.cargo/` and the toolchain file.
//!
//! Manifests and the lockfile are read as TOML and compared as values, so a
//! comment or a reformatting does not count, and no way of writing an entry
//! can hide it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use crate::git::Git;

/// The repository's paths outside every package that change any build.
const BUILD_FILES: [&str; 3] = [".cargo", "rust-toolchain.toml", "rust-toolchain"];

/// A versioned package: its directory and the directories it builds from,
/// its own first, relative to the repository root.
///
/// `siblings` are the directories of the other workspace packages in the
/// build that ships this package: the members it selects and the workspace
/// packages they build from, which unify their dependencies' features with
/// its own. The retained packaging rules leave it empty for `weforge`
/// and its libraries, whose manifests carry `publish = true`, modeling
/// each as a package built alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Package {
    pub(crate) name: String,
    pub(crate) dir: String,
    pub(crate) inputs: Vec<String>,
    pub(crate) siblings: Vec<String>,
}

/// One side of a comparison: the working tree's tracked files, or a commit.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Side<'a> {
    WorkingTree,
    Commit(&'a str),
}

impl Side<'_> {
    /// How a message names this side.
    fn name(self) -> String {
        match self {
            Side::WorkingTree => "the working tree".to_owned(),
            Side::Commit(commit) => commit.to_owned(),
        }
    }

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

/// The first of `package`'s inputs that differs between `from`, a commit,
/// and `to`, or `None` when none does.
pub(crate) fn changed(
    git: &Git,
    package: &Package,
    from: &str,
    to: Side<'_>,
) -> Result<Option<String>, String> {
    let mut arguments = vec!["diff", "--name-only", "--no-renames", from];
    if let Side::Commit(commit) = to {
        arguments.push(commit);
    }
    arguments.push("--");
    arguments.extend(package.inputs.iter().map(String::as_str));
    arguments.extend(BUILD_FILES);
    if let Some(path) = git.text(&arguments)?.lines().next() {
        return Ok(Some(path.to_owned()));
    }
    // A new file in the working tree is a change before it is committed.
    if matches!(to, Side::WorkingTree) {
        let mut untracked = vec!["ls-files", "--others", "--exclude-standard", "--"];
        untracked.extend(package.inputs.iter().map(String::as_str));
        untracked.extend(BUILD_FILES);
        if let Some(path) = git.text(&untracked)?.lines().next() {
            return Ok(Some(path.to_owned()));
        }
    }
    let parse = |side: Side<'_>, path: &str| -> Result<Option<toml::Table>, String> {
        let Some(bytes) = side.read(git, path)? else {
            return Ok(None);
        };
        toml::from_str(&String::from_utf8_lossy(&bytes))
            .map(Some)
            .map_err(|error| format!("cannot read {path} at {} as TOML: {error}", side.name()))
    };
    let read = |side: Side<'_>, path: &str| -> Result<toml::Table, String> {
        parse(side, path)?.ok_or_else(|| format!("{path} is missing at {}", side.name()))
    };
    // The input directories are unchanged by now, so their manifests are
    // the same on both sides.
    let manifests = package
        .inputs
        .iter()
        .map(|dir| read(to, &format!("{dir}/Cargo.toml")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut members = BTreeSet::new();
    for (dir, manifest) in package.inputs.iter().zip(&manifests) {
        let name = manifest
            .get("package")
            .and_then(|table| table.get("name"))
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{dir}/Cargo.toml names no package"))?;
        members.insert(name.to_owned());
    }
    let before = lock_closure(
        &read(Side::Commit(from), "Cargo.lock")?,
        &package.name,
        &members,
    )?;
    let after = lock_closure(&read(to, "Cargo.lock")?, &package.name, &members)?;
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    if let Some(key) = keys
        .into_iter()
        .find(|key| before.get(*key) != after.get(*key))
    {
        return Ok(Some(if key.is_empty() {
            "Cargo.lock".to_owned()
        } else {
            format!("Cargo.lock ({key})")
        }));
    }
    // A sibling that is not on one side has no feature to select there.
    let mut selected = BTreeSet::new();
    for dir in &package.siblings {
        let path = format!("{dir}/Cargo.toml");
        let before = parse(Side::Commit(from), &path)?.map(|manifest| feature_tables(&manifest));
        let after = parse(to, &path)?.map(|manifest| feature_tables(&manifest));
        if before != after {
            return Ok(Some(path));
        }
        selected.extend(after.map(|tables| inherited_in(&tables, &FEATURE_TABLES)));
    }
    // The siblings' feature tables are unchanged by now too, so what they
    // and the inputs inherit is the same on both sides.
    let mut inherited = selected.into_iter().flatten().collect::<BTreeSet<_>>();
    for manifest in &manifests {
        inherited.extend(inherited_keys(manifest));
    }
    let built: BTreeSet<&str> = package
        .inputs
        .iter()
        .chain(&package.siblings)
        .map(String::as_str)
        .collect();
    let root = |side| read(side, "Cargo.toml").map(|root| root_manifest(&root, &inherited, &built));
    Ok((root(Side::Commit(from))? != root(to)?).then(|| "Cargo.toml".to_owned()))
}

/// One `[[package]]` entry of a lockfile.
struct Entry {
    name: String,
    version: String,
    source: Option<String>,
    dependencies: Vec<String>,
    value: toml::Value,
}

impl Entry {
    fn new(value: toml::Value) -> Result<Self, String> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        };
        let name =
            text("name").ok_or_else(|| format!("a Cargo.lock entry has no name: {value}"))?;
        let version = text("version")
            .ok_or_else(|| format!("Cargo.lock's entry for {name} has no version"))?;
        let source = text("source");
        let dependencies = match value.get("dependencies") {
            None => Vec::new(),
            Some(list) => list
                .as_array()
                .ok_or_else(|| format!("Cargo.lock's entry for {name} lists no dependencies"))?
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_owned).ok_or_else(|| {
                        format!("Cargo.lock's entry for {name} has a dependency {item}")
                    })
                })
                .collect::<Result<_, _>>()?,
        };
        Ok(Self {
            name,
            version,
            source,
            dependencies,
            value,
        })
    }

    /// `name version` with ` (source)` for an entry from a registry or Git.
    fn key(&self) -> String {
        match &self.source {
            Some(source) => format!("{} {} ({source})", self.name, self.version),
            None => format!("{} {}", self.name, self.version),
        }
    }
}

/// The entries of `lock` that `package`, a workspace member, reaches
/// through the lock's own dependency lists, by key, each with its value,
/// entering no entry without a source, a workspace or other path package,
/// that is not among `members`, the packages it builds from. Everything in
/// the lock besides the entries, its `version` and any `[[patch.unused]]`
/// included, is kept under the key `""`.
fn lock_closure(
    lock: &toml::Table,
    package: &str,
    members: &BTreeSet<String>,
) -> Result<BTreeMap<String, toml::Value>, String> {
    let mut header = lock.clone();
    let entries = match header.remove("package") {
        Some(toml::Value::Array(entries)) => entries,
        Some(_) => return Err("Cargo.lock's `package` is not an array of tables".to_owned()),
        None => Vec::new(),
    };
    let entries = entries
        .into_iter()
        .map(Entry::new)
        .collect::<Result<Vec<_>, _>>()?;
    let start = entries
        .iter()
        .position(|entry| entry.name == package && entry.source.is_none())
        .ok_or_else(|| format!("Cargo.lock has no entry for {package}"))?;
    let mut closure = BTreeMap::from([(String::new(), toml::Value::Table(header))]);
    let mut pending = vec![start];
    while let Some(index) = pending.pop() {
        let entry = &entries[index];
        // A path package the package does not build from is reached only as
        // a development dependency, of it or of what it builds from, such as
        // the registry the client's contract test runs, and cannot change
        // the shipped program; neither can what only it reaches. A
        // third-party development dependency stays: the lock does not say
        // which kind reached it.
        if entry.source.is_none() && index != start && !members.contains(&entry.name) {
            continue;
        }
        if closure.insert(entry.key(), entry.value.clone()).is_some() {
            continue;
        }
        for dependency in &entry.dependencies {
            pending.push(resolve(&entries, dependency)?);
        }
    }
    Ok(closure)
}

/// The entry a lockfile dependency names: `name`, `name version` or
/// `name version (source)`, as Cargo writes the shortest that is unique.
fn resolve(entries: &[Entry], dependency: &str) -> Result<usize, String> {
    let mut parts = dependency.splitn(3, ' ');
    let name = parts.next().unwrap_or_default();
    let version = parts.next();
    let source = parts
        .next()
        .map(|source| source.trim_start_matches('(').trim_end_matches(')'));
    let matches: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.name == name
                && version.is_none_or(|version| entry.version == version)
                && source.is_none_or(|source| entry.source.as_deref() == Some(source))
        })
        .map(|(index, _)| index)
        .collect();
    match matches[..] {
        [index] => Ok(index),
        _ => Err(format!(
            "Cargo.lock's dependency {dependency:?} names {} entries",
            matches.len()
        )),
    }
}

/// The tables of a manifest that declare dependencies, as Cargo reads
/// them, the older underscore spellings included.
const DEPENDENCY_TABLES: [&str; 5] = [
    "dependencies",
    "dev-dependencies",
    "dev_dependencies",
    "build-dependencies",
    "build_dependencies",
];

/// The tables in which a sibling selects the features of what it depends
/// on. A plain build activates no dev-dependency's features under resolver 2
/// or later, so `dev-dependencies` are not among them.
const FEATURE_TABLES: [&str; 3] = ["dependencies", "build-dependencies", "build_dependencies"];

/// The part of a member manifest that selects features: the dependency
/// tables of `FEATURE_TABLES`, top-level or under `[target.<cfg>]`, and
/// `[features]`.
fn feature_tables(manifest: &toml::Table) -> toml::Table {
    let tables_of = |table: &toml::Table| -> toml::Table {
        FEATURE_TABLES
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), table.get(*name)?.clone())))
            .collect()
    };
    let mut selected = tables_of(manifest);
    if let Some(features) = manifest.get("features") {
        selected.insert("features".to_owned(), features.clone());
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        let targets: toml::Table = targets
            .iter()
            .filter_map(|(cfg, target)| {
                Some((
                    cfg.clone(),
                    toml::Value::Table(tables_of(target.as_table()?)),
                ))
            })
            .collect();
        selected.insert("target".to_owned(), toml::Value::Table(targets));
    }
    selected
}

/// The dependency keys a member manifest inherits from
/// `[workspace.dependencies]`: every entry of a dependency table, top-level
/// or under `[target.<cfg>]`, whose `workspace` is `true`, however the
/// manifest writes it.
fn inherited_keys(manifest: &toml::Table) -> BTreeSet<String> {
    inherited_in(manifest, &DEPENDENCY_TABLES)
}

/// `inherited_keys` restricted to the dependency tables named `names`.
fn inherited_in(manifest: &toml::Table, names: &[&str]) -> BTreeSet<String> {
    let tables_of = |table: &toml::Table| -> Vec<toml::Table> {
        names
            .iter()
            .filter_map(|name| table.get(*name)?.as_table().cloned())
            .collect()
    };
    let mut tables = tables_of(manifest);
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values().filter_map(toml::Value::as_table) {
            tables.extend(tables_of(target));
        }
    }
    tables
        .iter()
        .flat_map(|table| table.iter())
        .filter(|(_, dependency)| {
            dependency.get("workspace").and_then(toml::Value::as_bool) == Some(true)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// The workspace's lists of member directories.
const MEMBER_LISTS: [&str; 3] = ["members", "default-members", "exclude"];

/// The root manifest as far as it can change a package that inherits
/// `inherited` and whose build holds the directories `built`: all of it but
/// the `[workspace.dependencies]` entries neither the package nor a sibling
/// inherits, and the member list entries that name a directory outside
/// `built`. A member the build does not contain changes nothing it
/// produces. An entry with a glob may match a built directory, so it counts.
fn root_manifest(
    root: &toml::Table,
    inherited: &BTreeSet<String>,
    built: &BTreeSet<&str>,
) -> toml::Table {
    let mut root = root.clone();
    let Some(workspace) = root
        .get_mut("workspace")
        .and_then(toml::Value::as_table_mut)
    else {
        return root;
    };
    if let Some(dependencies) = workspace
        .get_mut("dependencies")
        .and_then(toml::Value::as_table_mut)
    {
        dependencies.retain(|key, _| inherited.contains(key));
    }
    for list in MEMBER_LISTS {
        if let Some(entries) = workspace.get_mut(list).and_then(toml::Value::as_array_mut) {
            entries.retain(|entry| {
                entry.as_str().is_none_or(|entry| {
                    let entry = entry.trim_end_matches('/');
                    built.contains(entry) || entry.contains(['*', '?', '['])
                })
            });
            // A list left with nothing that counts is as good as absent.
            if entries.is_empty() {
                workspace.remove(list);
            }
        }
    }
    root
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Package, Side, changed, inherited_keys};
    use crate::testing::Repo;

    fn app() -> Package {
        Package {
            name: "app".to_owned(),
            dir: "crates/app".to_owned(),
            inputs: vec!["crates/app".to_owned(), "crates/lib".to_owned()],
            siblings: Vec::new(),
        }
    }

    /// `app` as a workspace build ships it, selected together with `other`.
    fn app_with_sibling() -> Package {
        Package {
            siblings: vec!["crates/other".to_owned()],
            ..app()
        }
    }

    /// What `edit` changes for `app`, against the working tree and, once
    /// committed, against that commit.
    fn after(edit: impl FnOnce(&Repo)) -> Option<String> {
        after_for(&app(), edit)
    }

    /// `after` for any `package`.
    fn after_for(package: &Package, edit: impl FnOnce(&Repo)) -> Option<String> {
        let repo = Repo::new();
        let base = repo.workspace();
        edit(&repo);
        let working = changed(&repo.handle(), package, &base, Side::WorkingTree).unwrap();
        let commit = repo.commit("edit");
        let committed = changed(&repo.handle(), package, &base, Side::Commit(&commit)).unwrap();
        assert_eq!(working, committed);
        working
    }

    #[test]
    fn nothing_changed_is_none() {
        assert_eq!(after(|_| {}), None);
    }

    #[test]
    fn its_own_directory_and_its_internal_dependencies_count() {
        assert_eq!(
            after(|repo| repo.write("crates/app/src/lib.rs", "//! Changed.\n")).as_deref(),
            Some("crates/app/src/lib.rs")
        );
        assert_eq!(
            after(|repo| repo.write("crates/app/build.rs", "fn main() {}\n")).as_deref(),
            Some("crates/app/build.rs")
        );
        assert_eq!(
            after(|repo| repo.write("crates/lib/src/lib.rs", "//! Changed.\n")).as_deref(),
            Some("crates/lib/src/lib.rs")
        );
        assert_eq!(
            after(|repo| repo.write("crates/other/src/lib.rs", "//! Changed.\n")),
            None
        );
        assert_eq!(after(|repo| repo.write("README.md", "Words.\n")), None);
    }

    #[test]
    fn its_lock_closure_counts_and_other_entries_do_not() {
        assert_eq!(
            after(|repo| repo.replace("Cargo.lock", "checksum = \"2222", "checksum = \"3333"))
                .as_deref(),
            Some(
                "Cargo.lock (serde 1.0.0 (registry+https://github.com/rust-lang/crates.io-index))"
            )
        );
        assert_eq!(
            after(|repo| repo.replace("Cargo.lock", "checksum = \"1111", "checksum = \"3333")),
            None
        );
        // A dependency of any kind or target is in the lock's list,
        // so adding one changes the package's own entry first.
        assert_eq!(
            after(|repo| {
                repo.replace(
                    "Cargo.lock",
                    " \"serde\",\n]",
                    " \"serde\",\n \"winapi\",\n]",
                );
                repo.replace(
                    "Cargo.lock",
                    "[[package]]\nname = \"serde\"",
                    "[[package]]\nname = \"winapi\"\nversion = \"0.3.9\"\n\
                     source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n\
                     [[package]]\nname = \"serde\"",
                );
            })
            .as_deref(),
            Some("Cargo.lock (app 0.1.0-dev)")
        );
    }

    #[test]
    fn a_member_reached_only_as_a_dev_dependency_does_not_count() {
        // `app` with `dependency`, its lock entry `name`, among its
        // development dependencies: what `edit` changes for it.
        let after_dev = |dependency: &str, name: &str, edit: &dyn Fn(&Repo)| {
            let repo = Repo::new();
            repo.workspace();
            repo.replace(
                "crates/app/Cargo.toml",
                "serde.workspace = true\n",
                &format!("serde.workspace = true\n\n[dev-dependencies]\n{dependency}\n"),
            );
            repo.replace(
                "Cargo.lock",
                " \"lib\",\n",
                &format!(" \"lib\",\n \"{name}\",\n"),
            );
            let base = repo.commit("a development dependency");
            edit(&repo);
            changed(&repo.handle(), &app(), &base, Side::WorkingTree).unwrap()
        };
        let member = "other = { path = \"../other\" }";
        let raise_other = |repo: &Repo| {
            repo.set_version("crates/other", "0.1.1-dev");
            repo.replace(
                "Cargo.lock",
                "name = \"other\"\nversion = \"0.1.0-dev\"",
                "name = \"other\"\nversion = \"0.1.1-dev\"",
            );
        };
        let change_rand =
            |repo: &Repo| repo.replace("Cargo.lock", "checksum = \"1111", "checksum = \"3333");
        assert_eq!(after_dev(member, "other", &raise_other), None);
        // `rand` is reached only through `other`.
        assert_eq!(after_dev(member, "other", &change_rand), None);
        // A third-party development dependency still counts.
        assert_eq!(
            after_dev("rand.workspace = true", "rand", &change_rand).as_deref(),
            Some("Cargo.lock (rand 0.9.0 (registry+https://github.com/rust-lang/crates.io-index))")
        );
        // A member it builds from counts in the lock as in its directory.
        assert_eq!(
            after(|repo| repo.replace(
                "Cargo.lock",
                "name = \"lib\"\nversion = \"0.1.0-dev\"",
                "name = \"lib\"\nversion = \"0.1.1-dev\"",
            ))
            .as_deref(),
            Some("Cargo.lock (lib 0.1.0-dev)")
        );
    }

    #[test]
    fn the_root_manifest_counts_except_entries_nothing_it_builds_from_inherits() {
        for edit in [
            ("resolver = \"3\"", "resolver = \"2\""),
            ("debug = 0", "debug = 1"),
            (
                "[profile.dev]",
                "[patch.crates-io]\nserde = { git = \"https://example.invalid/serde\" }\n\n[profile.dev]",
            ),
            (
                "serde = { version = \"1.0\"",
                "serde = { version = \"1.0.1\"",
            ),
            ("lib = { path", "lib = { default-features = false, path"),
        ] {
            assert_eq!(
                after(|repo| repo.replace("Cargo.toml", edit.0, edit.1)).as_deref(),
                Some("Cargo.toml"),
                "{edit:?}"
            );
        }
        assert_eq!(
            after(|repo| repo.replace("Cargo.toml", "rand = \"0.9\"", "rand = \"0.9.1\"")),
            None
        );
        // Read as TOML: an uninherited entry moved to a sub-table and
        // changed, and a comment, change nothing.
        assert_eq!(
            after(|repo| {
                repo.replace("Cargo.toml", "rand = \"0.9\"\n", "");
                repo.replace(
                    "Cargo.toml",
                    "debug = 0\n",
                    "debug = 0\n\n[workspace.dependencies.rand]\nversion = \"0.9.1\"\n",
                );
            }),
            None
        );
        assert_eq!(
            after(|repo| repo.replace("Cargo.toml", "resolver = \"3\"", "resolver = \"3\" # 2024")),
            None
        );
    }

    #[test]
    fn a_member_the_build_does_not_contain_changes_nothing() {
        let members = "\"crates/other\"]";
        assert_eq!(
            after(|repo| {
                repo.write(
                    "crates/tool/Cargo.toml",
                    "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                );
                repo.write("crates/tool/src/lib.rs", "//! A tool.\n");
                repo.replace("Cargo.toml", members, "\"crates/other\", \"crates/tool\"]");
            }),
            None
        );
        assert_eq!(
            after(|repo| repo.replace(
                "Cargo.toml",
                members,
                "\"crates/other\"]\nexclude = [\"vendor\"]"
            )),
            None
        );
        // A built directory's entry, a glob and a default member count.
        assert_eq!(
            after_for(&app_with_sibling(), |repo| repo.replace(
                "Cargo.toml",
                ", \"crates/other\"]",
                "]"
            ))
            .as_deref(),
            Some("Cargo.toml")
        );
        assert_eq!(
            after(|repo| repo.replace("Cargo.toml", members, "\"crates/other\", \"crates/*\"]"))
                .as_deref(),
            Some("Cargo.toml")
        );
        assert_eq!(
            after(|repo| repo.replace(
                "Cargo.toml",
                members,
                "\"crates/other\"]\ndefault-members = [\"crates/app/\"]"
            ))
            .as_deref(),
            Some("Cargo.toml")
        );
    }

    #[test]
    fn every_way_of_inheriting_a_workspace_dependency_counts() {
        for form in [
            "[dependencies.serde]\nworkspace = true # inherited from the workspace\n",
            "[dependencies]\n\"serde\".workspace\t=\ttrue\n",
            "[dependencies]\nserde = { workspace = true, features = [\"rc\"] } # a feature\n",
            "[dev-dependencies]\nserde.workspace = true\n",
            "[target.'cfg(unix)'.build-dependencies]\nserde = { workspace = true }\n",
        ] {
            let repo = Repo::new();
            repo.workspace();
            repo.write(
                "crates/app/Cargo.toml",
                &format!(
                    "[package]\nname = \"app\"\nversion = \"0.1.0-dev\"\nedition = \"2024\"\n\n{form}"
                ),
            );
            let base = repo.commit("inherit serde");
            // Only the root's entry changes; the lockfile does not.
            repo.replace(
                "Cargo.toml",
                "features = [\"derive\"]",
                "features = [\"derive\", \"rc\"]",
            );
            assert_eq!(
                changed(&repo.handle(), &app(), &base, Side::WorkingTree)
                    .unwrap()
                    .as_deref(),
                Some("Cargo.toml"),
                "{form}"
            );
        }
    }

    #[test]
    fn a_sibling_selecting_features_counts_but_only_in_the_tables_that_do() {
        let sibling = app_with_sibling();
        for edit in [
            (
                "rand.workspace = true",
                "rand = { workspace = true, features = [\"std\"] }",
            ),
            (
                "rand.workspace = true",
                "rand.workspace = true\nserde = \"1.0\"",
            ),
            (
                "rand.workspace = true",
                "rand.workspace = true\n\n[features]\nstd = []",
            ),
            (
                "rand.workspace = true",
                "rand.workspace = true\n\n[target.'cfg(unix)'.build-dependencies]\n\
                 serde = { workspace = true, features = [\"rc\"] }",
            ),
        ] {
            assert_eq!(
                after_for(&sibling, |repo| repo.replace(
                    "crates/other/Cargo.toml",
                    edit.0,
                    edit.1
                ))
                .as_deref(),
                Some("crates/other/Cargo.toml"),
                "{edit:?}"
            );
            // Built alone, as a published package is, a sibling's manifest
            // is not an input.
            assert_eq!(
                after(|repo| repo.replace("crates/other/Cargo.toml", edit.0, edit.1)),
                None,
                "{edit:?}"
            );
        }
        // Read as TOML: a rewriting and a comment change nothing, and a
        // dev-dependency selects no feature of a plain build.
        for edit in [
            (
                "rand.workspace = true",
                "[dependencies.rand]\nworkspace = true # as is",
            ),
            (
                "rand.workspace = true",
                "rand.workspace = true\n\n[dev-dependencies]\nserde = { version = \"1\", features = [\"rc\"] }",
            ),
        ] {
            assert_eq!(
                after_for(&sibling, |repo| repo.replace(
                    "crates/other/Cargo.toml",
                    edit.0,
                    edit.1
                )),
                None,
                "{edit:?}"
            );
        }
    }

    #[test]
    fn a_workspace_entry_only_a_sibling_inherits_counts_through_the_tables_that_select_features() {
        let sibling = app_with_sibling();
        let root_edit =
            |repo: &Repo| repo.replace("Cargo.toml", "rand = \"0.9\"", "rand = \"0.9.1\"");
        assert_eq!(
            after_for(&sibling, root_edit).as_deref(),
            Some("Cargo.toml")
        );
        assert_eq!(after(root_edit), None);
        // Inherited only as a dev-dependency, it selects nothing.
        let repo = Repo::new();
        repo.workspace();
        repo.write(
            "crates/other/Cargo.toml",
            "[package]\nname = \"other\"\nversion = \"0.1.0-dev\"\nedition = \"2024\"\n\n\
             [dev-dependencies]\nrand.workspace = true\n",
        );
        let base = repo.commit("dev only");
        repo.replace("Cargo.toml", "rand = \"0.9\"", "rand = \"0.9.1\"");
        assert_eq!(
            changed(&repo.handle(), &sibling, &base, Side::WorkingTree).unwrap(),
            None
        );
    }

    #[test]
    fn a_sibling_that_appears_or_disappears_counts() {
        let sibling = Package {
            siblings: vec!["crates/new".to_owned()],
            ..app()
        };
        assert_eq!(
            after_for(&sibling, |repo| repo.write(
                "crates/new/Cargo.toml",
                "[package]\nname = \"new\"\nversion = \"0.1.0-dev\"\n"
            ))
            .as_deref(),
            Some("crates/new/Cargo.toml")
        );
        let sibling = app_with_sibling();
        let repo = Repo::new();
        let base = repo.workspace();
        std::fs::remove_file(repo.work.join("crates/other/Cargo.toml")).unwrap();
        assert_eq!(
            changed(&repo.handle(), &sibling, &base, Side::WorkingTree)
                .unwrap()
                .as_deref(),
            Some("crates/other/Cargo.toml")
        );
    }

    #[test]
    fn only_a_workspace_true_entry_is_inherited() {
        let manifest: toml::Table = toml::from_str(
            "[dependencies]\nserde = \"1.0\"\nrand = { version = \"0.9\", workspace = false }\n\
             lib.workspace = true\n[target.'cfg(windows)'.dependencies.winapi]\nworkspace = true\n",
        )
        .unwrap();
        assert_eq!(
            inherited_keys(&manifest).into_iter().collect::<Vec<_>>(),
            ["lib", "winapi"]
        );
    }

    #[test]
    fn an_unreadable_manifest_is_an_error_not_a_pass() {
        let repo = Repo::new();
        let base = repo.workspace();
        repo.write("Cargo.toml", "[workspace\nmembers = [");
        let error = changed(&repo.handle(), &app(), &base, Side::WorkingTree).unwrap_err();
        assert!(
            error.starts_with("cannot read Cargo.toml at the working tree as TOML"),
            "{error}"
        );
    }

    #[test]
    fn cargo_configuration_and_the_toolchain_count() {
        assert_eq!(
            after(|repo| repo.write(
                ".cargo/config.toml",
                "[build]\nrustflags = [\"-Copt-level=1\"]\n"
            ))
            .as_deref(),
            Some(".cargo/config.toml")
        );
        assert_eq!(
            after(|repo| repo.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.0\"\n"))
                .as_deref(),
            Some("rust-toolchain.toml")
        );
    }
}
