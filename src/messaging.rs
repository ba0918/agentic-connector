mod account;
mod config;
pub mod network;
mod relay;
mod transport;
mod turn;

use crate::{Value, json};
use anyhow::{Result, ensure};
use clap::{Subcommand, ValueEnum};

#[derive(Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Product {
    Agy,
    Claude,
    Codex,
    Opencode,
    Dsh,
}
impl Product {
    fn name(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Dsh => "dsh",
        }
    }
}

#[derive(Subcommand, Clone, Copy)]
pub enum Command {
    Enable {
        product: Product,
    },
    Disable {
        product: Product,
    },
    Status,
    /// Restart the local relay with this binary. Active message threads will end.
    Restart {
        /// Skip the interruption prompt.
        #[arg(long)]
        yes: bool,
    },
    #[command(hide = true)]
    Relay,
    #[command(hide = true)]
    Connect {
        product: Product,
    },
}

pub fn run(action: Command) -> Result<()> {
    match action {
        Command::Restart { yes } => transport::restart(yes)?,
        Command::Enable { product } => config::set(product, true)?,
        Command::Disable { product } => {
            config::set(product, false)?;
            transport::admin("disable", product.name())?;
        }
        Command::Status => {
            let counts = transport::admin("status", "")?;
            let mut status = json!({});
            for &product in Product::value_variants() {
                let name = product.name();
                status[name] = json!({"enabled":config::enabled(product)?,"participants":counts[name].as_u64().unwrap_or(0)});
            }
            println!("{status}");
        }
        Command::Relay => transport::serve()?,
        Command::Connect { product } => {
            let enabled = config::enabled(product)?;
            if !enabled {
                println!("{}", json!({"event":"disabled"}));
            }
            ensure!(enabled, "Messaging disabled");
            transport::connect(product)?;
        }
    }
    Ok(())
}
