#![allow(dead_code)]
pub mod pty;
pub mod registry;
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;
use weforge::{cli::SetupRequest, registry::config::RegistryConfig, setup::Environment};

/// A closed loopback registry: no test reaches the production seed by omission.
pub const FIXTURE_REGISTRY_URL: &str = "http://127.0.0.1:9/registry/v1";
pub const FIXTURE_SEED_ADDRESS: &str = "127.0.0.1:8776";

pub fn fixture_registry() -> RegistryConfig {
    RegistryConfig::new(
        FIXTURE_REGISTRY_URL,
        registry::RECEIVER_NID,
        FIXTURE_SEED_ADDRESS,
    )
    .unwrap()
}
pub struct Fixture {
    pub temp: TempDir,
    pub home: PathBuf,
    pub parent: PathBuf,
    pub tool_path: OsString,
}
impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let parent = temp.path().join("work");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&parent).unwrap();
        let bin = temp.path().join("weforge-tools");
        fs::create_dir(&bin).unwrap();
        radicle_tools(&bin);
        artifact_tools(&bin);
        script(&bin.join("systemctl"), &systemctl_script(true));
        let tool_path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        fs::write(
            temp.path().join("registry.json"),
            serde_json::json!({
                "version": 1,
                "url": FIXTURE_REGISTRY_URL,
                "seed_nid": registry::RECEIVER_NID,
                "seed_address": FIXTURE_SEED_ADDRESS,
            })
            .to_string(),
        )
        .unwrap();
        Self {
            temp,
            home,
            parent,
            tool_path,
        }
    }
    pub fn env(&self) -> Environment {
        let mut env = Environment::new(self.parent.clone(), self.home.clone());
        env.processes
            .variables
            .insert("PATH".into(), self.tool_path.clone());
        env.registry = Some(fixture_registry());
        env
    }
    pub fn registry_config(&self) -> PathBuf {
        self.temp.path().join("registry.json")
    }
    /// Public setup then stops with `missing-prerequisite` before any effect.
    pub fn without_registry(&self) {
        fs::remove_file(self.registry_config()).unwrap();
    }
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_weforge"));
        cmd.env_clear()
            .env("PATH", &self.tool_path)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("RAD_HOME", self.home.join(".radicle"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("WEFORGE_REGISTRY_CONFIG", self.registry_config())
            .current_dir(&self.parent)
            .stdin(std::process::Stdio::null());
        cmd
    }
    pub fn cli(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }
    pub fn journal(&self) -> PathBuf {
        let root = if cfg!(target_os = "macos") {
            self.home
                .join("Library/Application Support/WeForge/operations")
        } else {
            self.home.join(".local/state/weforge/operations")
        };
        let dirs: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(dirs.len(), 1);
        dirs[0].join("operation.json")
    }
    pub fn state(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.journal()).unwrap()).unwrap()
    }
    pub fn git(&self, cwd: &std::path::Path, args: &[&str]) -> Output {
        Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap()
    }
}

pub fn script(path: &std::path::Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Marks a fake artifact daemon as running for the profile in `$RAD_HOME`.
pub const ARTIFACT_RUNNING: &str = ".weforge-test-artifact-running";

/// The fixture's user service manager. Activation marks the node running
/// and, like the runner, the artifact daemon too unless told otherwise.
pub fn systemctl_script(runner_starts_artifact_daemon: bool) -> String {
    let artifact = if runner_starts_artifact_daemon {
        format!(" : > \"$RAD_HOME/{ARTIFACT_RUNNING}\";")
    } else {
        String::new()
    };
    format!(
        r#"case "$*" in
  *show-environment*) exit 0;;
  *daemon-reload*) exit 0;;
  *enable*--now*) : > "$RAD_HOME/.weforge-test-node-running";{artifact} exit 0;;
  *is-active*) test -f "$RAD_HOME/.weforge-test-node-running";;
  *) exit 0;;
esac"#
    )
}

/// A fake `rad-artifact` or `rad-artifact-node` answering like `version`.
/// The daemon marks `$RAD_HOME/ARTIFACT_RUNNING` and exits; `node status`
/// reads the mark and `node stop` removes it.
pub fn artifact_script(name: &str, version: &str) -> String {
    let body = match name {
        "rad-artifact" => format!(
            r#"if [ "$1" = --version ]; then echo 'radicle-artifact {version}'; exit 0; fi
if [ "$1" = node ] && [ "$2" = status ]; then test -f "$RAD_HOME/{ARTIFACT_RUNNING}"; exit $?; fi
if [ "$1" = node ] && [ "$2" = stop ]; then rm -f "$RAD_HOME/{ARTIFACT_RUNNING}"; exit 0; fi
exit 1"#
        ),
        "rad-artifact-node" => format!(
            r#"if [ "$1" = --version ]; then echo 'rad-artifact-node {version}'; exit 0; fi
: > "$RAD_HOME/{ARTIFACT_RUNNING}""#
        ),
        other => panic!("no fake for {other}"),
    };
    format!("#!/bin/sh\n{body}\n")
}

pub fn artifact_tools_at(dir: &std::path::Path, version: &str) {
    for name in ["rad-artifact", "rad-artifact-node"] {
        fs::write(dir.join(name), artifact_script(name, version)).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
}

/// The accepted fake pair.
pub fn artifact_tools(dir: &std::path::Path) {
    artifact_tools_at(dir, "0.20.0");
}

/// Fake Radicle 1.10.3 commands; Git and OpenSSH come from the system.
pub fn radicle_tools(dir: &std::path::Path) {
    fs::create_dir_all(dir).unwrap();
    script(&dir.join("rad"), &rad_fixture_script());
    script(&dir.join("radicle-node"), "echo 'radicle-node 1.10.3'");
    script(&dir.join("git-remote-rad"), "echo 'git-remote-rad 1.10.3'");
}
pub fn request() -> SetupRequest {
    SetupRequest {
        name: Some("my-project".into()),
        private: Some(true),
        alias: Some("alice".into()),
        json: true,
        ..Default::default()
    }
}
pub fn json(out: &Output, exit: i32, code: &str) -> serde_json::Value {
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("one final JSON object");
    assert_eq!(value["error"]["code"], code, "{out:?}");
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    value
}

/// The report of a command that `signal` interrupted: the `interrupted`
/// report on stdout, and a wait status that says the signal ended it.
pub fn interrupted_json(
    out: &Output,
    signal: test_fixture::conformance::Signal,
) -> serde_json::Value {
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("one final JSON object");
    assert_eq!(value["error"]["code"], "interrupted", "{out:?}");
    test_fixture::conformance::assert_ended_by(out.status, signal);
    value
}

/// Real terminal transport; all filesystem and environment effects stay in Fixture.
pub fn terminal(f: &Fixture, args: &[&str], input: &[u8]) -> (i32, String) {
    terminal_steps(f, args, &[("", input)])
}

pub fn terminal_steps(f: &Fixture, args: &[&str], steps: &[(&str, &[u8])]) -> (i32, String) {
    let mut command = f.command();
    command.args(args);
    pty::run(command, steps, std::time::Duration::from_secs(30))
}

pub fn git_wrapper(f: &Fixture, body: &str) -> Environment {
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let bin = f.temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(
        bin.join("git"),
        format!("#!/bin/sh\n{body}\nexec \"$REAL_GIT\" \"$@\"\n"),
    )
    .unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut env = f.env();
    env.processes
        .variables
        .insert("REAL_GIT".into(), real_git.into_os_string());
    env.processes.variables.insert(
        "PATH".into(),
        std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(
                env.processes
                    .variables
                    .get(std::ffi::OsStr::new("PATH"))
                    .unwrap(),
            )),
        )
        .unwrap(),
    );
    env
}

// External CLI double: native profile/storage types stay real, authentication and
// working-copy CLI compatibility are exercised separately in tests/native.rs.
pub fn create_profile(
    path: &std::path::Path,
    alias: &str,
    passphrase: Option<&str>,
) -> weforge::radicle::ProfileInfo {
    use std::io::Read;
    let mut seed = [0; 32];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut seed)
        .unwrap();
    let home = radicle::profile::Home::new(path).unwrap();
    let profile = radicle::Profile::init(
        home,
        alias.parse().unwrap(),
        passphrase.map(|s| s.to_owned().into()),
        radicle::crypto::Seed::new(seed),
    )
    .unwrap();
    fs::write(path.join(".test-nid"), profile.public_key.to_string()).unwrap();
    weforge::radicle::inspect_profile(path, passphrase)
        .unwrap()
        .ready()
        .unwrap()
}

pub fn rad_fixture_script() -> String {
    let helper = weforge::report::shell_quote(std::env::current_exe().unwrap().to_str().unwrap());
    format!(
        r#"if [ "$1" = --version ]; then echo 'rad 1.10.3'; exit 0; fi
if [ "$1" = auth ]; then
  test "$2" = --stdin && test "$3" = --alias || exit 2
  WEFORGE_FIXTURE_ALIAS="$4" {helper} --exact support::profile_child --ignored >/dev/null 2>&1
  exit $?
fi
if [ "$1" = init ]; then
  test "$2" = --existing && test "$4" = --no-confirm && test "$5" = --set-upstream || exit 2
  rid="${{3#rad:}}"
  nid=$(cat "$RAD_HOME/.test-nid") || exit 1
  branch=$(git symbolic-ref --short HEAD) || exit 1
  git config remote.rad.url "rad://$rid" &&
  git config remote.rad.pushurl "rad://$rid/$nid" &&
  git config --add remote.rad.fetch '+refs/heads/*:refs/remotes/rad/*' &&
  git config --add remote.rad.fetch '+refs/tags/*:refs/remotes/rad/tags/*' &&
  git config push.default upstream &&
  git config "branch.$branch.remote" rad &&
  git config "branch.$branch.merge" "refs/heads/$branch"
  exit $?
fi
if [ "$1" = node ] && [ "$2" = status ]; then
  test -f "$RAD_HOME/.weforge-test-node-running" || exit 1
  cat "$RAD_HOME/.test-nid"; exit $?
fi
if [ "$1" = node ] && [ "$2" = start ]; then : > "$RAD_HOME/.weforge-test-node-running"; exit 0; fi
exit 1"#
    )
}

#[test]
#[ignore = "subprocess entrypoint for isolated fixture profile creation"]
fn profile_child() {
    use std::io::Read;
    if std::env::var_os("WEFORGE_AGENT_LOAD").is_some() {
        let mut passphrase = String::new();
        std::io::stdin().read_to_string(&mut passphrase).unwrap();
        let home =
            radicle::profile::Home::load(PathBuf::from(std::env::var_os("RAD_HOME").unwrap()))
                .unwrap();
        let key = radicle::crypto::SigningKey::load(
            &radicle::crypto::ssh::Keystore::new(&home.keys()),
            Some(passphrase.into()),
        )
        .unwrap();
        radicle::crypto::ssh::agent::Agent::connect()
            .unwrap()
            .register(&key)
            .unwrap();
        return;
    }
    let Ok(alias) = std::env::var("WEFORGE_FIXTURE_ALIAS") else {
        return;
    };
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let passphrase = input.strip_suffix('\n').unwrap_or(&input);
    create_profile(
        &PathBuf::from(std::env::var_os("RAD_HOME").unwrap()),
        &alias,
        (!passphrase.is_empty()).then_some(passphrase),
    );
}

/// An independently initialized project; native tools remain isolated in Fixture.
pub fn independent(f: &Fixture, committed: bool) -> PathBuf {
    let path = f.parent.join("my-project");
    fs::create_dir(&path).unwrap();
    assert!(
        f.git(&path, &["init", "--template=", "--initial-branch=topic"])
            .status
            .success()
    );
    assert!(
        f.git(&path, &["config", "user.name", "Project Owner"])
            .status
            .success()
    );
    assert!(
        f.git(&path, &["config", "user.email", "owner@example.test"])
            .status
            .success()
    );
    // Git may leave background auto-maintenance running after a fixture commit.
    // Keep snapshot assertions about setup effects deterministic.
    assert!(
        f.git(&path, &["config", "maintenance.auto", "false"])
            .status
            .success()
    );
    fs::write(path.join("user.txt"), "original\n").unwrap();
    assert!(f.git(&path, &["add", "user.txt"]).status.success());
    if committed {
        assert!(
            f.git(&path, &["commit", "-m", "User history"])
                .status
                .success()
        );
    }
    fs::write(path.join("user.txt"), "dirty work\n").unwrap();
    fs::create_dir(path.join("sub")).unwrap();
    path
}
pub fn adoption_request() -> SetupRequest {
    SetupRequest {
        name: None,
        no_update_existing: Some(true),
        ..request()
    }
}

/// Byte/mode/link snapshot: rejection must preserve repository, index, config and setup state.
pub fn snapshot(path: &std::path::Path) -> std::collections::BTreeMap<PathBuf, (u32, Vec<u8>)> {
    fn visit(
        root: &std::path::Path,
        path: &std::path::Path,
        out: &mut std::collections::BTreeMap<PathBuf, (u32, Vec<u8>)>,
    ) {
        let m = fs::symlink_metadata(path)
            .unwrap_or_else(|e| panic!("snapshot {}: {e}", path.display()));
        let bytes = if m.file_type().is_symlink() {
            use std::os::unix::ffi::OsStrExt;
            fs::read_link(path).unwrap().as_os_str().as_bytes().to_vec()
        } else if m.is_file() {
            fs::read(path).unwrap()
        } else {
            vec![]
        };
        out.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            (m.permissions().mode(), bytes),
        );
        if m.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), out);
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    visit(path, path, &mut out);
    out
}
