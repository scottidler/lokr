//! The per-archive write lock: an exclusive `fd-lock` on `<lock dir>/<sha256 hex of the archive
//! identity>`. The lock dir is the caller's (the daemon passes `$XDG_RUNTIME_DIR/lokr/locks/`);
//! lokr-core never reads `XDG_RUNTIME_DIR`. Nothing is created beside the archive. A lock file is
//! never deleted: unlinking it lets a second writer lock a fresh inode while the first still holds
//! the old one.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::error::EngineError;
use crate::names;

/// The directory holding the per-archive lock files. It must exist; the engine never creates it
/// (the daemon creates it 0700 under its runtime dir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockDir {
    path: PathBuf,
}

impl LockDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The lock file of `archive` (an archive identity).
    pub fn lock_path(&self, archive: &Path) -> PathBuf {
        names::lock_path(&self.path, archive)
    }
}

/// Run `body` while holding the exclusive lock of `archive` (an archive identity) in `locks`.
/// Blocks until the lock is free.
pub fn with_archive_lock<T>(
    locks: &LockDir,
    archive: &Path,
    body: impl FnOnce() -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    let path = locks.lock_path(archive);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| EngineError::io("cannot open lock file", &path, e))?;
    let mut lock = fd_lock::RwLock::new(file);
    log::debug!("lock: waiting for {} ({})", archive.display(), path.display());
    let guard = lock.write().map_err(|e| EngineError::io("cannot lock", &path, e))?;
    log::debug!("lock: holding {}", archive.display());
    let out = body();
    drop(guard);
    log::debug!("lock: released {}", archive.display());
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn lock_is_exclusive_while_held() {
        let dir = tempfile::tempdir().unwrap();
        let locks_dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(locks_dir.path());
        let archive = dir.path().join("x.7z");
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = {
            let (archive, locks) = (archive.clone(), locks.clone());
            std::thread::spawn(move || {
                with_archive_lock(&locks, &archive, || {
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
            .open(locks.lock_path(&archive))
            .unwrap();
        let mut other = fd_lock::RwLock::new(file);
        assert!(other.try_write().is_err(), "a second writer must not get the lock");
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(other.try_write().is_ok(), "the lock is free after the holder returns");
    }

    #[test]
    fn the_lock_file_is_in_the_lock_dir_and_nothing_is_beside_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let locks_dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(locks_dir.path());
        let archive = dir.path().join("x".repeat(names::NAME_MAX));
        with_archive_lock(&locks, &archive, || Ok(())).unwrap();
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            0,
            "nothing beside the archive"
        );
        let in_lock_dir: Vec<_> = fs::read_dir(locks_dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(in_lock_dir, vec![locks.lock_path(&archive)]);
    }

    #[test]
    fn a_missing_lock_dir_is_an_error_and_the_body_does_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(dir.path().join("no-such-dir"));
        let mut ran = false;
        let err = with_archive_lock(&locks, &dir.path().join("x.7z"), || {
            ran = true;
            Ok(())
        })
        .unwrap_err();
        assert!(!ran, "the body must not run");
        assert!(err.to_string().contains("cannot open lock file"), "{err}");
        assert!(
            !dir.path().join("no-such-dir").exists(),
            "the engine never creates the lock dir"
        );
    }

    #[test]
    fn body_error_is_returned_and_lock_released() {
        let dir = tempfile::tempdir().unwrap();
        let locks_dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(locks_dir.path());
        let archive = dir.path().join("x.7z");
        let err = with_archive_lock(&locks, &archive, || -> Result<(), EngineError> {
            Err(EngineError::EmptyPassword)
        })
        .unwrap_err();
        assert!(matches!(err, EngineError::EmptyPassword));
        with_archive_lock(&locks, &archive, || Ok(())).unwrap();
    }
}
