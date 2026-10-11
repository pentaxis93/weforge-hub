//! The build scripts that stamp a program's version watch the sources the
//! program is built from. Cargo tells a build script nothing about its
//! package's dependencies, so each script lists them; this test holds each
//! list to the workspace's manifests.

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use serde_json::Value;

    fn metadata() -> Value {
        let output = Command::new(crate::cargo())
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run cargo metadata");
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).expect("cargo metadata's JSON")
    }

    fn directory(package: &Value) -> PathBuf {
        Path::new(package["manifest_path"].as_str().expect("manifest path"))
            .parent()
            .expect("a manifest's directory")
            .to_path_buf()
    }

    /// `path` relative to `base`; both are absolute.
    fn relative(base: &Path, path: &Path) -> String {
        let base: Vec<_> = base.components().collect();
        let path: Vec<_> = path.components().collect();
        let common = base
            .iter()
            .zip(&path)
            .take_while(|(left, right)| left == right)
            .count();
        let mut relative = PathBuf::new();
        for _ in common..base.len() {
            relative.push("..");
        }
        for component in &path[common..] {
            relative.push(component);
        }
        relative.to_string_lossy().into_owned()
    }

    /// The string literals of the `stamp(&[…])` call in `script`, or
    /// `None` when it makes no such call.
    fn listed(script: &str) -> Option<BTreeSet<String>> {
        let (_, after) = script.split_once("conventions::build::stamp(&[")?;
        let (list, _) = after.split_once("])")?;
        Some(
            list.split('"')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect(),
        )
    }

    #[test]
    fn each_stamping_build_script_watches_the_members_it_builds_from() {
        let metadata = metadata();
        let root = PathBuf::from(metadata["workspace_root"].as_str().expect("root"));
        let packages = metadata["packages"].as_array().expect("packages");
        let by_directory: BTreeMap<PathBuf, &Value> = packages
            .iter()
            .map(|package| (directory(package), package))
            .collect();
        let mut stamping = Vec::new();
        for package in packages {
            let script = package["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .find(|target| {
                    target["kind"]
                        .as_array()
                        .is_some_and(|kinds| kinds.contains(&"custom-build".into()))
                });
            let Some(script) = script else { continue };
            let text = std::fs::read_to_string(script["src_path"].as_str().expect("src_path"))
                .expect("read the build script");
            let Some(listed) = listed(&text) else {
                continue;
            };
            let name = package["name"].as_str().expect("name");
            stamping.push(name);
            // Every workspace member the package builds from, through
            // normal and build dependencies, optional ones included.
            let own = directory(package);
            let mut expected = BTreeSet::new();
            let mut pending = vec![package];
            while let Some(current) = pending.pop() {
                for dependency in current["dependencies"].as_array().expect("dependencies") {
                    let builds_from = dependency["kind"].is_null() || dependency["kind"] == "build";
                    let Some(path) = dependency["path"].as_str().filter(|_| builds_from) else {
                        continue;
                    };
                    let path = PathBuf::from(path);
                    if path != own && expected.insert(relative(&own, &path)) {
                        pending.push(by_directory[&path]);
                    }
                }
            }
            expected.insert(relative(&own, &root.join("Cargo.toml")));
            expected.insert(relative(&own, &root.join("Cargo.lock")));
            assert_eq!(listed, expected, "{name}'s build.rs");
        }
        stamping.sort_unstable();
        assert_eq!(stamping, ["observatory", "registry", "weforge"]);
    }
}
