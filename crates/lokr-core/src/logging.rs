use std::fs;
use std::path::PathBuf;

use eyre::{Context, Result};

use crate::config::{APP_NAME, xdg_data_dir};

/// Directory holding lokr's log files: `<XDG data dir>/lokr/logs`.
pub fn log_dir() -> PathBuf {
    xdg_data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_NAME)
        .join("logs")
}

/// The filter when `RUST_LOG` is unset, as under the systemd unit: info and above.
pub const DEFAULT_FILTER: &str = "info";

/// Send `env_logger` output to `<log dir>/<file_name>`, appending. Returns the file path.
/// `RUST_LOG` sets the filter; unset, it is [`DEFAULT_FILTER`].
pub fn init(file_name: &str) -> Result<PathBuf> {
    let dir = log_dir();
    fs::create_dir_all(&dir).context("Failed to create log directory")?;
    let path = dir.join(file_name);
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("Failed to open log file {}", path.display()))?;
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(DEFAULT_FILTER))
        .target(env_logger::Target::Pipe(Box::new(file)))
        .try_init()
        .context("Failed to initialize logging")?;
    log::info!("Logging initialized, writing to: {}", path.display());
    Ok(path)
}
