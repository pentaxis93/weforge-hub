//! `observatory`: publish `WeForge`'s public read models, one command per view.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use conventions::{Ending, Exit, output};
use observatory::{publish, stats};
use seed_radicle::{CancellationToken, Profile};
use time::OffsetDateTime;

#[derive(Parser)]
#[command(
    name = "observatory",
    version = conventions::version!().to_string(),
    about = "Publish WeForge's public read models, one command per view."
)]
struct Cli {
    #[command(subcommand)]
    view: View,
}

#[derive(Subcommand)]
enum View {
    /// Count usage over the registered repositories and publish stats.json.
    Stats(Paths),
}

#[derive(Args)]
struct Paths {
    #[arg(long)]
    ledger: PathBuf,
    #[arg(long)]
    rad_home: PathBuf,
    #[arg(long)]
    output: PathBuf,
}

fn profile(paths: &Paths) -> Result<Profile, String> {
    let profile = Profile::open(&paths.rad_home, "/dev/null").map_err(|error| error.to_string())?;
    profile.require_home().map_err(|error| error.to_string())?;
    Ok(profile)
}

fn run(view: &View, ending: &Ending) -> Result<(), String> {
    match view {
        View::Stats(paths) => {
            let profile = profile(paths)?;
            let cancellation = CancellationToken::from_stop(ending.stop().clone());
            let counts = stats::collect(&paths.ledger, &profile, &cancellation)
                .map_err(|error| error.to_string())?;
            let document = stats::document(&counts, OffsetDateTime::now_utc())
                .map_err(|error| error.to_string())?;
            // Publication is the commit point: from the rename on, no
            // signal ends the command.
            publish(&document, &paths.output, || ending.commit()).map_err(|error| error.to_string())
        }
    }
}

fn main() -> Exit {
    let cli = Cli::parse();
    let ending = match Ending::install() {
        Ok(ending) => ending,
        Err(error) => {
            let _ = output::diagnostic("observatory", &format!("cannot handle signals: {error}"));
            return Exit::Failed;
        }
    };
    match run(&cli.view, &ending) {
        // The command committed to the publication and it is made.
        Ok(()) => ending.end(Exit::Done),
        Err(error) => {
            let _ = output::diagnostic("observatory", &error);
            ending.end(Exit::Failed)
        }
    }
}
