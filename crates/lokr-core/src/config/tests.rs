#![allow(clippy::unwrap_used)]
use super::*;
use std::sync::Mutex;
use tempfile::TempDir;

// Serialize env-var-touching tests to prevent parallel races.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn with_env<R>(key: &str, value: Option<&std::path::Path>, body: impl FnOnce() -> R) -> R {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prior = std::env::var_os(key);
    // SAFETY: serialized by ENV_LOCK; no concurrent env mutation.
    match value {
        Some(v) => unsafe { std::env::set_var(key, v) },
        None => unsafe { std::env::remove_var(key) },
    }
    let out = body();
    match prior {
        Some(v) => unsafe { std::env::set_var(key, v) },
        None => unsafe { std::env::remove_var(key) },
    }
    drop(guard);
    out
}

#[test]
fn xdg_config_dir_honors_env_and_falls_back() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        with_env("XDG_CONFIG_HOME", Some(dir.path()), xdg_config_dir).as_deref(),
        Some(dir.path())
    );
    let fallback = with_env("XDG_CONFIG_HOME", None, xdg_config_dir).unwrap();
    assert!(fallback.ends_with(".config"), "{}", fallback.display());
}

#[test]
fn xdg_data_dir_honors_env_and_falls_back() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        with_env("XDG_DATA_HOME", Some(dir.path()), xdg_data_dir).as_deref(),
        Some(dir.path())
    );
    let fallback = with_env("XDG_DATA_HOME", None, xdg_data_dir).unwrap();
    assert!(fallback.ends_with(".local/share"), "{}", fallback.display());
}

#[test]
fn config_name_is_pinned_to_lokr() {
    let dir = TempDir::new().unwrap();
    let path = with_env("XDG_CONFIG_HOME", Some(dir.path()), primary_config_path).unwrap();
    assert_eq!(path, dir.path().join("lokr").join("lokr.yml"));
}

#[test]
fn default_is_one_hour_and_no_watchers() {
    let config = Config::default();
    assert_eq!(config.checkout.default_duration, Duration::from_secs(3600));
    assert_eq!(config.keys.idle_timeout, Duration::from_secs(3600));
    assert!(config.watch.is_empty());
}

#[test]
fn idle_timeout_is_read_and_zero_is_refused() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("c.yml");
    fs::write(&file, "keys:\n  idle-timeout: 15m\n").unwrap();
    let config = Config::load(Some(&file)).unwrap();
    assert_eq!(config.keys.idle_timeout, Duration::from_secs(15 * 60));
    fs::write(&file, "keys:\n  idle-timeout: 0s\n").unwrap();
    let err = Config::load(Some(&file)).unwrap_err();
    assert!(format!("{err:#}").contains("must be longer than 0s"), "{err:#}");
    fs::write(&file, "keys:\n  idle-timeout: never\n").unwrap();
    assert!(Config::load(Some(&file)).is_err());
}

#[test]
fn example_config_parses() {
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../lokr.example.yml");
    let config = Config::load(Some(&PathBuf::from(example))).unwrap();
    assert_eq!(config.checkout.default_duration, Duration::from_secs(3600));
    assert_eq!(config.keys.idle_timeout, Duration::from_secs(3600));
    assert_eq!(config.watch.len(), 1);
    assert_eq!(config.watch[0].patterns, vec!["*.pdf".to_string()]);
    assert_eq!(config.watch[0].archive, "statements.7z");
    assert_eq!(config.watch[0].debounce, Duration::from_secs(5));
}

#[test]
fn explicit_path_is_loaded() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("c.yml");
    fs::write(&file, "checkout:\n  default-duration: 90m\n").unwrap();
    let config = Config::load(Some(&file)).unwrap();
    assert_eq!(config.checkout.default_duration, Duration::from_secs(90 * 60));
}

#[test]
fn explicit_nonexistent_path_errors() {
    assert!(Config::load(Some(&PathBuf::from("/nonexistent/path.yml"))).is_err());
}

#[test]
fn malformed_yaml_is_a_loud_error_not_defaults() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("bad.yml");
    fs::write(&file, "checkout: [unterminated\n").unwrap();
    let err = Config::load(Some(&file)).unwrap_err();
    assert!(format!("{err:#}").contains("Failed to parse config file"), "{err:#}");
}

#[test]
fn malformed_primary_config_is_a_loud_error() {
    let dir = TempDir::new().unwrap();
    let lokr_dir = dir.path().join("lokr");
    fs::create_dir_all(&lokr_dir).unwrap();
    fs::write(lokr_dir.join("lokr.yml"), "watch: 7\n").unwrap();
    let result = with_env("XDG_CONFIG_HOME", Some(dir.path()), || Config::load(None));
    assert!(result.is_err());
}

#[test]
fn missing_config_falls_back_to_defaults() {
    let dir = TempDir::new().unwrap();
    let cwd_has_no_config = !PathBuf::from("lokr.yml").exists();
    assert!(cwd_has_no_config, "test assumes no ./lokr.yml in the crate dir");
    let config = with_env("XDG_CONFIG_HOME", Some(dir.path()), || Config::load(None)).unwrap();
    assert_eq!(config, Config::default());
}

#[test]
fn unknown_key_and_bad_duration_error() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("c.yml");
    fs::write(&file, "chekout: {}\n").unwrap();
    assert!(Config::load(Some(&file)).is_err());
    fs::write(&file, "checkout:\n  default-duration: soon\n").unwrap();
    assert!(Config::load(Some(&file)).is_err());
}

#[test]
fn expand_home_expands_only_a_leading_tilde() {
    let home = dirs::home_dir().unwrap();
    assert_eq!(
        expand_home(Path::new("~/Downloads/statements")).unwrap(),
        home.join("Downloads/statements")
    );
    assert_eq!(expand_home(Path::new("~")).unwrap(), home);
    assert_eq!(expand_home(Path::new("/srv/~/x")).unwrap(), PathBuf::from("/srv/~/x"));
    assert_eq!(expand_home(Path::new("~user/x")).unwrap(), PathBuf::from("~user/x"));
    assert_eq!(expand_home(Path::new("rel/x")).unwrap(), PathBuf::from("rel/x"));
}
