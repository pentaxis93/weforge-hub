//! `cargo xtask check-publish`: answers whether `cargo publish` would succeed
//! from this tree, and uploads nothing.
//!
//! Cargo's dry run checks that the packages can be assembled and that every
//! dependency resolves. It only warns about the metadata crates.io requires,
//! and it does not look at what a package carries, so the command checks
//! both itself before it runs Cargo.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};
use std::time::Duration;

use serde_json::Value;

/// A package covered by the retained publish dry run; nothing is uploaded.
struct Published {
    name: &'static str,
    /// The directories, each ending in `/`, and the files the package
    /// carries, beside [`REQUIRED_FILES`] and [`GENERATED_FILES`].
    paths: &'static [&'static str],
}

/// The packages whose manifests retain `publish = true`, each after the
/// ones it depends on for Cargo's dry run. A unit test compares the list
/// with the manifests.
const PUBLISHED: [Published; 4] = [
    Published {
        name: "weforge-conventions",
        paths: &["src/"],
    },
    Published {
        name: "weforge-registry-api",
        paths: &["src/"],
    },
    Published {
        name: "weforge-status-api",
        paths: &["src/"],
    },
    Published {
        name: "weforge",
        paths: &["src/", "assets/", "build.rs"],
    },
];

/// The files every package carries: what explains it and its licence.
const REQUIRED_FILES: [&str; 3] = ["CHANGELOG.md", "LICENSE", "README.md"];

/// The files Cargo writes into a package itself. `.cargo_vcs_info.json` is
/// absent when the tree is not a Git checkout.
const GENERATED_FILES: [&str; 4] = [
    ".cargo_vcs_info.json",
    "Cargo.lock",
    "Cargo.toml",
    "Cargo.toml.orig",
];

/// The manifest members crates.io requires or its page shows, each of which
/// must be a non-empty string.
const REQUIRED_METADATA: [&str; 4] = ["description", "license", "repository", "readme"];

const USAGE: &str = "usage: cargo xtask check-publish [--build] [--offline]";

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    /// Also build each package from its packaged files.
    build: bool,
    /// Work without the network, from Cargo's local copy of the index.
    offline: bool,
}

/// Runs the check with the arguments after `check-publish`, printing Cargo's
/// output and exiting with its status.
pub(crate) fn check(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match run(arguments) {
        Ok(status) if status.success() => {
            eprintln!(
                "publish check passed for {}; nothing was uploaded",
                names().join(", ")
            );
            ExitCode::SUCCESS
        }
        Ok(status) => super::exit_code(status),
        Err(error) => {
            eprintln!("publish check failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: impl Iterator<Item = OsString>) -> Result<ExitStatus, String> {
    let options = parse(arguments)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| "xtask manifest has no workspace parent".to_owned())?;
    let metadata = metadata(root, options.offline)?;
    let mut defects = Vec::new();
    for published in &PUBLISHED {
        // A name that is not a package of this workspace fails the listing
        // below, with Cargo's own message.
        if let Some(package) = package(&metadata, published.name) {
            defects.extend(metadata_defects(package));
        }
        let files = package_files(root, published.name, options.offline)?;
        let files: Vec<&str> = files.lines().collect();
        defects.extend(file_defects(published, &files));
    }
    if !defects.is_empty() {
        return Err(defects.join("\npublish check failed: "));
    }
    let target = metadata["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata names no target directory".to_owned())?;
    let packaged = target.join("debug").join("weforge");
    if options.build {
        // Cargo's verification writes the packaged command where an
        // ordinary build writes it. Without this, a verification that
        // built nothing would leave an earlier build to be checked.
        match fs::remove_file(&packaged) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("cannot remove {}: {error}", packaged.display()));
            }
        }
    }
    let status = Command::new(super::cargo())
        .args(cargo_arguments(&options))
        .args(
            PUBLISHED
                .iter()
                .flat_map(|published| ["-p", published.name]),
        )
        // The packaged build takes its commit from Cargo's record of the
        // package, not from the caller's environment.
        .env_remove("WEFORGE_COMMIT")
        .current_dir(root)
        .status()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if options.build && status.success() {
        check_packaged_version(&target, &metadata)?;
    }
    Ok(status)
}

fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Options, String> {
    let mut options = Options::default();
    for argument in arguments {
        let chosen = match argument.to_str() {
            Some("--build") => &mut options.build,
            Some("--offline") => &mut options.offline,
            _ => {
                return Err(format!(
                    "unexpected argument {}; {USAGE}",
                    argument.to_string_lossy()
                ));
            }
        };
        if *chosen {
            return Err(format!(
                "{} was given twice; {USAGE}",
                argument.to_string_lossy()
            ));
        }
        *chosen = true;
    }
    Ok(options)
}

/// The names of the published packages, in the order of the uploads.
pub(crate) fn names() -> Vec<&'static str> {
    PUBLISHED.iter().map(|published| published.name).collect()
}

/// Cargo's arguments before the package selection. The dry run of
/// `cargo publish` refuses `--offline`, so the offline form packages
/// instead, which makes the same checks except for the `publish` setting;
/// [`metadata_defects`] covers that one.
fn cargo_arguments(options: &Options) -> Vec<&'static str> {
    let mut arguments = if options.offline {
        vec!["package", "--offline"]
    } else {
        vec!["publish", "--dry-run"]
    };
    // A check runs on work in progress. `cargo publish` itself refuses a
    // tree with uncommitted changes.
    arguments.extend(["--locked", "--allow-dirty"]);
    if !options.build {
        arguments.push("--no-verify");
    }
    arguments
}

pub(crate) fn metadata(root: &Path, offline: bool) -> Result<Value, String> {
    let mut command = Command::new(super::cargo());
    command
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(root);
    if offline {
        command.arg("--offline");
    }
    let output = super::command_output(&mut command, Duration::from_mins(1))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("cannot parse cargo metadata: {error}"))
}

fn package<'a>(metadata: &'a Value, name: &str) -> Option<&'a Value> {
    metadata["packages"]
        .as_array()?
        .iter()
        .find(|package| package["name"] == name)
}

/// The paths `cargo package --list` reports for `name`, one to a line.
fn package_files(root: &Path, name: &str, offline: bool) -> Result<String, String> {
    let mut command = Command::new(super::cargo());
    command
        .args(["package", "--list", "--allow-dirty", "-p", name])
        .current_dir(root);
    if offline {
        command.arg("--offline");
    }
    let output = super::command_output(&mut command, Duration::from_mins(1))?;
    if !output.status.success() {
        return Err(format!(
            "cargo package --list -p {name} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| format!("cargo package --list -p {name} listed a path that is not UTF-8"))
}

/// What in `package`, an entry of `cargo metadata`'s `packages`, would stop
/// its upload or leave its crates.io page bare. Cargo reports `publish` as
/// null for a package that may be published anywhere.
fn metadata_defects(package: &Value) -> Vec<String> {
    let name = package["name"].as_str().unwrap_or("a package");
    let mut defects = Vec::new();
    if !package["publish"].is_null() {
        defects.push(format!("{name} does not set `publish = true`"));
    }
    for member in REQUIRED_METADATA {
        if package[member].as_str().is_none_or(str::is_empty) {
            defects.push(format!("{name} has no `{member}` in its manifest"));
        }
    }
    defects
}

/// Where `files`, the paths of a package, depart from what the package is
/// to carry: a required file is missing, or a file is neither required,
/// generated nor one of the package's paths or under one of its directories.
fn file_defects(published: &Published, files: &[&str]) -> Vec<String> {
    let name = published.name;
    let mut defects = Vec::new();
    for required in REQUIRED_FILES {
        if !files.contains(&required) {
            defects.push(format!("{name}'s package lacks {required}"));
        }
    }
    for file in files {
        let expected = REQUIRED_FILES.contains(file)
            || GENERATED_FILES.contains(file)
            || published.paths.iter().any(|path| file.starts_with(path));
        if !expected {
            defects.push(format!(
                "{name}'s package carries {file}, which is outside {} and the files every package carries",
                published.paths.join(" and ")
            ));
        }
    }
    defects
}

/// The version line the command built from its package prints: its version
/// and the commit in Cargo's record of the package, with `-dirty` when the
/// record says so, or no commit without a record.
fn version_line(version: &str, record: Option<&Value>) -> String {
    let git = record.map(|record| &record["git"]);
    match git.and_then(|git| git["sha1"].as_str()) {
        Some(sha1) => {
            let dirty = if git.is_some_and(|git| git["dirty"] == true) {
                "-dirty"
            } else {
                ""
            };
            format!("weforge {version} ({sha1}{dirty})\n")
        }
        None => format!("weforge {version}\n"),
    }
}

/// Check that the command Cargo built from its package names the commit
/// Cargo recorded in the package, which is the tree's HEAD.
fn check_packaged_version(target: &Path, metadata: &Value) -> Result<(), String> {
    let version = package(metadata, "weforge")
        .and_then(|package| package["version"].as_str())
        .ok_or_else(|| "cargo metadata lists no weforge version".to_owned())?;
    let path = target
        .join("package")
        .join(format!("weforge-{version}"))
        .join(".cargo_vcs_info.json");
    let record = match fs::read(&path) {
        Ok(bytes) => Some(
            serde_json::from_slice::<Value>(&bytes)
                .map_err(|error| format!("cannot parse {}: {error}", path.display()))?,
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let expected = version_line(version, record.as_ref());
    let command = target.join("debug").join("weforge");
    if !command.exists() {
        return Err(format!(
            "the packaged build left no command at {}",
            command.display()
        ));
    }
    let output = super::command_output(
        Command::new(&command).arg("--version"),
        Duration::from_secs(10),
    )?;
    let printed = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && printed == expected {
        Ok(())
    } else {
        Err(format!(
            "the packaged weforge printed {printed:?} for --version, not {expected:?}"
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::ffi::OsString;

    use serde_json::{Value, json};

    use super::{
        Options, PUBLISHED, cargo_arguments, file_defects, metadata_defects, names, parse,
        version_line,
    };

    fn workspace_packages() -> Vec<Value> {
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
        let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
        metadata["packages"].as_array().unwrap().clone()
    }

    #[test]
    fn published_set_is_every_package_whose_manifest_allows_publication() {
        let mut allowed: Vec<String> = workspace_packages()
            .iter()
            .filter(|package| package["publish"].is_null())
            .map(|package| package["name"].as_str().unwrap().to_owned())
            .collect();
        allowed.sort_unstable();
        let mut published = names();
        published.sort_unstable();
        assert_eq!(
            allowed, published,
            "a package joined or left the published set: update PUBLISHED in \
             xtask/src/publish.rs and docs/release.md"
        );
    }

    #[test]
    fn published_packages_are_listed_after_the_ones_they_depend_on() {
        let packages = workspace_packages();
        let names = names();
        for (position, name) in names.iter().enumerate() {
            let package = packages
                .iter()
                .find(|package| package["name"] == *name)
                .unwrap();
            for dependency in package["dependencies"].as_array().unwrap() {
                let dependency = dependency["name"].as_str().unwrap();
                if let Some(needed) = names.iter().position(|name| *name == dependency) {
                    assert!(
                        needed < position,
                        "{name} depends on {dependency}, which must be published first"
                    );
                }
            }
        }
    }

    #[test]
    fn published_packages_have_the_metadata_crates_io_needs() {
        let packages = workspace_packages();
        for published in &PUBLISHED {
            let package = packages
                .iter()
                .find(|package| package["name"] == published.name)
                .unwrap();
            assert_eq!(metadata_defects(package), Vec::<String>::new());
        }
    }

    #[test]
    fn metadata_defects_name_what_would_stop_the_upload() {
        let complete = json!({
            "name": "weforge",
            "publish": null,
            "description": "The weforge command",
            "license": "MIT",
            "repository": "https://weforge.build/",
            "readme": "README.md",
        });
        assert_eq!(metadata_defects(&complete), Vec::<String>::new());

        let mut unpublished = complete.clone();
        unpublished["publish"] = json!([]);
        assert_eq!(
            metadata_defects(&unpublished),
            ["weforge does not set `publish = true`"]
        );

        let mut elsewhere = complete.clone();
        elsewhere["publish"] = json!(["another-registry"]);
        assert_eq!(
            metadata_defects(&elsewhere),
            ["weforge does not set `publish = true`"]
        );

        let mut bare = complete;
        bare["description"] = Value::Null;
        bare["license"] = json!("");
        bare.as_object_mut().unwrap().remove("readme");
        assert_eq!(
            metadata_defects(&bare),
            [
                "weforge has no `description` in its manifest",
                "weforge has no `license` in its manifest",
                "weforge has no `readme` in its manifest",
            ]
        );
    }

    #[test]
    fn a_package_carries_its_sources_and_what_explains_it() {
        let library = [
            ".cargo_vcs_info.json",
            "CHANGELOG.md",
            "Cargo.lock",
            "Cargo.toml",
            "Cargo.toml.orig",
            "LICENSE",
            "README.md",
            "src/lib.rs",
            "src/platform/mod.rs",
        ];
        assert_eq!(file_defects(&PUBLISHED[0], &library), Vec::<String>::new());

        // A tree that is not a Git checkout has no `.cargo_vcs_info.json`.
        assert_eq!(
            file_defects(&PUBLISHED[0], &library[1..]),
            Vec::<String>::new()
        );

        let mut client = library.to_vec();
        client.push("assets/toolchains/radicle.json");
        client.push("build.rs");
        assert_eq!(file_defects(&PUBLISHED[3], &client), Vec::<String>::new());
        assert_eq!(
            file_defects(&PUBLISHED[0], &client),
            [
                "weforge-conventions's package carries assets/toolchains/radicle.json, \
                 which is outside src/ and the files every package carries",
                "weforge-conventions's package carries build.rs, \
                 which is outside src/ and the files every package carries",
            ]
        );
    }

    #[test]
    fn a_package_with_a_stray_file_or_without_its_licence_is_refused() {
        let files = [
            "CHANGELOG.md",
            "Cargo.toml",
            "README.md",
            "docs/product-spec.md",
            "src/main.rs",
            "src-extra/notes.md",
            "tests/cli.rs",
        ];
        assert_eq!(
            file_defects(&PUBLISHED[3], &files),
            [
                "weforge's package lacks LICENSE",
                "weforge's package carries docs/product-spec.md, which is outside src/ and \
                 assets/ and build.rs and the files every package carries",
                "weforge's package carries src-extra/notes.md, which is outside src/ and \
                 assets/ and build.rs and the files every package carries",
                "weforge's package carries tests/cli.rs, which is outside src/ and assets/ \
                 and build.rs and the files every package carries",
            ]
        );
        // A file of the same name elsewhere is not the package's own.
        let nested = ["CHANGELOG.md", "README.md", "src/LICENSE", "src/lib.rs"];
        assert_eq!(
            file_defects(&PUBLISHED[0], &nested),
            ["weforge-conventions's package lacks LICENSE"]
        );
        assert_eq!(
            file_defects(&PUBLISHED[0], &[]),
            [
                "weforge-conventions's package lacks CHANGELOG.md",
                "weforge-conventions's package lacks LICENSE",
                "weforge-conventions's package lacks README.md",
            ]
        );
    }

    #[test]
    fn options_are_build_and_offline_once_each() {
        let parsed = |arguments: &[&str]| parse(arguments.iter().map(OsString::from));
        assert_eq!(parsed(&[]).unwrap(), Options::default());
        assert_eq!(
            parsed(&["--offline", "--build"]).unwrap(),
            Options {
                build: true,
                offline: true
            }
        );
        for refused in [&["--verify"][..], &["--build", "--build"], &["weforge"]] {
            let error = parsed(refused).unwrap_err();
            assert!(
                error.ends_with("usage: cargo xtask check-publish [--build] [--offline]"),
                "{error}"
            );
        }
    }

    #[test]
    fn cargo_never_uploads_and_builds_only_when_asked() {
        let arguments = |build, offline| cargo_arguments(&Options { build, offline });
        assert_eq!(
            arguments(false, false),
            [
                "publish",
                "--dry-run",
                "--locked",
                "--allow-dirty",
                "--no-verify"
            ]
        );
        assert_eq!(
            arguments(true, false),
            ["publish", "--dry-run", "--locked", "--allow-dirty"]
        );
        assert_eq!(
            arguments(false, true),
            [
                "package",
                "--offline",
                "--locked",
                "--allow-dirty",
                "--no-verify"
            ]
        );
        assert_eq!(
            arguments(true, true),
            ["package", "--offline", "--locked", "--allow-dirty"]
        );
        for (build, offline) in [(false, false), (true, false), (false, true), (true, true)] {
            let arguments = arguments(build, offline);
            assert!(
                arguments[0] == "package" || arguments.contains(&"--dry-run"),
                "{arguments:?}"
            );
        }
    }

    #[test]
    fn the_packaged_command_names_the_commit_cargo_recorded() {
        const SHA1: &str = "1b7605c69ec770223971786978f7e85225016da1";
        assert_eq!(
            version_line(
                "0.1.0",
                Some(&json!({"git": {"sha1": SHA1}, "path_in_vcs": "crates/weforge"}))
            ),
            format!("weforge 0.1.0 ({SHA1})\n")
        );
        assert_eq!(
            version_line(
                "0.1.0",
                Some(&json!({"git": {"sha1": SHA1, "dirty": true}}))
            ),
            format!("weforge 0.1.0 ({SHA1}-dirty)\n")
        );
        assert_eq!(
            version_line(
                "0.1.0",
                Some(&json!({"git": {"sha1": SHA1, "dirty": false}}))
            ),
            format!("weforge 0.1.0 ({SHA1})\n")
        );
        // A tree that is not a Git checkout gives no record.
        assert_eq!(version_line("0.1.0", None), "weforge 0.1.0\n");
    }
}
