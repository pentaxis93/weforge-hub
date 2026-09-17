use crate::report::SetupError;

mod linux;
mod macos;
mod wsl;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    LinuxApt,
    MacOs,
    Wsl2,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Architecture {
    X86_64,
    Aarch64,
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub os: String,
    pub arch: String,
    pub os_release: String,
    pub proc_version: String,
    pub wsl_version: Option<String>,
    pub filesystem: String,
    pub systemd_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub platform: Platform,
    pub architecture: Architecture,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub completes_later: bool,
}

pub fn prerequisite_command(
    platform: Platform,
    root: bool,
    automated: bool,
) -> Result<CommandSpec, SetupError> {
    match platform {
        Platform::LinuxApt | Platform::Wsl2 if root => Ok(CommandSpec {
            program: "apt-get".into(),
            args: ["install", "-y", "git", "openssh-client"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            completes_later: false,
        }),
        Platform::LinuxApt | Platform::Wsl2 => {
            let mut args = Vec::new();
            if automated {
                args.push("-n".into());
            }
            args.extend(
                ["apt-get", "install", "-y", "git", "openssh-client"]
                    .into_iter()
                    .map(str::to_owned),
            );
            Ok(CommandSpec {
                program: "sudo".into(),
                args,
                completes_later: false,
            })
        }
        Platform::MacOs if automated => Err(SetupError::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "Apple Command Line Tools require a user session. Run 'xcode-select --install' interactively, finish the system dialog, then resume.",
        )),
        Platform::MacOs => Ok(CommandSpec {
            program: "xcode-select".into(),
            args: vec!["--install".into()],
            completes_later: true,
        }),
        Platform::Other => Err(SetupError::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "Install Git 2.34 and OpenSSH with the system package manager, then resume with --no-install if needed.",
        )),
    }
}

pub fn detect(_facts: &Facts) -> Result<Host, SetupError> {
    let architecture = match _facts.arch.as_str() {
        "x86_64" | "amd64" => Architecture::X86_64,
        "aarch64" | "arm64" => Architecture::Aarch64,
        other => {
            return Err(SetupError::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                format!("Architecture {other} is not supported; use x86_64 or aarch64."),
            ));
        }
    };
    let lower = _facts.proc_version.to_ascii_lowercase();
    let wsl = lower.contains("microsoft");
    let platform = match _facts.os.as_str() {
        "macos" if major(&_facts.os_release).is_some_and(|version| version >= 13) => {
            Platform::MacOs
        }
        "macos" => {
            return Err(SetupError::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                "macOS 13 or newer is required.",
            ));
        }
        "linux" if wsl => {
            if !lower.contains("wsl2") {
                return Err(SetupError::new(
                    crate::report::ErrorCode::UnsupportedEnvironment,
                    "WSL1 is not supported; upgrade the distribution to WSL2.",
                ));
            }
            let wsl_version = _facts.wsl_version.as_deref().ok_or_else(|| {
                unverified(
                    "The WSL application version could not be observed. Run 'wsl.exe --version' from the distribution and resume after confirming WSL 0.67.6 or newer.",
                )
            })?;
            let version = version_triple(wsl_version).ok_or_else(|| {
                unverified(
                    "The WSL application version output was not understood. Run 'wsl.exe --version' and confirm WSL 0.67.6 or newer before resuming.",
                )
            })?;
            if version < (0, 67, 6) {
                return Err(SetupError::new(
                    crate::report::ErrorCode::UnsupportedEnvironment,
                    "WSL 0.67.6 or newer is required; update WSL, restart the distribution, and resume.",
                ));
            }
            match distribution_floor(&_facts.os_release) {
                Some(true) => {}
                Some(false) => {
                    return Err(SetupError::new(
                        crate::report::ErrorCode::UnsupportedEnvironment,
                        "WSL requires Ubuntu 22.04 or Debian 12 or newer; upgrade the distribution and resume.",
                    ));
                }
                None => {
                    return Err(unverified(
                        "The WSL distribution or version could not be verified as Ubuntu 22.04+ or Debian 12+. Restore readable /etc/os-release and resume.",
                    ));
                }
            }
            if _facts.filesystem.trim().is_empty() {
                return Err(unverified(
                    "The WSL project filesystem type could not be observed. Run 'stat -f -c %T <project-parent>' and move the project to the Linux home filesystem before resuming if it reports DrvFS/9p.",
                ));
            }
            if matches!(_facts.filesystem.as_str(), "9p" | "drvfs") {
                return Err(SetupError::new(
                    crate::report::ErrorCode::UnsupportedEnvironment,
                    "WSL projects must use the Linux home filesystem, not DrvFS.",
                ));
            }
            if _facts.systemd_version.is_none() {
                return Err(unverified(
                    "WSL2 systemd state could not be verified. Enable systemd in /etc/wsl.conf, run 'wsl.exe --shutdown', reopen the distribution, and resume.",
                ));
            }
            Platform::Wsl2
        }
        "linux" if apt_family(&_facts.os_release) => Platform::LinuxApt,
        "linux" => Platform::Other,
        other => {
            return Err(SetupError::new(
                crate::report::ErrorCode::UnsupportedEnvironment,
                format!("Operating system {other} is not supported."),
            ));
        }
    };
    if matches!(platform, Platform::LinuxApt | Platform::Wsl2)
        && kernel(&_facts.proc_version).is_some_and(|version| version < (5, 15))
    {
        return Err(SetupError::new(
            crate::report::ErrorCode::UnsupportedEnvironment,
            "Linux kernel 5.15 or newer is required.",
        ));
    }
    let target = match (_facts.os.as_str(), architecture) {
        ("macos", Architecture::X86_64) => "x86_64-apple-darwin",
        ("macos", Architecture::Aarch64) => "aarch64-apple-darwin",
        (_, Architecture::X86_64) => "x86_64-unknown-linux-musl",
        (_, Architecture::Aarch64) => "aarch64-unknown-linux-musl",
    };
    Ok(Host {
        platform,
        architecture,
        target: target.into(),
    })
}

fn major(value: &str) -> Option<u32> {
    value.trim_matches('"').split('.').next()?.parse().ok()
}

fn kernel(value: &str) -> Option<(u32, u32)> {
    value.split_whitespace().find_map(|word| {
        let word = word.trim_start_matches(|character: char| !character.is_ascii_digit());
        let mut parts = word.split('.');
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    })
}

fn apt_family(release: &str) -> bool {
    let id = release.lines().find_map(|line| line.strip_prefix("ID="));
    let version = release
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_ID="))
        .and_then(major);
    matches!(id.map(|id| id.trim_matches('"')), Some("ubuntu"))
        && version.is_some_and(|version| version >= 22)
        || matches!(id.map(|id| id.trim_matches('"')), Some("debian"))
            && version.is_some_and(|version| version >= 12)
}

fn distribution_floor(release: &str) -> Option<bool> {
    let id = release
        .lines()
        .find_map(|line| line.strip_prefix("ID="))?
        .trim_matches('"');
    let version = release
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_ID="))
        .and_then(major)?;
    match id {
        "ubuntu" => Some(version >= 22),
        "debian" => Some(version >= 12),
        _ => None,
    }
}

fn version_triple(value: &str) -> Option<(u32, u32, u32)> {
    value.split_whitespace().find_map(|word| {
        let word = word.trim_start_matches(|character: char| !character.is_ascii_digit());
        let mut parts = word.split('.');
        Some((
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts
                .next()?
                .trim_end_matches(|character: char| !character.is_ascii_digit())
                .parse()
                .ok()?,
        ))
    })
}

fn unverified(message: &str) -> SetupError {
    SetupError::new(crate::report::ErrorCode::UnverifiedEnvironment, message)
}
