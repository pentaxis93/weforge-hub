use clap::Parser;
use conventions::{Ending, Exit, Stop, output};
use serde::Serialize;
use std::io::IsTerminal;
use std::path::Path;
use weforge::{
    cli::{Cli, Invocation},
    report::{Error, ErrorCode, Report, render_with_exit, sanitize},
    setup::Environment,
};

/// Write the report, a command's one result, and give the command's exit.
fn deliver(report: &Report, json: bool, exit: Exit) -> Exit {
    let (text, exit) = render_with_exit(report, json, exit);
    output::finish("weforge", output::stdout(&format!("{text}\n")), exit)
}

/// A node runner's event on stderr.
#[derive(Serialize)]
struct RunnerEvent<'a> {
    event: &'a str,
    code: ErrorCode,
    error: String,
}

/// Run the node runner, which is a service until it becomes the node: a
/// signal asks it to stop, and it exits 0 unless it failed.
fn node_runner(profile: &Path) -> Exit {
    let event = |event, error: &Error| {
        let _ = output::event(&RunnerEvent {
            event,
            code: error.code,
            error: sanitize(&error.to_string()),
        });
    };
    let result = Stop::observe()
        .map_err(|error| weforge::state::io_error(&error))
        .and_then(|stop| weforge::node::run_runner(profile, &stop));
    match result {
        Ok(()) => Exit::Done,
        // Standing down is what this invocation is asked to do: the service
        // manager must not restart a runner that waits for the user.
        Err(error) if error.code == ErrorCode::UnlockRequired => {
            event("node-runner-waiting", &error);
            Exit::Done
        }
        Err(error) => {
            event("node-runner-failed", &error);
            Exit::Failed
        }
    }
}

fn main() -> Exit {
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
                let _ = output::stdout(&e.to_string());
                return Exit::Done;
            }
            let error = Error::new(
                ErrorCode::InvalidInput,
                "Invalid or missing command arguments. Run weforge --help or weforge init --help for usage.",
            );
            return deliver(&error.report(), json, error.exit());
        }
    };
    let mut invocation = cli.invocation();
    if let Invocation::NodeRunner(profile) = &invocation {
        return node_runner(profile);
    }
    if let Invocation::Tools(request) = &mut invocation {
        request.json = json;
    }
    let ending = match Ending::install() {
        Ok(ending) => ending,
        Err(error) => {
            let error = weforge::state::io_error(&error);
            return deliver(&error.report(), json, error.exit());
        }
    };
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
        env.interactive = std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal();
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
        env.processes.stop = ending.stop().clone();
        match invocation {
            Invocation::Init(request) => {
                weforge::init::run(request, &mut env).map(|report| (report, Exit::Done))
            }
            Invocation::Remove(request) => weforge::remove::run(&request, &mut env)
                .map(|removal| (removal.report, removal.exit)),
            Invocation::Status(request) => {
                weforge::status::run(&request, &mut env).map(|report| (report, Exit::Done))
            }
            Invocation::Tools(request) => weforge::toolchain::run(&request, &mut env),
            Invocation::NodeRunner(_) => unreachable!(),
        }
    })();
    let (report, exit) = match result {
        Ok(result) => result,
        Err(error) => (error.report(), error.exit()),
    };
    // The report is the result. Once it is delivered, the signal that
    // interrupted the command, if one did, is what ends it.
    ending.end(deliver(&report, json, exit))
}
