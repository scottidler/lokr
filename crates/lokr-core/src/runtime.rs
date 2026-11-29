//! Runtime paths shared by the CLI and the daemon: `$XDG_RUNTIME_DIR/lokr/` holds the socket,
//! the single-instance lock, the per-archive write locks and (Phase 5) the checkouts. There is no fallback: lokr needs the
//! systemd user session's runtime dir, which is a per-user tmpfs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use eyre::{Result, bail};

use crate::config::APP_NAME;

pub const SOCKET_FILE: &str = "daemon.sock";
pub const DAEMON_LOCK_FILE: &str = "daemon.lock";
pub const LOCKS_DIR: &str = "locks";

/// `$XDG_RUNTIME_DIR/lokr`. Unset, empty or relative `XDG_RUNTIME_DIR` is an error.
pub fn runtime_dir() -> Result<PathBuf> {
    runtime_dir_from(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// [`runtime_dir`] over an explicit `XDG_RUNTIME_DIR` value.
pub fn runtime_dir_from(xdg_runtime_dir: Option<OsString>) -> Result<PathBuf> {
    let Some(value) = xdg_runtime_dir.filter(|v| !v.is_empty()) else {
        bail!("XDG_RUNTIME_DIR is not set: lokr needs a systemd user session");
    };
    let base = PathBuf::from(value);
    if !base.is_absolute() {
        bail!("XDG_RUNTIME_DIR must be an absolute path, got {}", base.display());
    }
    Ok(base.join(APP_NAME))
}

/// The daemon's socket inside `runtime_dir`.
pub fn socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(SOCKET_FILE)
}

/// The daemon's single-instance lock inside `runtime_dir`.
pub fn daemon_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(DAEMON_LOCK_FILE)
}

/// The per-archive write locks' dir inside `runtime_dir`.
pub fn lock_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(LOCKS_DIR)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn runtime_dir_is_lokr_under_xdg_runtime_dir() {
        let dir = runtime_dir_from(Some("/run/user/1000".into())).unwrap();
        assert_eq!(dir, PathBuf::from("/run/user/1000/lokr"));
        assert_eq!(socket_path(&dir), PathBuf::from("/run/user/1000/lokr/daemon.sock"));
        assert_eq!(daemon_lock_path(&dir), PathBuf::from("/run/user/1000/lokr/daemon.lock"));
        assert_eq!(lock_dir(&dir), PathBuf::from("/run/user/1000/lokr/locks"));
    }

    #[test]
    fn unset_or_empty_runtime_dir_is_an_error() {
        for value in [None, Some(OsString::new())] {
            let err = runtime_dir_from(value).unwrap_err();
            assert!(err.to_string().contains("XDG_RUNTIME_DIR is not set"), "{err}");
        }
    }

    #[test]
    fn relative_runtime_dir_is_an_error() {
        let err = runtime_dir_from(Some("run/user".into())).unwrap_err();
        assert!(err.to_string().contains("absolute"), "{err}");
    }
}
