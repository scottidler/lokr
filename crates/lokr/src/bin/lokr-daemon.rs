#![deny(clippy::unwrap_used)]

use std::alloc::System;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use eyre::{Context, Result};
use lokr_core::Config;
use lokr_daemon::wipe::WipeOnFree;

/// Every heap block the daemon frees is zeroed first, key copies included.
#[global_allocator]
static ALLOCATOR: WipeOnFree<System> = WipeOnFree(System);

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

/// stderr gets the one-line `Error: {err:#}` chain; the log file gets the full `{err:?}` report.
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log::error!("{err:?}");
            eprintln!("Error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let cli = DaemonCli::parse();
    lokr_core::logging::init("lokr-daemon.log").context("Failed to setup logging")?;
    let config = Config::load(cli.config.as_ref()).context("Failed to load configuration")?;
    lokr_daemon::run(&config)
}
