//! What a package is built from, compared between a commit and the working
//! tree, untracked files included, or another commit. Anything that could
//! change the program counts, and a false alarm costs one version raise:
//!
//! - its directory and those of the workspace packages it builds from,
//!   which hold its sources, its build script and every path that script
//!   declares;
//! - the `Cargo.lock` entries it reaches through the lock's own dependency
//!   lists, which record every dependency whatever its feature, target or
//!   kind;
//! - the root `Cargo.toml`, except the `[workspace.dependencies]` entries
//!   none of those packages inherit; and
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Package {
    pub(crate) name: String,
    pub(crate) dir: String,
    pub(crate) inputs: Vec<String>,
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
    let read = |side: Side<'_>, path: &str| -> Result<toml::Table, String> {
        let bytes = side
            .read(git, path)?
            .ok_or_else(|| format!("{path} is missing at {}", side.name()))?;
        toml::from_str(&String::from_utf8_lossy(&bytes))
            .map_err(|error| format!("cannot read {path} at {} as TOML: {error}", side.name()))
    };
    let before = lock_closure(&read(Side::Commit(from), "Cargo.lock")?, &package.name)?;
    let after = lock_closure(&read(to, "Cargo.lock")?, &package.name)?;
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
    // The input directories are unchanged by now, so their manifests, and
    // what they inherit, are the same on both sides.
    let mut inherited = BTreeSet::new();
    for dir in &package.inputs {
        inherited.extend(inherited_keys(&read(to, &format!("{dir}/Cargo.toml"))?));
    }
    let root = |side| read(side, "Cargo.toml").map(|root| root_manifest(&root, &inherited));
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
/// through the lock's own dependency lists, by key, each with its value.
/// Everything in the lock besides the entries, its `version` and any
/// `[[patch.unused]]` included, is kept under the key `""`.
fn lock_closure(
    lock: &toml::Table,
    package: &str,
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

/// The dependency keys a member manifest inherits from
/// `[workspace.dependencies]`: every entry of a dependency table, top-level
/// or under `[target.<cfg>]`, whose `workspace` is `true`, however the
/// manifest writes it.
fn inherited_keys(manifest: &toml::Table) -> BTreeSet<String> {
    let tables_of = |table: &toml::Table| -> Vec<toml::Table> {
        DEPENDENCY_TABLES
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

/// The root manifest as far as it can change a package that inherits
/// `inherited`: all of it but the `[workspace.dependencies]` entries the
/// package does not inherit.
fn root_manifest(root: &toml::Table, inherited: &BTreeSet<String>) -> toml::Table {
    let mut root = root.clone();
    let dependencies = root
        .get_mut("workspace")
        .and_then(|workspace| workspace.get_mut("dependencies"))
        .and_then(toml::Value::as_table_mut);
    if let Some(dependencies) = dependencies {
        dependencies.retain(|key, _| inherited.contains(key));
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
        }
    }

    /// What `edit` changes for `app`, against the working tree and, once
    /// committed, against that commit.
    fn after(edit: impl FnOnce(&Repo)) -> Option<String> {
        let repo = Repo::new();
        let base = repo.workspace();
        edit(&repo);
        let working = changed(&repo.handle(), &app(), &base, Side::WorkingTree).unwrap();
        let commit = repo.commit("edit");
        let committed = changed(&repo.handle(), &app(), &base, Side::Commit(&commit)).unwrap();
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
        // A dependency of any kind, feature or target is in the lock's list,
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
    fn the_root_manifest_counts_except_entries_nothing_it_builds_from_inherits() {
        for edit in [
            ("resolver = \"3\"", "resolver = \"2\""),
            ("debug = 0", "debug = 1"),
            (
                "[profile.dev]",
                "[patch.crates-io]\nserde = { path = \"../serde\" }\n\n[profile.dev]",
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
