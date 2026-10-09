use crate::{
    process::Processes,
    registry::{self, config::RegistryConfig},
    report::Error,
    state,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes-or-no choices, each its own flag"
)]
pub struct Environment {
    pub cwd: PathBuf,
    pub(crate) home: PathBuf,
    pub processes: Processes,
    pub interactive: bool,
    pub(crate) automated: bool,
    pub passphrase_present: bool,
    pub passphrase: Option<String>,
    pub host: Option<crate::platform::Host>,
    /// Inline registry configuration; it takes precedence over the file.
    pub registry: Option<RegistryConfig>,
    /// The `WEFORGE_REGISTRY_CONFIG` override file.
    pub registry_config_path: Option<PathBuf>,
    /// Whether the retired `WEFORGE_DEV_SEED_CONFIG` is set.
    pub retired_seed_config: bool,
    pub seed_timeout: Duration,
    /// How long a toolchain change waits for another `WeForge` process's.
    pub toolchain_wait: Duration,
    /// How long `init` waits for the artifact daemon to answer.
    pub artifact_wait: Duration,
}
impl Environment {
    /// Explicit HOME and child environment keep library callers/test fixtures isolated.
    #[must_use]
    pub fn new(cwd: PathBuf, home: PathBuf) -> Self {
        Self {
            processes: Processes::new(&home),
            cwd,
            home,
            interactive: false,
            automated: true,
            passphrase_present: false,
            passphrase: None,
            host: None,
            registry: None,
            registry_config_path: None,
            retired_seed_config: false,
            seed_timeout: registry::config::DEFAULT_TIMEOUT,
            toolchain_wait: Duration::from_secs(600),
            artifact_wait: Duration::from_secs(20),
        }
    }
}

pub(crate) fn detect_host(cwd: &Path, env: &Environment) -> Result<crate::platform::Host, Error> {
    if let Some(host) = &env.host {
        return Ok(host.clone());
    }
    let proc_version = fs::read_to_string("/proc/version").unwrap_or_default();
    let lower = proc_version.to_ascii_lowercase();
    let is_wsl = lower.contains("microsoft");
    let os_release = if cfg!(target_os = "macos") {
        let output = env.processes.execute(
            cwd,
            "sw_vers",
            &["-productVersion"],
            std::time::Duration::from_secs(10),
        )?;
        output.stdout
    } else {
        fs::read_to_string("/etc/os-release").unwrap_or_default()
    };
    let wsl_version = is_wsl
        .then(|| {
            env.processes.execute(
                cwd,
                "wsl.exe",
                &["--version"],
                std::time::Duration::from_secs(10),
            )
        })
        .and_then(Result::ok)
        .filter(|output| output.status.success())
        .map(|output| output.stdout);
    let filesystem = if is_wsl {
        env.processes
            .execute(
                cwd,
                "stat",
                &["-f", "-c", "%T", "--", "."],
                std::time::Duration::from_secs(10),
            )
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout.trim().to_ascii_lowercase())
            .unwrap_or_default()
    } else {
        "native".into()
    };
    let systemd_version = if !is_wsl {
        Some("not-wsl".into())
    } else if Path::new("/run/systemd/system").is_dir() {
        env.processes
            .execute(
                cwd,
                "systemctl",
                &["--version"],
                std::time::Duration::from_secs(10),
            )
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
    } else {
        None
    };
    let facts = crate::platform::Facts {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        os_release,
        proc_version,
        wsl_version,
        filesystem,
        systemd_version,
    };
    crate::platform::detect(&facts)
}

pub(crate) fn profile_path(env: &Environment) -> PathBuf {
    env.processes
        .variables
        .get(std::ffi::OsStr::new("RAD_HOME"))
        .map_or_else(|| env.home.join(".radicle"), PathBuf::from)
}

pub(crate) fn prompt(env: &Environment, message: &str) -> Result<String, Error> {
    prompt_raw(env, message).map(|answer| answer.trim().to_owned())
}

fn prompt_raw(env: &Environment, message: &str) -> Result<String, Error> {
    conventions::output::stderr(message).map_err(|e| state::io_error(&e))?;
    let mut answer = Vec::new();
    loop {
        env.processes.check_cancelled()?;
        let stdin = std::io::stdin();
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        match rustix::event::poll(
            &mut [rustix::event::PollFd::new(
                &stdin,
                rustix::event::PollFlags::IN,
            )],
            Some(&timeout),
        ) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            Err(e) => return Err(state::errno_error(e)),
        }
        let mut byte = [0];
        // Read the descriptor directly: Stdin buffers ahead, which would make
        // poll miss an alias line already buffered after the visibility answer.
        let count = match rustix::io::read(&stdin, &mut byte) {
            Ok(count) => count,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(state::errno_error(e)),
        };
        if count == 0 {
            return Err(Error::new(
                crate::report::ErrorCode::InvalidInput,
                "Terminal input ended before a choice was supplied.",
            ));
        }
        if byte[0] == b'\n' {
            break;
        }
        answer.push(byte[0]);
    }
    String::from_utf8(answer).map_err(|_| {
        Error::new(
            crate::report::ErrorCode::InvalidInput,
            "Terminal input is not UTF-8.",
        )
    })
}

pub(crate) fn prompt_confirmed_passphrase(env: &Environment) -> Result<String, Error> {
    let first = hidden_prompt(env, "Enter key passphrase: ")?;
    let second = hidden_prompt(env, "Confirm key passphrase: ")?;
    if first.is_empty() {
        return Err(Error::new(
            crate::report::ErrorCode::CredentialRequired,
            "Protected identity creation requires a nonempty passphrase.",
        ));
    }
    if first != second {
        return Err(Error::new(
            crate::report::ErrorCode::CredentialRequired,
            "The key passphrase confirmation did not match.",
        ));
    }
    Ok(first)
}

fn hidden_prompt(env: &Environment, message: &str) -> Result<String, Error> {
    let stdin = std::io::stdin();
    let original = rustix::termios::tcgetattr(&stdin).map_err(state::errno_error)?;
    let mut hidden = original.clone();
    hidden.local_modes.remove(rustix::termios::LocalModes::ECHO);
    rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &hidden)
        .map_err(state::errno_error)?;
    let answer = prompt_raw(env, message);
    let restore =
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &original);
    let _ = conventions::output::stderr("\n");
    restore.map_err(state::errno_error)?;
    answer
}
