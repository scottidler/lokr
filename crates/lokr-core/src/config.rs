use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use eyre::{Context, Result, eyre};
use serde::{Deserialize, Deserializer};

/// The config name, pinned. Not `CARGO_PKG_NAME`: that differs per package in this workspace,
/// so the `lokr` and `lokr-daemon` bins would otherwise look in different places.
pub const APP_NAME: &str = "lokr";

/// XDG config dir, honoring `$XDG_CONFIG_HOME` and falling back to `$HOME/.config`.
pub fn xdg_config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        let path = PathBuf::from(dir);
        if path.is_absolute() {
            return Some(path);
        }
    }
    dirs::home_dir().map(|h| h.join(".config"))
}

/// XDG data dir, honoring `$XDG_DATA_HOME` and falling back to `$HOME/.local/share`.
pub fn xdg_data_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_DATA_HOME") {
        let path = PathBuf::from(dir);
        if path.is_absolute() {
            return Some(path);
        }
    }
    dirs::home_dir().map(|h| h.join(".local").join("share"))
}

/// `~/.config/lokr/lokr.yml`, or `None` when no home directory can be found.
pub fn primary_config_path() -> Option<PathBuf> {
    xdg_config_dir().map(|dir| dir.join(APP_NAME).join(format!("{APP_NAME}.yml")))
}

/// `~` and `~/rest` expand to the home directory, as in the example config's watch `path`. Any
/// other path comes back unchanged; `~user` is not expanded.
pub fn expand_home(path: &Path) -> Result<PathBuf> {
    let mut components = path.components();
    match components.next() {
        Some(Component::Normal(first)) if first == "~" => {
            let home = dirs::home_dir().ok_or_else(|| eyre!("cannot expand {}: no home directory", path.display()))?;
            let rest = components.as_path();
            Ok(if rest.as_os_str().is_empty() {
                home
            } else {
                home.join(rest)
            })
        }
        _ => Ok(path.to_path_buf()),
    }
}

// YAML keys use kebab-case. Unknown keys are errors: a typo must not silently become a default.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    pub checkout: CheckoutConfig,
    pub keys: KeysConfig,
    pub watch: Vec<WatchConfig>,
}

/// The default of [`KeysConfig::idle_timeout`].
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct KeysConfig {
    /// How long the daemon keeps a key after its last use. Never zero.
    #[serde(deserialize_with = "nonzero_humantime_duration")]
    pub idle_timeout: Duration,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self {
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct CheckoutConfig {
    #[serde(deserialize_with = "humantime_duration")]
    pub default_duration: Duration,
}

impl Default for CheckoutConfig {
    fn default() -> Self {
        Self {
            default_duration: Duration::from_secs(3600),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct WatchConfig {
    pub path: PathBuf,
    pub patterns: Vec<String>,
    pub archive: String,
    #[serde(deserialize_with = "humantime_duration")]
    pub debounce: Duration,
}

fn humantime_duration<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let text = String::deserialize(deserializer)?;
    humantime::parse_duration(&text).map_err(serde::de::Error::custom)
}

fn nonzero_humantime_duration<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let duration = humantime_duration(deserializer)?;
    if duration.is_zero() {
        return Err(serde::de::Error::custom("must be longer than 0s"));
    }
    Ok(duration)
}

impl Config {
    /// Load configuration.
    ///
    /// An explicit path must exist and parse. Otherwise `<XDG config>/lokr/lokr.yml`, then
    /// `./lokr.yml`. A file that exists but fails to parse is an error, never a fall-through to
    /// defaults. Defaults apply only when no config file exists at all.
    pub fn load(config_path: Option<&PathBuf>) -> Result<Self> {
        if let Some(path) = config_path {
            return Self::load_from_file(path)
                .with_context(|| format!("Failed to load config from {}", path.display()));
        }

        let candidates = primary_config_path()
            .into_iter()
            .chain(std::iter::once(PathBuf::from(format!("{APP_NAME}.yml"))));
        for candidate in candidates {
            if candidate.exists() {
                return Self::load_from_file(&candidate)
                    .with_context(|| format!("Failed to load config from {}", candidate.display()));
            }
        }

        log::info!("No config file found, using defaults");
        Ok(Self::default())
    }

    fn load_from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let content = fs::read_to_string(&path).context("Failed to read config file")?;
        let config: Self = serde_yaml::from_str(&content).map_err(|e| eyre!("Failed to parse config file: {e}"))?;
        log::info!("Loaded config from: {}", path.as_ref().display());
        Ok(config)
    }
}

#[cfg(test)]
mod tests;
