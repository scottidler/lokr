#![deny(clippy::unwrap_used)]

use std::path::PathBuf;

use clap::Parser;
use eyre::{Context, Result};
use lokr_core::Config;

#[derive(Parser)]
#[command(
    name = "lokr-daemon",
    about = "lokr daemon: holds archive passwords, runs checkout timers and folder watchers",
    version = env!("BUILD_VERSION"),
    after_help = "Logs are written to: ~/.local/share/lokr/logs/lokr-daemon.log",
)]
struct DaemonCli {
    /// Path to config file
    #[arg(short, long)]
    config: Option<PathBuf>,
}

fn main() -> Result<()> {
    let cli = DaemonCli::parse();
    lokr_core::logging::init("lokr-daemon.log").context("Failed to setup logging")?;
    let config = Config::load(cli.config.as_ref()).context("Failed to load configuration")?;
    lokr_daemon::run(&config)
}
