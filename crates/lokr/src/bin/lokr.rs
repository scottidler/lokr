#![deny(clippy::unwrap_used)]

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use eyre::{Context, Result, bail};
use lokr_core::Config;

#[derive(Parser)]
#[command(
    name = "lokr",
    about = "An encrypted 7z locker: add, check out, merge, and watch AES-256 archives",
    version = env!("BUILD_VERSION"),
    after_help = "Logs are written to: ~/.local/share/lokr/logs/lokr.log",
)]
struct Cli {
    /// Path to config file
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Read passwords from stdin, one line per prompt, instead of the tty
    #[arg(long, global = true)]
    password_stdin: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Move files into an archive and delete the sources after verification
    Add {
        archive: PathBuf,
        /// Paths or quoted globs
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Decrypt an archive to tmpfs until it expires; prints the checkout dir
    Checkout {
        archive: PathBuf,
        /// How long the checkout lives (humantime, e.g. 30m); default from config
        #[arg(long = "for", value_name = "DURATION")]
        duration: Option<String>,
    },
    /// Write back and remove a checkout now, as expiry would
    Checkin { id: String },
    /// Dedupe-merge SRC into DST
    Merge { src: PathBuf, dst: PathBuf },
    /// Hand the daemon the password for an archive without doing an operation
    Unlock { archive: PathBuf },
    /// Show unlocked archives, checkouts and watchers
    Status,
}

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Command::Add { .. } => "add",
            Command::Checkout { .. } => "checkout",
            Command::Checkin { .. } => "checkin",
            Command::Merge { .. } => "merge",
            Command::Unlock { .. } => "unlock",
            Command::Status => "status",
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    lokr_core::logging::init("lokr.log").context("Failed to setup logging")?;
    let config = Config::load(cli.config.as_ref()).context("Failed to load configuration")?;
    log::debug!(
        "dispatch: command={} password_stdin={} watch_entries={}",
        cli.command.name(),
        cli.password_stdin,
        config.watch.len()
    );
    bail!("not implemented: lokr {}", cli.command.name())
}
