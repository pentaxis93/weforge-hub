//! `cargo xtask registry-native`: builds the `registry` program from this
//! tree and runs the `weforge` client's native registry suite against exactly
//! that executable.
//!
//! The suite must not test a `registry` that another tree built. Cargo already
//! decides whether an artifact matches its sources and build configuration,
//! and its JSON messages name the executable that its build produced or found
//! fresh. This command passes that path to the suite as `WEFORGE_REGISTRY_BIN`,
//! so the suite never has to guess.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use serde_json::Value;

/// Runs the suite with the arguments after `registry-native`, which go to
/// the test harness (for example `--exact <test>`), and exits with its status.
pub(crate) fn registry(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match run(arguments) {
        Ok(status) => super::exit_code(status),
        Err(error) => {
            eprintln!("native registry suite failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: impl Iterator<Item = OsString>) -> Result<ExitStatus, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| "xtask manifest has no workspace parent".to_owned())?;
    let registry = build_registry(root)?;
    eprintln!("Using the registry built at {}", registry.display());
    Command::new(super::cargo())
        .args([
            "test",
            "--locked",
            "-p",
            "weforge",
            "--test",
            "registry_native",
            "--",
            "--ignored",
            "--test-threads=1",
        ])
        .args(arguments)
        .env("WEFORGE_REGISTRY_BIN", &registry)
        .current_dir(root)
        .status()
        .map_err(|error| format!("cannot run cargo test: {error}"))
}

/// Build the `registry` binary from the tree at `root` and return the path
/// Cargo reports for it.
fn build_registry(root: &Path) -> Result<PathBuf, String> {
    let output = Command::new(super::cargo())
        .args([
            "build",
            "--locked",
            "-p",
            "registry",
            "--bin",
            "registry",
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(root)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("cannot run cargo build: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "building the registry failed with {}",
            output.status
        ));
    }
    executable(&String::from_utf8_lossy(&output.stdout))
}

/// The one `registry` executable among a `cargo build --message-format=json`
/// run's messages.
fn executable(messages: &str) -> Result<PathBuf, String> {
    let found: Vec<PathBuf> = messages
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == "registry"
                && message["target"]["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
        })
        .filter_map(|message| message["executable"].as_str().map(PathBuf::from))
        .collect();
    match found.as_slice() {
        [path] => Ok(path.clone()),
        _ => Err(format!(
            "cargo build reported {} registry executables, not one",
            found.len()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::executable;

    fn artifact(name: &str, kind: &str, executable: Option<&str>) -> String {
        serde_json::json!({
            "reason": "compiler-artifact",
            "target": {"name": name, "kind": [kind]},
            "executable": executable,
        })
        .to_string()
    }

    #[test]
    fn the_registry_binary_is_the_one_cargo_reports() {
        let messages = [
            artifact("registry_core", "lib", None),
            artifact("registry", "lib", None),
            "not a message".to_owned(),
            artifact("registry", "bin", Some("/target/debug/registry")),
            serde_json::json!({"reason": "build-finished", "success": true}).to_string(),
        ]
        .join("\n");
        assert_eq!(
            executable(&messages),
            Ok(PathBuf::from("/target/debug/registry"))
        );
    }

    #[test]
    fn no_or_several_registry_binaries_are_refused() {
        assert!(executable(&artifact("registry", "lib", None)).is_err());
        let twice = [
            artifact("registry", "bin", Some("/a/registry")),
            artifact("registry", "bin", Some("/b/registry")),
        ]
        .join("\n");
        assert!(executable(&twice).is_err());
    }
}
