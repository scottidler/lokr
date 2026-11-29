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

/// The longest socket path `bind(2)` and `connect(2)` take: `sockaddr_un.sun_path` is 108 bytes and
/// holds the NUL.
pub const MAX_SOCKET_PATH_BYTES: usize = 107;

/// Refuse a runtime dir whose socket path is too long for a unix socket, in words naming the fix,
/// instead of the kernel's `path must be shorter than SUN_LEN`.
pub fn check_socket_len(runtime_dir: &Path) -> Result<()> {
    let socket = socket_path(runtime_dir);
    let len = socket.as_os_str().len();
    if len > MAX_SOCKET_PATH_BYTES {
        bail!(
            "the socket path {} is {len} bytes, too long for a unix socket (the limit is {MAX_SOCKET_PATH_BYTES}); \
             use a shorter XDG_RUNTIME_DIR",
            socket.display()
        );
    }
    Ok(())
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

    /// A runtime dir whose socket path is exactly `len` bytes.
    fn runtime_dir_with_socket_len(len: usize) -> PathBuf {
        let tail = Path::new(SOCKET_FILE).as_os_str().len() + 1;
        let dir_len = len - tail;
        PathBuf::from(format!("/{}", "a".repeat(dir_len - 1)))
    }

    #[test]
    fn socket_path_of_107_bytes_is_accepted_and_108_refused() {
        let ok = runtime_dir_with_socket_len(107);
        assert_eq!(socket_path(&ok).as_os_str().len(), 107);
        check_socket_len(&ok).unwrap();
        let long = runtime_dir_with_socket_len(108);
        let err = check_socket_len(&long).unwrap_err();
        assert!(err.to_string().contains("too long for a unix socket"), "{err}");
    }

    #[test]
    fn a_120_byte_xdg_runtime_dir_is_too_long_for_a_socket() {
        let xdg = format!("/{}", "r".repeat(119));
        assert_eq!(xdg.len(), 120);
        let dir = runtime_dir_from(Some(xdg.into())).unwrap();
        let err = check_socket_len(&dir).unwrap_err();
        assert!(err.to_string().contains("too long for a unix socket"), "{err}");
        assert!(err.to_string().contains("XDG_RUNTIME_DIR"), "{err}");
    }
}
