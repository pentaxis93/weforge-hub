use crate::report::Error;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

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
pub struct StatusRequest {
    pub rid: Option<String>,
    pub json: bool,
    pub timeout: Option<String>,
}
#[derive(Clone, Debug)]
pub struct ToolsRequest {
    pub json: bool,
}
pub enum Invocation {
    Init(InitRequest),
    Remove(RemoveRequest),
    Status(StatusRequest),
    Tools(ToolsRequest),
    NodeRunner(PathBuf),
}
#[derive(Parser)]
#[command(
    name = "weforge",
    version = conventions::version!().to_string(),
    about = "Add a project to WeForge, report how WeForge sees it, remove one from the WeForge seed, and keep the Radicle tools WeForge uses in order"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    #[command(
        about = "Add a project to WeForge: git init, rad init and registration, each where it is missing.",
        long_about = "Add a project to WeForge. Registration is for the projects of WeForge and people it invites. Runs git init where there is no Git repository and rad init where there is no Radicle repository, then asks WeForge to register the repository before seeding or announcing it. If WeForge refuses an uninvited identity, this command does not seed or announce the repository and sends none of its contents to any node; otherwise the result is a public Radicle repository, seeded by your node and by WeForge. A new directory stops after git init until its first commit; running weforge init again continues. Running it again also resumes an interrupted run, and an option whose layer already exists is ignored with a warning."
    )]
    Init {
        #[arg(
            value_name = "DIRECTORY",
            help = "The project root, created if it is missing, as git init creates it (default: the current directory)."
        )]
        directory: Option<PathBuf>,
        #[command(flatten)]
        options: InitOptions,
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
    /// Report how WeForge sees a repository: whether it is registered, and what WeForge Pages and WeForge releases report for it, each when the seed advertises it. Reads only; changes nothing.
    #[expect(
        clippy::doc_markdown,
        reason = "clap uses this documentation verbatim as command help"
    )]
    Status {
        /// Repository ID (rad:z…); defaults to the repository of the current checkout.
        rid: Option<String>,
        #[arg(long)]
        json: bool,
        /// How long to wait for the seed and its services, using a positive integer with ms, s, m or h (default 3m).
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
struct InitOptions {
    #[arg(
        long,
        value_name = "NAME",
        help = "The repository's name, when init creates its Radicle identity document (default: the directory's name)."
    )]
    name: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "The repository's description, when init creates its Radicle identity document."
    )]
    description: Option<String>,
    #[arg(
        long,
        value_name = "RID",
        help = "Attach to this Radicle repository, already in your Radicle storage, as rad init --existing does."
    )]
    existing: Option<String>,
    #[arg(
        long,
        value_name = "ALIAS",
        help = "The node alias of a new Radicle identity."
    )]
    alias: Option<String>,
    #[arg(long, help = "Protect a new Radicle identity's key with a passphrase.")]
    protect_key: bool,
    #[arg(
        long,
        value_name = "DURATION",
        help = "How long to wait for registration: a positive integer with ms, s, m or h (default 3m)."
    )]
    timeout: Option<String>,
    #[arg(long, help = "Write the report as JSON and never prompt.")]
    json: bool,
    #[arg(long, help = "Do not install missing Radicle tools.")]
    no_install: bool,
    #[arg(long, help = "Do not register the node to start at login.")]
    no_startup: bool,
    #[arg(long, help = "Use a node that something else starts and manages.")]
    external_node: bool,
}
impl Cli {
    #[must_use]
    pub fn invocation(self) -> Invocation {
        match self.command {
            Command::Init {
                directory,
                options: o,
            } => Invocation::Init(InitRequest {
                directory,
                name: o.name,
                description: o.description,
                existing: o.existing,
                alias: o.alias,
                protect_key: o.protect_key,
                no_install: o.no_install,
                no_startup: o.no_startup,
                external_node: o.external_node,
                json: o.json,
                timeout: o.timeout,
            }),
            Command::Remove {
                rid,
                yes,
                json,
                timeout,
            } => Invocation::Remove(RemoveRequest {
                rid,
                yes,
                json,
                timeout,
            }),
            Command::Status { rid, json, timeout } => {
                Invocation::Status(StatusRequest { rid, json, timeout })
            }
            Command::Tools { json } => Invocation::Tools(ToolsRequest { json }),
            Command::NodeRunner { profile } => Invocation::NodeRunner(profile),
        }
    }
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
