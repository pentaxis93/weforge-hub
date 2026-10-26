//! Temporary Git repositories for the tests of the commands that read
//! history. They never read this repository's `.git`: ops runs the tests
//! from a `git archive`, which has none.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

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
    agent: Option<Agent>,
}

/// A running `ssh-agent`, killed when dropped.
struct Agent {
    child: Child,
    socket: PathBuf,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
            agent: None,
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
        let key = repo.directory.join("keys").join("signer");
        generate_key(&key);
        repo.git(&["config", "gpg.format", "ssh"]);
        repo.git(&[
            "config",
            "user.signingKey",
            key.to_str().expect("UTF-8 path"),
        ]);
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

    /// A handle on the work tree. Its commands reach the repository's
    /// agent, or none: never the one the host's environment names.
    pub(crate) fn handle(&self) -> Git {
        Git::new(&self.work).with_env("SSH_AUTH_SOCK", self.agent_socket().as_os_str())
    }

    /// The socket of the repository's agent; where it would be, when none
    /// runs, so that nothing listens there.
    fn agent_socket(&self) -> PathBuf {
        self.agent.as_ref().map_or_else(
            || self.directory.join("agent.sock"),
            |agent| agent.socket.clone(),
        )
    }

    /// Start an `ssh-agent` holding the signer's key and have Git sign with
    /// it, as it signs with the Radicle key: `user.signingKey` becomes
    /// `key::` and the public line, which this returns. The agent stops when
    /// the repository is dropped.
    pub(crate) fn agent(&mut self) -> String {
        assert!(self.agent.is_none(), "the agent is already running");
        let socket = self.directory.join("agent.sock");
        let child = Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(&socket)
            .stdout(Stdio::null())
            .spawn()
            .expect("run ssh-agent");
        self.agent = Some(Agent { child, socket });
        let socket = self.agent_socket();
        let started = Instant::now();
        while !socket.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "ssh-agent made no socket"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let key = self.directory.join("keys").join("signer");
        let status = Command::new("ssh-add")
            .arg("-q")
            .arg(&key)
            .env("SSH_AUTH_SOCK", &socket)
            .status()
            .expect("run ssh-add");
        assert!(status.success(), "ssh-add failed with {status}");
        let public = self.public_key();
        self.git(&["config", "user.signingKey", &format!("key::{public}")]);
        public
    }

    /// Run `git` in the work tree, which must succeed; its trimmed stdout.
    pub(crate) fn git(&self, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&self.work)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("SSH_AUTH_SOCK", self.agent_socket())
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

    /// Set the workspace's version in the root manifest.
    pub(crate) fn set_version(&self, version: &str) {
        let text = fs::read_to_string(self.work.join("Cargo.toml")).expect("read the manifest");
        let line = text
            .lines()
            .find(|line| line.starts_with("version = "))
            .expect("a version line")
            .to_owned();
        self.replace("Cargo.toml", &line, &format!("version = \"{version}\""));
    }

    /// Commit everything; the new commit's ID.
    pub(crate) fn commit(&self, message: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// An annotated tag signed with the listed key.
    pub(crate) fn tag(&self, name: &str, commit: &str) {
        self.git(&[
            "tag",
            "--annotate",
            "--sign",
            "--message",
            name,
            name,
            commit,
        ]);
    }

    /// An annotated tag with no signature.
    pub(crate) fn unsigned_tag(&self, name: &str, commit: &str) {
        self.git(&["tag", "--annotate", "--message", name, name, commit]);
    }

    /// An annotated tag signed with the private key at `key`.
    pub(crate) fn tag_with(&self, name: &str, commit: &str, key: &Path) {
        let setting = format!("user.signingKey={}", key.to_str().expect("UTF-8 path"));
        self.git(&[
            "-c",
            &setting,
            "tag",
            "--annotate",
            "--sign",
            "--message",
            name,
            name,
            commit,
        ]);
    }

    /// An annotated tag with a PGP signature, made by a stand-in
    /// `gpg.program` that signs with a fixed block and reports every
    /// signature good: a verifier that would accept it, were it asked.
    /// The program stays configured in the repository.
    pub(crate) fn pgp_tag(&self, name: &str, commit: &str) {
        use std::os::unix::fs::PermissionsExt;
        let program = self.directory.join("keys").join("gpg");
        fs::write(
            &program,
            "#!/bin/sh\n\
             case \"$*\" in\n\
             *--verify*)\n\
             echo '[GNUPG:] NEWSIG'\n\
             echo '[GNUPG:] GOODSIG 0000000000000000 stand-in'\n\
             echo '[GNUPG:] VALIDSIG 0000000000000000 2026-01-01 1767225600 0 4 0 1 8 00 0000000000000000'\n\
             ;;\n\
             *)\n\
             cat >/dev/null\n\
             echo '[GNUPG:] SIG_CREATED D 1 8 00 1767225600 0000000000000000' >&2\n\
             printf -- '-----BEGIN PGP SIGNATURE-----\\n\\nc3RhbmQtaW4=\\n-----END PGP SIGNATURE-----\\n'\n\
             ;;\n\
             esac\n",
        )
        .expect("write the stand-in");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("make it run");
        self.git(&[
            "config",
            "gpg.program",
            program.to_str().expect("UTF-8 path"),
        ]);
        self.git(&[
            "-c",
            "gpg.format=openpgp",
            "-c",
            "user.signingKey=stand-in",
            "tag",
            "--annotate",
            "--sign",
            "--message",
            name,
            name,
            commit,
        ]);
    }

    /// The public line, key type and key, of the signer the workspace's
    /// install script lists and [`Repo::tag`] signs with.
    pub(crate) fn public_key(&self) -> String {
        public_line(&self.directory.join("keys").join("signer"))
    }

    /// The private key of a signer the install script does not list,
    /// generated on first use.
    pub(crate) fn stranger_key_path(&self) -> PathBuf {
        let key = self.directory.join("keys").join("stranger");
        if !key.exists() {
            generate_key(&key);
        }
        key
    }

    /// The public line of [`Repo::stranger_key_path`]'s key.
    pub(crate) fn stranger_key(&self) -> String {
        public_line(&self.stranger_key_path())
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

    /// A workspace of two packages at `0.1.0-dev`, which both inherit from
    /// the root manifest: `app`, which builds from `lib`, and `lib`; a
    /// `README.md`; and `release/install.sh`, which lists the signing key as
    /// the one that signs releases. Committed and pushed as `main`.
    pub(crate) fn workspace(&self) -> String {
        self.write("Cargo.toml", ROOT_MANIFEST);
        for (name, dependencies) in [("app", "lib.workspace = true\n"), ("lib", "")] {
            self.write(
                &format!("crates/{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion.workspace = true\n\
                     edition.workspace = true\n\n[dependencies]\n{dependencies}"
                ),
            );
            self.write(&format!("crates/{name}/src/lib.rs"), "//! A package.\n");
        }
        self.write("README.md", "A workspace.\n");
        self.write(
            "release/install.sh",
            &format!(
                "#!/bin/sh\nallowed_signers() {{\n  cat <<'EOF'\n# BEGIN allowed signers\n\
                 # signer\nweforge {}\n# END allowed signers\nEOF\n}}\n",
                self.public_key()
            ),
        );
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

/// An ed25519 key pair at `key` and `key.pub`, with no passphrase.
fn generate_key(key: &Path) {
    fs::create_dir_all(key.parent().expect("a parent")).expect("create the key directory");
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(key)
        .status()
        .expect("run ssh-keygen");
    assert!(status.success(), "ssh-keygen failed with {status}");
}

/// The `ssh-ed25519 AAAA...` fields of the public key beside `key`.
fn public_line(key: &Path) -> String {
    let line = fs::read_to_string(key.with_extension("pub")).expect("read the public key");
    line.split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

const ROOT_MANIFEST: &str = "[workspace]
members = [\"crates/app\", \"crates/lib\"]
resolver = \"3\"

[workspace.package]
version = \"0.1.0-dev\"
edition = \"2024\"

[workspace.dependencies]
lib = { path = \"crates/lib\" }

[profile.dev]
debug = 0
";
