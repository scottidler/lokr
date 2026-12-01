//! The per-archive write lock: an exclusive `fd-lock` on `<lock dir>/<sha256 hex of the archive
//! identity>`. The lock dir is the caller's (the daemon passes `$XDG_RUNTIME_DIR/lokr/locks/`);
//! lokr-core never reads `XDG_RUNTIME_DIR`. Nothing is created beside the archive. A lock file is
//! never deleted: unlinking it lets a second writer lock a fresh inode while the first still holds
//! the old one.
//!
//! # Lock hierarchy
//!
//! Every lock a lokr path takes belongs to one level, and levels are taken top to bottom:
//!
//! 1. A daemon checkout op lock (a std `Mutex` per checkout), when the caller holds one: checkout
//!    reuse and settle take it before the archive lock; discard takes it with no archive lock.
//! 2. Archive locks, at most two. One is taken by [`with_archive_lock`]; two only by
//!    [`with_two_archive_locks`], which takes them in ascending lock-path order ([`lock_order`]:
//!    the hex sha256 of each identity), so two callers locking the same pair in opposite argument
//!    order never deadlock.
//! 3. The daemon checkout state mutex, taken briefly (`Checkouts::live_of`).
//!
//! A path may skip a level but never take one out of order: code holding an archive lock may take
//! the state mutex, never a blocking op lock, and never a further archive lock outside
//! [`with_two_archive_locks`].
//!
//! The one exception: checkout's `reuse_unheld_or_create` runs under the archive lock and may
//! `try_lock` a checkout's op lock. It never waits: on `WouldBlock` it releases the archive lock
//! and the checkout round runs again, taking the op lock first. A blocking op lock under an
//! archive lock is never allowed.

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
    with_lock_file(&locks.lock_path(archive), archive, body)
}

/// The lock files of `a` and `b` (archive identities) in the order [`with_two_archive_locks`]
/// takes them: ascending lock path. Symmetric: `lock_order(l, a, b) == lock_order(l, b, a)`.
pub fn lock_order(locks: &LockDir, a: &Path, b: &Path) -> [PathBuf; 2] {
    ordered(locks, a, b).map(|(lock, _)| lock)
}

/// Each archive with its lock file, in [`lock_order`].
fn ordered<'a>(locks: &LockDir, a: &'a Path, b: &'a Path) -> [(PathBuf, &'a Path); 2] {
    let mut order = [(locks.lock_path(a), a), (locks.lock_path(b), b)];
    order.sort();
    order
}

/// Run `body` while holding the exclusive locks of both `a` and `b` (archive identities), taken
/// in [`lock_order`] and released in reverse. Two archives sharing one lock file are
/// `SameArchive` (reported as `b`) and `body` never runs. Blocks until both locks are free.
pub fn with_two_archive_locks<T>(
    locks: &LockDir,
    a: &Path,
    b: &Path,
    body: impl FnOnce() -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    let [(first, first_archive), (second, second_archive)] = ordered(locks, a, b);
    if first == second {
        return Err(EngineError::SameArchive {
            archive: b.to_path_buf(),
        });
    }
    with_lock_file(&first, first_archive, || with_lock_file(&second, second_archive, body))
}

fn with_lock_file<T>(
    path: &Path,
    archive: &Path,
    body: impl FnOnce() -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|e| EngineError::io("cannot open lock file", path, e))?;
    let mut lock = fd_lock::RwLock::new(file);
    log::debug!("lock: waiting for {} ({})", archive.display(), path.display());
    let guard = lock.write().map_err(|e| EngineError::io("cannot lock", path, e))?;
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
    fn lock_order_is_symmetric() {
        let locks = LockDir::new("/run/user/1000/lokr/locks");
        let pairs = [
            ("/home/u/a.7z", "/home/u/b.7z"),
            ("/home/u/box.7z", "/home/u/inbox/archive.7z"),
            ("/z.7z", "/a.7z"),
            ("/srv/vault.7z", "/srv/old.7z"),
            ("/tmp/x", "/tmp/y"),
        ];
        let mut saw_swap = false;
        for (a, b) in pairs {
            let (a, b) = (Path::new(a), Path::new(b));
            let forward = lock_order(&locks, a, b);
            assert_eq!(forward, lock_order(&locks, b, a), "{a:?} {b:?}");
            assert!(forward[0] < forward[1], "ascending: {forward:?}");
            saw_swap |= forward[0] != locks.lock_path(a);
        }
        assert!(
            saw_swap,
            "the pairs must include one whose argument order is not lock order"
        );
    }

    #[test]
    fn opposite_order_lockers_do_not_deadlock() {
        let dir = tempfile::tempdir().unwrap();
        let locks_dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(locks_dir.path());
        let a = dir.path().join("a.7z");
        let b = dir.path().join("b.7z");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let (done_tx, done_rx) = mpsc::channel();
        for (first, second) in [(a.clone(), b.clone()), (b, a)] {
            let (locks, barrier, done_tx) = (locks.clone(), barrier.clone(), done_tx.clone());
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..200 {
                    with_two_archive_locks(&locks, &first, &second, || {
                        std::thread::yield_now();
                        Ok(())
                    })
                    .unwrap();
                }
                done_tx.send(()).unwrap();
            });
        }
        for _ in 0..2 {
            done_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("both lockers finish: opposite argument order must not deadlock");
        }
    }

    #[test]
    fn two_locks_hold_both_archives() {
        let dir = tempfile::tempdir().unwrap();
        let locks_dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(locks_dir.path());
        let a = dir.path().join("a.7z");
        let b = dir.path().join("b.7z");
        let held = with_two_archive_locks(&locks, &a, &b, || {
            Ok([&a, &b].map(|archive| {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(locks.lock_path(archive))
                    .unwrap();
                fd_lock::RwLock::new(file).try_write().is_ok()
            }))
        })
        .unwrap();
        assert_eq!(held, [false, false], "both locks are held while the body runs");
        with_two_archive_locks(&locks, &b, &a, || Ok(())).unwrap();
    }

    #[test]
    fn two_locks_refuse_one_archive() {
        let dir = tempfile::tempdir().unwrap();
        let locks_dir = tempfile::tempdir().unwrap();
        let locks = LockDir::new(locks_dir.path());
        let archive = dir.path().join("x.7z");
        // On a thread with a deadline: locking one file twice would block forever, and a hang
        // must fail this test, not stall the suite.
        let (tx, rx) = mpsc::channel();
        let (thread_locks, thread_archive) = (locks.clone(), archive.clone());
        std::thread::spawn(move || {
            let mut ran = false;
            let result = with_two_archive_locks(&thread_locks, &thread_archive, &thread_archive, || {
                ran = true;
                Ok(())
            });
            tx.send((ran, result)).unwrap();
        });
        let (ran, result) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a pair naming one archive is refused, not locked twice");
        let err = result.unwrap_err();
        assert!(!ran, "the body must not run");
        assert!(
            matches!(&err, EngineError::SameArchive { archive: a } if *a == archive),
            "{err}"
        );
        assert_eq!(
            fs::read_dir(locks_dir.path()).unwrap().count(),
            0,
            "no lock file is opened for a refused pair"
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
