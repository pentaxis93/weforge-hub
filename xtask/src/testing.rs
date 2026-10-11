//! Temporary Git repositories for the tests of the commands that read
//! history. They never read this repository's `.git`: ops runs the tests
//! from a `git archive`, which has none.

#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::git::Git;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A repository in a temporary directory with a bare repository beside it as
/// its `rad` remote, fetched as a Radicle checkout fetches: branches to
/// `refs/remotes/rad/*`, tags to `refs/remotes/rad/tags/*` and never to
/// `refs/tags/*`.
pub(crate) struct Repo {
    directory: PathBuf,
    pub(crate) work: PathBuf,
    pub(crate) remote: PathBuf,
}

impl Repo {
    pub(crate) fn new() -> Self {
        let directory = std::env::temp_dir().join(format!(
            "xtask-repo-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&directory);
        let work = directory.join("work");
        let remote = directory.join("remote.git");
        fs::create_dir_all(&work).expect("create the work tree");
        let repo = Self {
            directory,
            work,
            remote,
        };
        let remote = repo.remote.to_str().expect("UTF-8 path").to_owned();
        repo.git(&[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            &remote,
        ]);
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "xtask"),
            ("user.email", "xtask@example.invalid"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            repo.git(&["config", key, value]);
        }
        repo.git(&["remote", "add", "rad", &remote]);
        repo.git(&[
            "config",
            "--replace-all",
            "remote.rad.fetch",
            "+refs/heads/*:refs/remotes/rad/*",
        ]);
        repo.git(&[
            "config",
            "--add",
            "remote.rad.fetch",
            "+refs/tags/*:refs/remotes/rad/tags/*",
        ]);
        repo.git(&["config", "remote.rad.tagOpt", "--no-tags"]);
        repo
    }

    pub(crate) fn handle(&self) -> Git {
        Git::new(&self.work)
    }

    /// Run `git` in the work tree, which must succeed; its trimmed stdout.
    pub(crate) fn git(&self, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&self.work)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim_end()
            .to_owned()
    }

    pub(crate) fn write(&self, path: &str, contents: &str) {
        let path = self.work.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
        fs::write(path, contents).expect("write the file");
    }

    /// Replace `from`, which must be present, with `to` in `path`.
    pub(crate) fn replace(&self, path: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.work.join(path)).expect("read the file");
        assert!(text.contains(from), "{path} lacks {from:?}");
        self.write(path, &text.replacen(from, to, 1));
    }

    /// Set the `[package]` version of the package in `dir`.
    pub(crate) fn set_version(&self, dir: &str, version: &str) {
        let path = format!("{dir}/Cargo.toml");
        let text = fs::read_to_string(self.work.join(&path)).expect("read the manifest");
        let line = text
            .lines()
            .find(|line| line.starts_with("version = "))
            .expect("a version line")
            .to_owned();
        self.replace(&path, &line, &format!("version = \"{version}\""));
    }

    /// Commit everything; the new commit's ID.
    pub(crate) fn commit(&self, message: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    pub(crate) fn tag(&self, name: &str, commit: &str) {
        self.git(&["tag", "--annotate", "--message", name, name, commit]);
    }

    pub(crate) fn lightweight_tag(&self, name: &str, commit: &str) {
        self.git(&["tag", name, commit]);
    }

    /// Push HEAD to the remote's `main` and fetch it back, as a merge does.
    pub(crate) fn push_main(&self) {
        self.git(&["push", "--quiet", "rad", "HEAD:refs/heads/main"]);
        self.fetch();
    }

    pub(crate) fn push_tag(&self, name: &str) {
        self.git(&["push", "--quiet", "rad", &format!("refs/tags/{name}")]);
        self.fetch();
    }

    pub(crate) fn fetch(&self) {
        self.git(&["fetch", "--quiet", "rad"]);
    }

    /// A workspace of three packages: `app`, which builds from `lib` and
    /// inherits `serde`; `lib`; and `other`, which inherits `rand`. Each is
    /// at `0.1.0-dev`. The lockfile, `.cargo/config.toml` and
    /// `rust-toolchain.toml` are beside them. Committed and pushed as
    /// `main`.
    pub(crate) fn workspace(&self) -> String {
        self.write("Cargo.toml", ROOT_MANIFEST);
        for (name, dependencies) in [
            ("app", "lib.workspace = true\nserde.workspace = true\n"),
            ("lib", ""),
            ("other", "rand.workspace = true\n"),
        ] {
            self.write(
                &format!("crates/{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0-dev\"\nedition = \"2024\"\n\n\
                     [dependencies]\n{dependencies}"
                ),
            );
            self.write(&format!("crates/{name}/src/lib.rs"), "//! A package.\n");
        }
        self.write("Cargo.lock", LOCK);
        self.write(
            ".cargo/config.toml",
            "[alias]\nxtask = \"run --package xtask --\"\n",
        );
        self.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.98.0\"\n");
        let commit = self.commit("workspace");
        self.push_main();
        commit
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

const ROOT_MANIFEST: &str = "[workspace]
members = [\"crates/app\", \"crates/lib\", \"crates/other\"]
resolver = \"3\"

[workspace.dependencies]
lib = { path = \"crates/lib\", version = \"0.1.0-dev\" }
rand = \"0.9\"
serde = { version = \"1.0\", features = [\"derive\"] }

[profile.dev]
debug = 0
";

const LOCK: &str = "# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = \"app\"
version = \"0.1.0-dev\"
dependencies = [
 \"lib\",
 \"serde\",
]

[[package]]
name = \"lib\"
version = \"0.1.0-dev\"

[[package]]
name = \"other\"
version = \"0.1.0-dev\"
dependencies = [
 \"rand\",
]

[[package]]
name = \"rand\"
version = \"0.9.0\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"
checksum = \"1111111111111111111111111111111111111111111111111111111111111111\"

[[package]]
name = \"serde\"
version = \"1.0.0\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"
checksum = \"2222222222222222222222222222222222222222222222222222222222222222\"
";
