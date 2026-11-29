//! Change detection (D2): the archive a write publishes over, or deletes sources on the strength
//! of, must be the one it opened. The lock serializes writers in one lock domain (one user's
//! daemon); this catches an observed change by a writer outside it (another user's daemon on a
//! shared archive). It does not serialize: two writers in different lock domains can both pass the
//! check before either renames, and the later rename wins.

use std::ffi::CString;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::error::EngineError;

/// What identifies one version of an archive file: `(dev, ino, size, mtime_ns)`. A publish renames
/// a new inode into place, so any write by another lokr changes `ino`; an in-place rewrite by
/// another tool changes `size` or `mtime_ns`. A checkout keeps the stamp it extracted from, so
/// `checkin --prune` can tell whether the archive changed since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveStamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    /// Modification time in nanoseconds since the epoch.
    pub mtime_ns: i128,
}

const NANOS_PER_SEC: i128 = 1_000_000_000;

impl ArchiveStamp {
    /// The stamp of an opened archive, from `fstat` on its fd (never a second lookup of the path).
    pub fn of(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.size(),
            mtime_ns: i128::from(metadata.mtime()) * NANOS_PER_SEC + i128::from(metadata.mtime_nsec()),
        }
    }
}

/// The stamp of the file at `archive` now, `None` when it cannot be read. Taken under the archive
/// lock right after a write, so it is the stamp of what that write published.
pub(crate) fn current(archive: &Path) -> Option<ArchiveStamp> {
    match fs::metadata(archive) {
        Ok(metadata) => Some(ArchiveStamp::of(&metadata)),
        Err(e) => {
            log::warn!("stamp: cannot stat {}: {e}", archive.display());
            None
        }
    }
}

/// `Ok` when the file at `archive` still carries `opened`; otherwise
/// [`EngineError::ArchiveChanged`]. A missing archive has changed too.
pub(crate) fn ensure_unchanged(archive: &Path, opened: &ArchiveStamp) -> Result<(), EngineError> {
    let changed = || EngineError::ArchiveChanged {
        archive: archive.to_path_buf(),
    };
    match fs::metadata(archive) {
        Ok(now) if ArchiveStamp::of(&now) == *opened => Ok(()),
        Ok(now) => {
            log::warn!(
                "stamp: {} changed since it was opened: {opened:?} -> {:?}",
                archive.display(),
                ArchiveStamp::of(&now)
            );
            Err(changed())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::warn!("stamp: {} is gone since it was opened", archive.display());
            Err(changed())
        }
        Err(e) => Err(EngineError::io("cannot stat archive", archive, e)),
    }
}

/// `renameat2(RENAME_NOREPLACE)`: publish a new archive only if nothing took its path meanwhile.
/// `EEXIST` when the path exists.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both arguments are valid NUL-terminated C strings that outlive the call; AT_FDCWD
    // resolves them like rename(2) does.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs::File;

    use super::*;

    fn stamp_of(path: &Path) -> ArchiveStamp {
        ArchiveStamp::of(&File::open(path).unwrap().metadata().unwrap())
    }

    #[test]
    fn an_untouched_file_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.7z");
        fs::write(&path, b"archive").unwrap();
        ensure_unchanged(&path, &stamp_of(&path)).unwrap();
    }

    #[test]
    fn a_replaced_a_grown_or_a_removed_file_has_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.7z");
        fs::write(&path, b"archive").unwrap();
        let opened = stamp_of(&path);

        let other = dir.path().join("other");
        fs::write(&other, b"archive").unwrap();
        fs::rename(&other, &path).unwrap();
        assert!(matches!(
            ensure_unchanged(&path, &opened),
            Err(EngineError::ArchiveChanged { .. })
        ));

        let opened = stamp_of(&path);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| io::Write::write_all(&mut f, b"!"))
            .unwrap();
        assert!(matches!(
            ensure_unchanged(&path, &opened),
            Err(EngineError::ArchiveChanged { .. })
        ));

        let opened = stamp_of(&path);
        fs::remove_file(&path).unwrap();
        assert!(matches!(
            ensure_unchanged(&path, &opened),
            Err(EngineError::ArchiveChanged { .. })
        ));
    }

    #[test]
    fn current_reads_the_stamp_and_a_missing_file_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.7z");
        fs::write(&path, b"archive").unwrap();
        assert_eq!(current(&path), Some(stamp_of(&path)));
        assert_eq!(current(&path).unwrap().size, 7);
        assert_eq!(current(&dir.path().join("missing")), None);
    }

    #[test]
    fn mtime_ns_carries_the_nanoseconds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.7z");
        fs::write(&path, b"archive").unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let expected = i128::from(metadata.mtime()) * NANOS_PER_SEC + i128::from(metadata.mtime_nsec());
        assert_eq!(ArchiveStamp::of(&metadata).mtime_ns, expected);
    }

    #[test]
    fn rename_noreplace_refuses_an_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::write(&from, b"new").unwrap();
        fs::write(&to, b"theirs").unwrap();
        let err = rename_noreplace(&from, &to).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"theirs");
        fs::remove_file(&to).unwrap();
        rename_noreplace(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"new");
    }
}
