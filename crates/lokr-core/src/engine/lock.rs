//! The per-archive write lock: an exclusive `fd-lock` on `<archive>.lokr-lock`. The lock file is
//! never deleted: unlinking a lock file lets a second writer lock a fresh inode while the first
//! still holds the old one.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::error::EngineError;
use crate::names;

/// Run `body` while holding the exclusive lock of `archive` (an archive identity). Blocks until
/// the lock is free.
pub fn with_archive_lock<T>(archive: &Path, body: impl FnOnce() -> Result<T, EngineError>) -> Result<T, EngineError> {
    let path = names::lock_path(archive);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| EngineError::io("cannot open lock file", &path, e))?;
    let mut lock = fd_lock::RwLock::new(file);
    log::debug!("lock: waiting for {}", path.display());
    let guard = lock.write().map_err(|e| EngineError::io("cannot lock", &path, e))?;
    log::debug!("lock: holding {}", path.display());
    let out = body();
    drop(guard);
    log::debug!("lock: released {}", path.display());
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn lock_is_exclusive_while_held() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("x.7z");
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = {
            let archive = archive.clone();
            std::thread::spawn(move || {
                with_archive_lock(&archive, || {
                    held_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    Ok(())
                })
                .unwrap();
            })
        };
        held_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(names::lock_path(&archive))
            .unwrap();
        let mut other = fd_lock::RwLock::new(file);
        assert!(other.try_write().is_err(), "a second writer must not get the lock");
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(other.try_write().is_ok(), "the lock is free after the holder returns");
    }

    #[test]
    fn body_error_is_returned_and_lock_released() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("x.7z");
        let err = with_archive_lock(&archive, || -> Result<(), EngineError> {
            Err(EngineError::EmptyPassword)
        })
        .unwrap_err();
        assert!(matches!(err, EngineError::EmptyPassword));
        with_archive_lock(&archive, || Ok(())).unwrap();
    }
}
