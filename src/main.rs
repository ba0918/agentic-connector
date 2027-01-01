mod acp;
mod activity;
mod delegate;
mod json_input;
mod messaging;
mod progress;
mod quota;
mod records;
mod registry;
mod server;
mod setup;
mod storage;
mod tools;
mod turn;

use anyhow::Result;
use clap::{CommandFactory, Parser, ValueEnum};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const NAME: &str = env!("CARGO_PKG_NAME");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_LINE: usize = 16 << 20;

#[derive(Clone, Copy, ValueEnum)]
enum Product {
    Claude,
    Opencode,
    Gemini,
    Dsh,
    Codex,
}
#[derive(Clone, Copy, ValueEnum)]
enum Scope {
    User,
    Project,
}

#[derive(Parser)]
#[command(
    version,
    about = "Local MCP connector for Linux and WSL",
    disable_help_subcommand = true
)]
enum Cli {
    /// Start a trusted messaging hub or manage registrations
    Hub {
        #[command(subcommand)]
        action: messaging::network::HubCommand,
    },
    /// Manage participation in cross-machine messaging
    Network {
        #[command(subcommand)]
        action: messaging::network::NodeCommand,
    },
    /// Register destinations from a JSON array of MCP register arguments
    Register {
        /// Path to the array, or - for stdin
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        project: Option<PathBuf>,
        /// Allow replacement of differing registrations
        #[arg(long)]
        update: bool,
    },
    /// Manage live conversation messaging
    Messaging {
        #[command(subcommand)]
        action: messaging::Command,
    },
    /// List activities grouped by working directory
    List,
    /// Print messages in start order
    Show { id: String },
    /// Follow activities in an interactive terminal
    Watch { id: Option<String> },
    /// Show local activity count and user-wide byte usage and limits
    Storage,
    /// Preview removal of inactive activities, or remove them with --apply
    Prune {
        #[arg(long, required_unless_present = "cwd", conflicts_with = "cwd")]
        id: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        apply: bool,
    },
    /// Show remaining quota by source and profile
    Quota {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Remove connector metadata only
    Delete { id: String },
    /// Serve MCP over stdio
    Serve {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Configure MCP (gemini: Antigravity CLI and dsh: DeepSeek Harness are user scope only)
    Setup {
        product: Product,
        scope: Scope,
        /// Store this absolute executable path without resolving symlinks
        #[arg(long)]
        command: Option<PathBuf>,
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        update: bool,
    },
}

fn usage(message: &str) -> ! {
    Cli::command()
        .error(clap::error::ErrorKind::ArgumentConflict, message)
        .exit()
}

fn directory(path: &Path) -> Result<PathBuf> {
    let path = path.canonicalize()?;
    anyhow::ensure!(path.is_dir(), "Expected a directory");
    anyhow::ensure!(path.to_str().is_some(), "Directory path must be UTF-8");
    Ok(path)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    if matches!(
        cli,
        Cli::Serve { .. } | Cli::Setup { .. } | Cli::Delete { .. } | Cli::Quota { .. }
    ) {
        let _ = activity::Store::open();
    }
    match cli {
        Cli::Hub { action } => messaging::network::hub(action)?,
        Cli::Network { action } => messaging::network::node(action)?,
        Cli::Register {
            file,
            project,
            update,
        } => {
            registry::Registry::new(project.as_deref())?
                .register_file(&file, update)
                .await?;
        }
        Cli::Messaging { action } => messaging::run(action)?,
        Cli::List => activity::terminal::list()?,
        Cli::Show { id } => activity::terminal::show(&id)?,
        Cli::Watch { id } => activity::terminal::watch(id)?,
        Cli::Storage => println!("{}", activity::Store::open()?.usage()),
        Cli::Prune { id, cwd, apply } => println!(
            "{}",
            activity::Store::open()?.prune(id.as_deref(), cwd.as_deref(), apply)?
        ),
        Cli::Quota { project } => {
            let agents = registry::Registry::new(project.as_deref())?.agents()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&quota::report(&agents).await)?
            )
        }
        Cli::Delete { id } => println!("{}", records::delete(&id)?),
        Cli::Serve { project } => {
            server::serve(&registry::Registry::new(project.as_deref())?).await?
        }
        Cli::Setup {
            product,
            scope,
            command,
            project,
            update,
        } => {
            if matches!(scope, Scope::Project) {
                match product {
                    Product::Gemini => usage("gemini (Antigravity CLI) supports user scope only"),
                    Product::Dsh => usage("dsh (DeepSeek Harness) supports user scope only"),
                    Product::Claude | Product::Opencode | Product::Codex => {}
                }
            }
            if matches!(scope, Scope::Project) != project.is_some() {
                usage("--project DIR is required only for project scope")
            }
            let project = project.as_deref().map(directory).transpose()?;
            match setup::install(product, project.as_deref(), update, command.as_deref()) {
                Ok(status) => println!("{status}"),
                Err(error) => {
                    let conflict = error.downcast::<setup::Conflict>()?;
                    println!("conflict");
                    eprintln!("{conflict}");
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
