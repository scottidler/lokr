//! The plaintext staging root of `merge` and `passwd`, `$XDG_RUNTIME_DIR/lokr/merge/` (tmpfs). The
//! engine stages a merge source's decoded entries, or the entries of an archive being re-encrypted,
//! in its own fresh dir under this root and removes that dir when the operation ends. A daemon
//! killed mid-operation leaves its dir behind; the next daemon clears the root at startup, while
//! it holds the instance lock and before it serves anything.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use eyre::{Context, Result};

use crate::instance::prepare_runtime_dir;

/// The staging root inside lokr's runtime dir.
pub const MERGE_STAGING_DIR: &str = "merge";

/// The staging root, created `0700` when missing; an existing one must be a directory we own.
pub fn prepare_staging(runtime_dir: &Path, uid: u32) -> Result<PathBuf> {
    let root = runtime_dir.join(MERGE_STAGING_DIR);
    prepare_runtime_dir(&root, uid).with_context(|| format!("cannot prepare merge staging {}", root.display()))?;
    Ok(root)
}

/// Remove everything under the staging root: plaintext staged by a daemon that did not finish
/// its merge. Returns how many entries were removed.
pub fn clear_stale_staging(runtime_dir: &Path, uid: u32) -> Result<usize> {
    let root = prepare_staging(runtime_dir, uid)?;
    let mut removed = 0;
    for entry in fs::read_dir(&root).with_context(|| format!("cannot read {}", root.display()))? {
        let path = entry.with_context(|| format!("cannot read {}", root.display()))?.path();
        let is_dir = fs::symlink_metadata(&path)
            .with_context(|| format!("cannot stat {}", path.display()))?
            .is_dir();
        let result = if is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => {
                log::warn!(
                    "clear_stale_staging: removed {} left by an earlier daemon",
                    path.display()
                );
                removed += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot remove stale staging {}", path.display())),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn uid() -> u32 {
        nix::unistd::getuid().as_raw()
    }

    #[test]
    fn staging_root_is_created_private() {
        let dir = tempfile::tempdir().unwrap();
        let root = prepare_staging(dir.path(), uid()).unwrap();
        assert_eq!(root, dir.path().join("merge"));
        assert_eq!(fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn staging_root_that_is_a_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("merge"), b"not a dir").unwrap();
        assert!(prepare_staging(dir.path(), uid()).is_err());
    }

    #[test]
    fn stale_staging_is_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let root = prepare_staging(dir.path(), uid()).unwrap();
        fs::create_dir(root.join("123-0")).unwrap();
        fs::write(root.join("123-0").join("1"), b"plaintext").unwrap();
        fs::write(root.join("stray"), b"x").unwrap();
        assert_eq!(clear_stale_staging(dir.path(), uid()).unwrap(), 2);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        assert_eq!(clear_stale_staging(dir.path(), uid()).unwrap(), 0);
    }
}
