#![allow(dead_code)]
pub mod pty;
pub mod registry;
pub mod seed;
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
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
    /// Make the fixture's `rad <subcommand>` touch `rad_started(subcommand)`
    /// and sleep, so a test can interrupt `init` while it runs. `"clean"`
    /// hangs before the removal; `"clean-after"` hangs after it, so the
    /// interruption lands between `rad clean` and the remote's removal.
    pub fn hang_rad(&self, subcommand: &str) {
        fs::write(self.home.join(format!(".test-rad-{subcommand}-hang")), "").unwrap();
    }

    /// Stop making `rad <subcommand>` hang.
    pub fn release_rad(&self, subcommand: &str) {
        fs::remove_file(self.home.join(format!(".test-rad-{subcommand}-hang"))).unwrap();
    }

    pub fn rad_started(&self, subcommand: &str) -> PathBuf {
        self.home.join(format!(".test-rad-{subcommand}-started"))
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
/// `weforge init --json`: the flag is explicitly given, with no prompts.
pub fn init_request() -> weforge::cli::InitRequest {
    weforge::cli::InitRequest {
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
  if [ -f "$HOME/.test-rad-auth-hang" ]; then : > "$HOME/.test-rad-auth-started"; sleep 30; exit 1; fi
  test "$2" = --stdin && test "$3" = --alias || exit 2
  WEFORGE_FIXTURE_ALIAS="$4" {helper} --exact support::profile_child --ignored >/dev/null 2>&1
  exit $?
fi
if [ "$1" = init ]; then
  if [ -f "$HOME/.test-rad-init-hang" ]; then : > "$HOME/.test-rad-init-started"; sleep 30; exit 1; fi
  printf '%s\n' "$@" > "$RAD_HOME/.test-rad-init-args" || exit 1
  WEFORGE_FIXTURE_RAD_INIT=1 exec {helper} --exact support::rad_init_child --ignored --nocapture
fi
if [ "$1" = clean ]; then
  if [ -f "$HOME/.test-rad-clean-hang" ]; then : > "$HOME/.test-rad-clean-started"; sleep 30; exit 1; fi
  id=${{2#rad:}}; nid=$(cat "$RAD_HOME/.test-nid") || exit 1
  if git -C "$RAD_HOME/storage/$id" show-ref --verify --quiet "refs/namespaces/$nid/refs/rad/sigrefs"; then exit 0; fi
  rm -rf "$RAD_HOME/storage/$id"
  if [ -f "$HOME/.test-rad-clean-after-hang" ]; then : > "$HOME/.test-rad-clean-after-started"; sleep 30; exit 1; fi
  exit 0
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

#[test]
#[ignore = "subprocess entrypoint for the fixture's rad init"]
fn rad_init_child() {
    if std::env::var_os("WEFORGE_FIXTURE_RAD_INIT").is_none() {
        return;
    }
    let profile = PathBuf::from(std::env::var_os("RAD_HOME").unwrap());
    let args = fs::read_to_string(profile.join(".test-rad-init-args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    if let Err(message) = fixture_rad_init(&std::env::current_dir().unwrap(), &profile, &args) {
        println!("✗ Error: {message}");
        std::process::exit(1);
    }
}

/// The fixture's `rad init`: the arguments `weforge` passes, and the
/// refusals of rad 1.10.3 that its tests rely on.
fn fixture_rad_init(
    root: &std::path::Path,
    profile: &std::path::Path,
    args: &[&str],
) -> Result<(), String> {
    let mut name = None;
    let mut description = String::new();
    let mut existing = None;
    let (mut public, mut no_confirm, mut seed, mut upstream) = (false, false, true, false);
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        match *arg {
            "--public" => public = true,
            "--name" => name = rest.next().map(|v| (*v).to_owned()),
            "--description" => {
                description = rest.next().map(|v| (*v).to_owned()).unwrap_or_default();
            }
            "--existing" => existing = rest.next().map(|v| (*v).to_owned()),
            "--no-confirm" => no_confirm = true,
            "--no-seed" => seed = false,
            "--set-upstream" | "-u" => upstream = true,
            other => return Err(format!("unexpected argument '{other}' found")),
        }
    }
    if !no_confirm {
        return Err("the fixture's rad init runs only with --no-confirm".into());
    }
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .map_err(|e| e.to_string())
    };
    let url = git(&["config", "--get", "remote.rad.url"])?;
    if url.status.success() {
        return Err(format!(
            "repository is already initialized with remote {}",
            String::from_utf8_lossy(&url.stdout).trim()
        ));
    }
    let Some(rid) = existing else {
        if !public {
            return Err("the fixture's rad init creates only public repositories".into());
        }
        let name = name.ok_or("the fixture's rad init needs --name")?;
        let visibility = radicle::identity::Visibility::Public;
        return rad_init_with(
            root,
            profile,
            profile,
            &name,
            &description,
            visibility,
            seed,
        )
        .map(|_| ());
    };
    let id = rid.trim_start_matches("rad:");
    if !profile.join("storage").join(id).is_dir() {
        return Err(format!("repository {rid} was not found in storage"));
    }
    let nid = fs::read_to_string(profile.join(".test-nid")).map_err(|e| e.to_string())?;
    let mut settings = vec![
        ("remote.rad.url".to_owned(), format!("rad://{id}")),
        (
            "remote.rad.pushurl".to_owned(),
            format!("rad://{id}/{}", nid.trim()),
        ),
    ];
    if upstream {
        let head = git(&["symbolic-ref", "--short", "HEAD"])?;
        let branch = String::from_utf8_lossy(&head.stdout).trim().to_owned();
        settings.push(("push.default".into(), "upstream".into()));
        settings.push((format!("branch.{branch}.remote"), "rad".into()));
        settings.push((
            format!("branch.{branch}.merge"),
            format!("refs/heads/{branch}"),
        ));
    }
    for (key, value) in settings {
        if !git(&["config", &key, &value])?.status.success() {
            return Err(format!("git config {key} failed"));
        }
    }
    for refspec in [
        "+refs/heads/*:refs/remotes/rad/*",
        "+refs/tags/*:refs/remotes/rad/tags/*",
    ] {
        if !git(&["config", "--add", "remote.rad.fetch", refspec])?
            .status
            .success()
        {
            return Err("git config remote.rad.fetch failed".into());
        }
    }
    Ok(())
}

/// An independently initialized project; native tools remain isolated in Fixture.
pub fn independent(f: &Fixture, committed: bool) -> PathBuf {
    independent_at(f, "my-project", committed)
}

pub fn independent_at(f: &Fixture, name: &str, committed: bool) -> PathBuf {
    let path = f.parent.join(name);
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

/// What `rad init` does to create a repository, run in-process: the
/// identity document and storage through `radicle::rad::init`, the seeding
/// policy unless `seed` is false (`--no-seed`), and the upstream of the
/// current branch, as rad 1.10.3 sets it. `signer` is the profile whose key
/// becomes the delegate; `profile` is the profile whose storage receives it.
/// Returns the RID.
pub fn rad_init_with(
    root: &std::path::Path,
    profile: &std::path::Path,
    signer: &std::path::Path,
    name: &str,
    description: &str,
    visibility: radicle::identity::Visibility,
    seed: bool,
) -> Result<String, String> {
    use radicle::{crypto::ssh::Keystore, profile::Home, storage::git::Storage};
    let home = Home::load(profile).map_err(|e| e.to_string())?;
    let signer_home = Home::load(signer).map_err(|e| e.to_string())?;
    let passphrase = std::env::var("RAD_PASSPHRASE").ok().map(Into::into);
    let key = radicle::crypto::SigningKey::load(&Keystore::new(&signer_home.keys()), passphrase)
        .map_err(|e| e.to_string())?;
    let alias = radicle::profile::Config::load(&signer_home.config())
        .map_err(|e| e.to_string())?
        .alias()
        .clone();
    let storage = Storage::open(
        home.storage(),
        radicle::git::UserInfo {
            alias,
            key: *radicle::crypto::Signer::public_key(&key),
        },
    )
    .map_err(|e| e.to_string())?;
    let repo = radicle::git::raw::Repository::open(root).map_err(|e| e.to_string())?;
    let branch = repo
        .head()
        .map_err(|e| e.to_string())?
        .shorthand()
        .map_err(|e| e.to_string())?
        .to_owned();
    let (rid, _, _) = radicle::rad::init(
        &repo,
        name.parse().map_err(|e| format!("{e}"))?,
        description,
        radicle::git::fmt::RefString::try_from(branch.as_str()).map_err(|e| e.to_string())?,
        visibility,
        &key,
        &storage,
    )
    .map_err(|e| e.to_string())?;
    if seed {
        home.policies_mut()
            .map_err(|e| e.to_string())?
            .seed(&rid, radicle::node::policy::Scope::All)
            .map_err(|e| e.to_string())?;
    }
    for (key, value) in [
        (format!("branch.{branch}.remote"), "rad".to_owned()),
        (
            format!("branch.{branch}.merge"),
            format!("refs/heads/{branch}"),
        ),
        ("push.default".to_owned(), "upstream".to_owned()),
    ] {
        let status = Command::new("git")
            .current_dir(root)
            .args(["config", &key, &value])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("git config {key} failed"));
        }
    }
    Ok(rid.to_string())
}

/// A Radicle repository made from the Git repository at `root`, named after
/// its directory, in `profile`'s storage with `signer`'s key as delegate.
pub fn stored_project(
    root: &std::path::Path,
    profile: &std::path::Path,
    signer: &std::path::Path,
    visibility: radicle::identity::Visibility,
    seed: bool,
) -> String {
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    rad_init_with(root, profile, signer, &name, "", visibility, seed).unwrap()
}

/// Reduce the stored repository to what an interrupted `rad init` leaves
/// after it has written the identity document and before it signs the refs:
/// `nid`'s signed refs and the `main` branch refs where present go; the identity stays. (Observed with rad
/// 1.10.3: `rad init` then refuses the directory with `attempt to
/// reinitialize`, `rad init --existing` sets only the remote, and `git push
/// rad` answers `remote repository … not found`.)
pub fn remove_signed_refs(profile: &std::path::Path, rid: &str, nid: &str) {
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    for reference in [
        format!("refs/namespaces/{nid}/refs/rad/sigrefs"),
        format!("refs/namespaces/{nid}/refs/heads/main"),
        "refs/heads/main".to_owned(),
    ] {
        // A ref that is not there is not an error: the branch may be named
        // otherwise, and this helper is about the signed refs.
        let _ = Command::new("git")
            .current_dir(&storage)
            .args(["update-ref", "-d", &reference])
            .status();
    }
}

/// Damage an established repository: its identity refs go, this identity's
/// signed refs stay. Not a state `rad init` leaves; what `init` must leave
/// alone.
pub fn remove_identity_refs(profile: &std::path::Path, rid: &str, nid: &str) {
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    for reference in [
        "refs/rad/id".to_owned(),
        format!("refs/namespaces/{nid}/refs/rad/id"),
        format!("refs/namespaces/{nid}/refs/rad/root"),
    ] {
        assert!(
            Command::new("git")
                .current_dir(&storage)
                .args(["update-ref", "-d", &reference])
                .status()
                .unwrap()
                .success(),
            "{reference}"
        );
    }
}

/// Replace the stored repository by what an interrupted `rad init` leaves
/// when it was killed inside `Repository::create`: a bare Git directory at
/// the RID's path with no identity document.
pub fn empty_storage_directory(profile: &std::path::Path, rid: &str) {
    let storage = profile.join("storage").join(rid.trim_start_matches("rad:"));
    if storage.exists() {
        fs::remove_dir_all(&storage).unwrap();
    }
    assert!(
        Command::new("git")
            .args(["init", "-q", "--bare", storage.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
}

pub fn create_native_profile(
    path: &Path,
    alias: &str,
    passphrase: Option<&str>,
) -> weforge::radicle::ProfileInfo {
    create_profile(path, alias, passphrase)
}

pub fn executable(path: &Path, body: &str) {
    script(path, body);
}

// Override node lifecycle while retaining the fixture's auth/link contract.
pub fn node_tool(path: &Path, body: &str) {
    let base = rad_fixture_script();
    executable(
        path,
        &format!("if [ \"$1\" = init ] || [ \"$1\" = auth ]; then\n{base}\nfi\n{body}"),
    );
}

pub fn complete_tool_path(temp: &TempDir) -> std::ffi::OsString {
    let bin = temp.path().join("complete-tools");
    fs::create_dir(&bin).unwrap();
    executable(&bin.join("rad"), &rad_fixture_script());
    executable(&bin.join("radicle-node"), "echo 'radicle-node 1.10.3'");
    executable(&bin.join("git-remote-rad"), "echo 'git-remote-rad 1.10.3'");
    artifact_tools(&bin);
    std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap()
}

/// The local environment as automation asks for it with a new identity.
pub fn local_request() -> weforge::local::LocalRequest {
    weforge::local::LocalRequest {
        alias: Some("alice".into()),
        json: true,
        ..Default::default()
    }
}

impl Fixture {
    /// Point the built command's registry configuration at `config`.
    pub fn use_registry(&self, config: &RegistryConfig) {
        fs::write(
            self.registry_config(),
            serde_json::json!({
                "version": 1,
                "url": config.url(),
                "seed_nid": config.seed_nid(),
                "seed_address": config.seed_address(),
            })
            .to_string(),
        )
        .unwrap();
    }
}
