use crate::report::Error;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct SetupRequest {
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
    pub timeout: Option<String>,
}
/// What `weforge init` was asked to do.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes-or-no choices, each its own flag"
)]
pub struct InitRequest {
    /// The project root, relative to the current directory; the current
    /// directory when absent.
    pub directory: Option<PathBuf>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub existing: Option<String>,
    pub alias: Option<String>,
    pub protect_key: bool,
    pub no_install: bool,
    pub no_startup: bool,
    pub external_node: bool,
    /// Whether --json was given; automation also selects JSON output.
    pub json: bool,
    pub timeout: Option<String>,
}
#[derive(Clone, Debug)]
pub struct RemoveRequest {
    pub rid: Option<String>,
    pub yes: bool,
    pub json: bool,
    pub timeout: Option<String>,
}
#[derive(Clone, Debug)]
pub struct ToolsRequest {
    pub json: bool,
}
pub enum Invocation {
    Setup(SetupRequest),
    Remove(RemoveRequest),
    Tools(ToolsRequest),
    NodeRunner(PathBuf),
}
#[derive(Parser)]
#[command(
    name = "weforge",
    version,
    about = "Create or adopt a Radicle project and verify local readiness; public setup is confirmed by the WeForge seed"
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
    /// Remove a repository from the WeForge seed. Your local repository and other nodes' copies are not changed.
    #[expect(
        clippy::doc_markdown,
        reason = "clap uses this documentation verbatim as command help"
    )]
    Remove {
        /// Repository ID (rad:z…); defaults to the repository of the current checkout.
        rid: Option<String>,
        /// Remove without asking for confirmation.
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        json: bool,
        /// Seed waiting budget, using a positive integer with ms, s, m or h (default 3m).
        #[arg(long)]
        timeout: Option<String>,
    },
    #[command(
        about = "Install or repair the Radicle tools WeForge uses.",
        long_about = "Install or repair the Radicle tools WeForge uses."
    )]
    Tools {
        #[arg(long)]
        json: bool,
    },
    #[command(hide = true)]
    NodeRunner {
        #[arg(long)]
        profile: PathBuf,
    },
}
#[derive(Args, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent yes-or-no choices, each its own flag"
)]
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
    /// Seed waiting budget, using a positive integer with ms, s, m or h (default 3m).
    #[arg(long)]
    timeout: Option<String>,
}
impl Cli {
    #[must_use]
    pub fn invocation(self) -> Invocation {
        let (name, o) = match self.command {
            Command::New { name, options } => (Some(name), options),
            Command::Init { options } => (None, options),
            Command::Remove {
                rid,
                yes,
                json,
                timeout,
            } => {
                return Invocation::Remove(RemoveRequest {
                    rid,
                    yes,
                    json,
                    timeout,
                });
            }
            Command::Tools { json } => return Invocation::Tools(ToolsRequest { json }),
            Command::NodeRunner { profile } => return Invocation::NodeRunner(profile),
        };
        Invocation::Setup(SetupRequest {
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
            timeout: o.timeout,
        })
    }
}
pub(crate) fn validate_name(name: &str) -> Result<(), Error> {
    // Native ProjectName rules at Heartwood 7e1cb406, plus single-component safety.
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(Error::new(
            crate::report::ErrorCode::InvalidInput,
            "Project name must be one component, at most 255 bytes, containing only alphanumeric characters, '.', '-' or '_'.",
        ));
    }
    Ok(())
}
pub(crate) fn validate_alias(alias: &str) -> Result<(), Error> {
    if alias.is_empty()
        || alias.len() > 32
        || alias
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(Error::new(
            crate::report::ErrorCode::InvalidInput,
            "Alias must be 1–32 bytes and contain no whitespace or control characters.",
        ));
    }
    Ok(())
}
