//! Single instance: the runtime dir (0700, ours, not a symlink), an exclusive `flock` on
//! `daemon.lock`, and the socket. Only the lock holder may remove a stale socket, so a second
//! daemon can never unlink the live daemon's socket (aka unlinks unconditionally; lokr does not).

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use eyre::{Context, Result, bail};
use lokr_core::engine::LockDir;
use lokr_core::runtime::{daemon_lock_path, lock_dir, socket_path};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};

/// Create `dir` with mode 0700, or check an existing one: it must be a real directory owned by
/// `uid`. A looser mode on our own directory is tightened to 0700.
pub fn prepare_runtime_dir(dir: &Path, uid: u32) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => log::debug!("prepare_runtime_dir: created {}", dir.display()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("cannot create {}", dir.display())),
    }
    let meta = fs::symlink_metadata(dir).with_context(|| format!("cannot stat {}", dir.display()))?;
    if !meta.file_type().is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    if meta.uid() != uid {
        bail!("{} is owned by uid {}, not {uid}", dir.display(), meta.uid());
    }
    if meta.mode() & 0o777 != 0o700 {
        log::warn!(
            "prepare_runtime_dir: {} had mode {:o}, setting 0700",
            dir.display(),
            meta.mode() & 0o777
        );
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot chmod 0700 {}", dir.display()))?;
    }
    Ok(())
}

/// The per-archive write locks' dir, `<runtime_dir>/locks`, created or checked like the runtime dir
/// itself (0700, owned by `uid`, not a symlink). Called before every use, like the merge staging
/// root, so a dir removed while the daemon runs is recreated rather than failing every write.
pub fn prepare_lock_dir(runtime_dir: &Path, uid: u32) -> Result<LockDir> {
    let dir = lock_dir(runtime_dir);
    prepare_runtime_dir(&dir, uid).with_context(|| format!("cannot prepare the lock dir {}", dir.display()))?;
    Ok(LockDir::new(dir))
}

/// Proof of being the one running daemon. Dropping it releases the lock; the lock file itself
/// is never deleted (a deleted lock file lets a second daemon lock a fresh inode).
#[derive(Debug)]
pub struct InstanceLock {
    lock: Flock<File>,
    runtime_dir: PathBuf,
}

impl InstanceLock {
    /// Take the exclusive lock on `<runtime_dir>/daemon.lock` without waiting. Another holder
    /// means another daemon is running: an error naming the lock file.
    pub fn acquire(runtime_dir: &Path) -> Result<Self> {
        let path = daemon_lock_path(runtime_dir);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        let lock = match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => lock,
            Err((_, Errno::EWOULDBLOCK)) => {
                bail!("another lokr-daemon is running (it holds {})", path.display())
            }
            Err((_, errno)) => return Err(errno).with_context(|| format!("cannot lock {}", path.display())),
        };
        log::info!("instance: holding {}", path.display());
        Ok(Self {
            lock,
            runtime_dir: runtime_dir.to_path_buf(),
        })
    }

    pub fn socket_path(&self) -> PathBuf {
        socket_path(&self.runtime_dir)
    }

    /// Remove a stale socket left by a dead daemon, then bind a fresh one, mode 0600. Only the
    /// lock holder can call this. A non-socket at the socket path is an error, never deleted.
    pub fn bind_socket(&self) -> Result<UnixListener> {
        lokr_core::runtime::check_socket_len(&self.runtime_dir)?;
        let path = self.socket_path();
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() => {
                log::info!("instance: removing stale socket {}", path.display());
                fs::remove_file(&path).with_context(|| format!("cannot remove stale socket {}", path.display()))?;
            }
            Ok(_) => bail!("{} exists and is not a socket", path.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot stat {}", path.display())),
        }
        let listener = UnixListener::bind(&path).with_context(|| format!("cannot bind {}", path.display()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("cannot chmod 0600 {}", path.display()))?;
        log::info!("instance: listening on {}", path.display());
        Ok(listener)
    }

    /// Remove the socket at shutdown. Only the lock holder can call this.
    pub fn remove_socket(&self) -> Result<()> {
        let path = self.socket_path();
        match fs::remove_file(&path) {
            Ok(()) => {
                log::info!("instance: removed {}", path.display());
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("cannot remove {}", path.display())),
        }
    }

    /// The locked file.
    pub fn lock_file(&self) -> &File {
        &self.lock
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::fs::symlink;

    use super::*;

    fn own_uid() -> u32 {
        nix::unistd::getuid().as_raw()
    }

    fn runtime() -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("lokr");
        prepare_runtime_dir(&dir, own_uid()).unwrap();
        (base, dir)
    }

    #[test]
    fn runtime_dir_is_created_0700() {
        let (base, dir) = runtime();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        drop(base);
    }

    #[test]
    fn loose_runtime_dir_is_tightened() {
        let (base, dir) = runtime();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        prepare_runtime_dir(&dir, own_uid()).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        drop(base);
    }

    #[test]
    fn runtime_dir_symlink_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = base.path().join("lokr");
        symlink(&real, &link).unwrap();
        let err = prepare_runtime_dir(&link, own_uid()).unwrap_err();
        assert!(err.to_string().contains("is not a directory"), "{err}");
    }

    #[test]
    fn foreign_owned_runtime_dir_is_refused() {
        let (base, dir) = runtime();
        let err = prepare_runtime_dir(&dir, own_uid() + 1).unwrap_err();
        assert!(err.to_string().contains("is owned by uid"), "{err}");
        drop(base);
    }

    #[test]
    fn second_instance_lock_is_refused() {
        let (base, dir) = runtime();
        let first = InstanceLock::acquire(&dir).unwrap();
        let err = InstanceLock::acquire(&dir).unwrap_err();
        assert!(err.to_string().contains("another lokr-daemon is running"), "{err}");
        drop(first);
        InstanceLock::acquire(&dir).unwrap();
        drop(base);
    }

    #[test]
    fn lock_file_mode_is_0600() {
        let (base, dir) = runtime();
        let lock = InstanceLock::acquire(&dir).unwrap();
        assert_eq!(lock.lock_file().metadata().unwrap().mode() & 0o777, 0o600);
        drop(base);
    }

    #[test]
    fn stale_socket_removed_by_holder() {
        let (base, dir) = runtime();
        let lock = InstanceLock::acquire(&dir).unwrap();
        drop(UnixListener::bind(lock.socket_path()).unwrap());
        assert!(lock.socket_path().exists(), "stale socket fixture missing");
        let listener = lock.bind_socket().unwrap();
        assert_eq!(fs::metadata(lock.socket_path()).unwrap().mode() & 0o777, 0o600);
        std::os::unix::net::UnixStream::connect(lock.socket_path()).unwrap();
        drop(listener);
        lock.remove_socket().unwrap();
        assert!(!lock.socket_path().exists());
        drop(base);
    }

    #[test]
    fn non_socket_at_socket_path_is_refused_and_kept() {
        let (base, dir) = runtime();
        let lock = InstanceLock::acquire(&dir).unwrap();
        fs::write(lock.socket_path(), b"not a socket").unwrap();
        let err = lock.bind_socket().unwrap_err();
        assert!(err.to_string().contains("is not a socket"), "{err}");
        assert_eq!(fs::read(lock.socket_path()).unwrap(), b"not a socket");
        drop(base);
    }
}
