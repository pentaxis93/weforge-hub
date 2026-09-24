#![allow(dead_code)]
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;
use weforge::{cli::Request, setup::Environment};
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
        script(&bin.join("rad"), &rad_fixture_script());
        script(&bin.join("radicle-node"), "echo 'radicle-node 1.10.3'");
        script(&bin.join("git-remote-rad"), "echo 'git-remote-rad 1.10.3'");
        script(
            &bin.join("systemctl"),
            r#"case "$*" in
  *show-environment*) exit 0;;
  *daemon-reload*) exit 0;;
  *enable*--now*) : > "$RAD_HOME/.weforge-test-node-running"; exit 0;;
  *is-active*) test -f "$RAD_HOME/.weforge-test-node-running";;
  *) exit 0;;
esac"#,
        );
        let tool_path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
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
        env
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

fn script(path: &std::path::Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
pub fn request() -> Request {
    Request {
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

/// Real terminal transport; all filesystem and environment effects stay in Fixture.
pub fn terminal(f: &Fixture, args: &[&str], input: &[u8]) -> (i32, String) {
    use std::{
        io::{Read, Write},
        os::fd::FromRawFd,
        time::{Duration, Instant},
    };
    let (mut master, mut slave) = (0, 0);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut reader = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
    assert_eq!(
        unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
    let mut child = f
        .command()
        .args(args)
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    reader.write_all(input).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut result = Vec::new();
    loop {
        let mut bytes = [0; 4096];
        if let Ok(n) = reader.read(&mut bytes) {
            result.extend_from_slice(&bytes[..n]);
        }
        if let Some(status) = child.try_wait().unwrap() {
            while let Ok(n) = reader.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                result.extend_from_slice(&bytes[..n]);
            }
            return (status.code().unwrap(), String::from_utf8(result).unwrap());
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "terminal command did not finish: {}",
                String::from_utf8_lossy(&result)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn terminal_steps(f: &Fixture, args: &[&str], steps: &[(&str, &[u8])]) -> (i32, String) {
    use std::{
        io::{Read, Write},
        os::fd::FromRawFd,
        time::{Duration, Instant},
    };
    let (mut master, mut slave) = (0, 0);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut stream = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
    assert_eq!(
        unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
    let mut child = f
        .command()
        .args(args)
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut result = Vec::new();
    let mut next = 0;
    loop {
        let mut bytes = [0; 4096];
        if let Ok(n) = stream.read(&mut bytes) {
            result.extend_from_slice(&bytes[..n]);
        }
        if next < steps.len() && String::from_utf8_lossy(&result).contains(steps[next].0) {
            stream.write_all(steps[next].1).unwrap();
            next += 1;
        }
        if let Some(status) = child.try_wait().unwrap() {
            while let Ok(n) = stream.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                result.extend_from_slice(&bytes[..n]);
            }
            return (status.code().unwrap(), String::from_utf8(result).unwrap());
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "terminal command did not finish: {}",
                String::from_utf8_lossy(&result)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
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
            .register(&key, "disposable-test".into())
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
pub fn adoption_request() -> Request {
    Request {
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
