use clap::Parser;
use std::io::IsTerminal;
use weforge::{
    cli::{Cli, Invocation},
    report::{Error, render_with_exit},
    setup::Environment,
};
#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let json = args.iter().any(|a| a == "--json")
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal();
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                print!("{e}");
                return;
            }
            let error = Error::new(
                weforge::report::ErrorCode::InvalidInput,
                "Invalid or missing command arguments. Run weforge --help or weforge new --help for usage.",
            );
            let (text, exit) = render_with_exit(&error.report(), json, error.exit_code());
            println!("{text}");
            std::process::exit(exit);
        }
    };
    let mut invocation = cli.invocation();
    if let Invocation::NodeRunner(profile) = &invocation {
        match weforge::node::run_runner(profile) {
            Ok(()) => return,
            Err(error) => {
                eprintln!(
                    "{}: {}",
                    error.code,
                    weforge::report::sanitize(&error.to_string())
                );
                if error.code == "unlock_required" {
                    return;
                }
                std::process::exit(error.exit_code());
            }
        }
    }
    if let Invocation::Setup(request) = &mut invocation {
        request.json = json;
    }
    if let Invocation::Tools(request) = &mut invocation {
        request.json = json;
    }
    let result = (|| {
        let cwd = std::env::current_dir().map_err(|e| weforge::state::io_error(&e))?;
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                Error::new(
                    weforge::report::ErrorCode::UnsupportedEnvironment,
                    "HOME must identify the local user's home directory.",
                )
            })?;
        let mut env = Environment::new(cwd, home.into());
        env.registry_config_path = std::env::var_os(weforge::registry::config::CONFIG_ENV)
            .filter(|v| !v.is_empty())
            .map(Into::into);
        env.retired_seed_config = std::env::var_os(weforge::registry::config::RETIRED_CONFIG_ENV)
            .is_some_and(|v| !v.is_empty());
        env.interactive = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        env.passphrase_present = std::env::var_os("RAD_PASSPHRASE").is_some_and(|p| !p.is_empty());
        env.passphrase = std::env::var("RAD_PASSPHRASE")
            .ok()
            .filter(|p| !p.is_empty());
        env.processes
            .variables
            .remove(std::ffi::OsStr::new("GIT_CONFIG_NOSYSTEM"));
        for key in [
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "SSH_AUTH_SOCK",
            "RAD_HOME",
            "IROH_RELAYS",
            "IROH_PKARR_URLS",
            "XDG_CONFIG_HOME",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
        ] {
            if let Some(value) = std::env::var_os(key) {
                env.processes.variables.insert(key.into(), value);
            }
        }
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            let value = usize::try_from(signal).map_err(|_| {
                Error::new(
                    weforge::report::ErrorCode::UnsupportedEnvironment,
                    "Signal numbers must be positive.",
                )
            })?;
            signal_hook::flag::register_usize(signal, env.processes.cancelled.clone(), value)
                .map_err(|e| weforge::state::io_error(&e))?;
        }
        match invocation {
            Invocation::Setup(request) => {
                weforge::setup::run(request, &mut env).map(|report| (report, 0))
            }
            Invocation::Remove(request) => weforge::remove::run(&request, &mut env)
                .map(|removal| (removal.report, removal.exit)),
            Invocation::Tools(request) => weforge::toolchain::run(&request, &mut env),
            Invocation::NodeRunner(_) => unreachable!(),
        }
    })();
    let (report, exit) = match result {
        Ok(result) => result,
        Err(error) => (error.report(), error.exit_code()),
    };
    let (text, exit) = render_with_exit(&report, json, exit);
    println!("{text}");
    std::process::exit(exit);
}
