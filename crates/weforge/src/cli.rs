use crate::report::SetupError;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub name: Option<String>,
    pub private: Option<bool>,
    pub alias: Option<String>,
    pub no_commit: Option<bool>,
    pub no_install: Option<bool>,
    pub no_startup: Option<bool>,
    pub external_node: Option<bool>,
    pub no_update_existing: Option<bool>,
    pub protect_key: Option<bool>,
    pub json: bool,
    pub node_profile: Option<PathBuf>,
    pub timeout: Option<String>,
}
#[derive(Parser)]
#[command(
    name = "weforge",
    version,
    about = "Create or adopt a Radicle project and verify local readiness; public setup uses explicit development seed configuration for bounded confirmation"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Create a new project directory and public or private Radicle repository.
    New {
        name: String,
        #[command(flatten)]
        options: Options,
    },
    /// Resume setup, safely add collaboration guidance, or adopt the current Git worktree publicly or privately.
    Init {
        #[command(flatten)]
        options: Options,
    },
    #[command(hide = true)]
    NodeRunner {
        #[arg(long)]
        profile: PathBuf,
    },
}
#[derive(Args, Default)]
struct Options {
    #[arg(long, conflicts_with = "public")]
    private: bool,
    #[arg(long, conflicts_with = "private")]
    public: bool,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    alias: Option<String>,
    #[arg(long)]
    protect_key: bool,
    #[arg(long)]
    no_install: bool,
    #[arg(long)]
    no_startup: bool,
    #[arg(long)]
    external_node: bool,
    /// Leave staging untouched; an initial manual commit is required before Radicle setup.
    /// Setup commits bypass hooks and clean filters and respect configured signing.
    #[arg(long)]
    no_commit: bool,
    /// Preserve every occupied setup path instead of appending guidance.
    #[arg(long)]
    no_update_existing: bool,
    /// Seed confirmation budget, using a positive integer with ms, s, m or h.
    #[arg(long)]
    timeout: Option<String>,
}
impl Cli {
    pub fn request(self) -> Request {
        let (name, o, node_profile) = match self.command {
            Command::New { name, options } => (Some(name), options, None),
            Command::Init { options } => (None, options, None),
            Command::NodeRunner { profile } => (None, Options::default(), Some(profile)),
        };
        Request {
            name,
            private: if o.private {
                Some(true)
            } else if o.public {
                Some(false)
            } else {
                None
            },
            alias: o.alias,
            no_commit: o.no_commit.then_some(true),
            no_install: o.no_install.then_some(true),
            no_startup: o.no_startup.then_some(true),
            external_node: o.external_node.then_some(true),
            no_update_existing: o.no_update_existing.then_some(true),
            protect_key: o.protect_key.then_some(true),
            json: o.json,
            node_profile,
            timeout: o.timeout,
        }
    }
}
pub fn validate_name(name: &str) -> Result<(), SetupError> {
    // Native ProjectName rules at Heartwood 7e1cb406, plus single-component safety.
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(SetupError::new(
            crate::report::ErrorCode::InvalidInput,
            "Project name must be one component, at most 255 bytes, containing only alphanumeric characters, '.', '-' or '_'.",
        ));
    }
    Ok(())
}
pub fn validate_alias(alias: &str) -> Result<(), SetupError> {
    if alias.is_empty()
        || alias.len() > 32
        || alias
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(SetupError::new(
            crate::report::ErrorCode::InvalidInput,
            "Alias must be 1–32 bytes and contain no whitespace or control characters.",
        ));
    }
    Ok(())
}
