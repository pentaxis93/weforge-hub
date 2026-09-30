//! `observatory`: publish `WeForge`'s public read models, one command per view.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use time::OffsetDateTime;
use weforge_observatory::{publish, stats};
use weforge_seed_radicle::{CancellationToken, Profile};

#[derive(Parser)]
#[command(
    name = "observatory",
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
    if !paths.rad_home.is_dir() {
        return Err(format!(
            "Radicle home is not a directory: {}",
            paths.rad_home.display()
        ));
    }
    Profile::open(&paths.rad_home, "/dev/null").map_err(|error| error.to_string())
}

fn run(view: &View) -> Result<(), String> {
    match view {
        View::Stats(paths) => {
            let profile = profile(paths)?;
            let counts = stats::collect(&paths.ledger, &profile, &CancellationToken::new())
                .map_err(|error| error.to_string())?;
            let document = stats::document(&counts, OffsetDateTime::now_utc())
                .map_err(|error| error.to_string())?;
            publish(&document, &paths.output).map_err(|error| error.to_string())
        }
    }
}

fn main() -> ExitCode {
    match run(&Cli::parse().view) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("observatory: {error}");
            ExitCode::FAILURE
        }
    }
}
