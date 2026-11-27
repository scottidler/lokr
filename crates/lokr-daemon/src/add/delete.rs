//! Delete a source only once it is proven to be what the archive holds, without a race:
//!
//! 1. Rename it to its private delete name in the same directory (`.<name>.lokr-del-<pid>`),
//!    never over an existing file. An editor's atomic replace now lands on the original name, not
//!    on the file being checked.
//! 2. Hash the renamed file (opened without following a symlink). A match is unlinked.
//! 3. A mismatch is renamed back when the original name is free, else left under the private
//!    name. Either way the source is kept and reported.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lokr_core::digest::Sha256Digest;
use lokr_core::names::delete_staging_path;
use lokr_core::regular_file;
use nix::fcntl::{AT_FDCWD, RenameFlags, renameat2};

use crate::seams::AddSeams;

/// A source that was archived but not deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub path: PathBuf,
    /// Where the file is now.
    pub left_at: PathBuf,
    pub reason: String,
}

/// Delete `source` if its content still hashes to `archived`; otherwise keep it and say where.
pub fn delete_verified(source: &Path, archived: &Sha256Digest, seams: &AddSeams) -> Result<(), Kept> {
    let kept_at = |left_at: &Path, reason: String| Kept {
        path: source.to_path_buf(),
        left_at: left_at.to_path_buf(),
        reason,
    };
    seams
        .before_stage(source)
        .map_err(|e| kept_at(source, format!("not deleted: {e}")))?;
    let staged = delete_staging_path(source);
    rename_noreplace(source, &staged).map_err(|e| {
        kept_at(
            source,
            format!("not deleted: cannot rename to {}: {e}", staged.display()),
        )
    })?;
    log::debug!("delete_verified: {} staged as {}", source.display(), staged.display());

    let verdict = seams
        .after_stage(source, &staged)
        .and_then(|()| hash(&staged))
        .map(|digest| digest == *archived);
    match verdict {
        Ok(true) => match fs::remove_file(&staged) {
            Ok(()) => {
                log::debug!("delete_verified: {} deleted", source.display());
                Ok(())
            }
            Err(e) => Err(kept_at(&staged, format!("verified but cannot unlink: {e}"))),
        },
        Ok(false) => Err(restore(source, &staged, "changed after it was archived".to_string())),
        Err(e) => Err(restore(source, &staged, format!("cannot verify: {e}"))),
    }
}

/// Put a staged file back under its original name, unless that name was taken meanwhile.
fn restore(source: &Path, staged: &Path, reason: String) -> Kept {
    log::warn!("delete_verified: {} kept: {reason}", source.display());
    match rename_noreplace(staged, source) {
        Ok(()) => Kept {
            path: source.to_path_buf(),
            left_at: source.to_path_buf(),
            reason,
        },
        Err(e) => Kept {
            path: source.to_path_buf(),
            left_at: staged.to_path_buf(),
            reason: format!("{reason}; left under its delete name ({}: {e})", source.display()),
        },
    }
}

fn hash(path: &Path) -> io::Result<Sha256Digest> {
    let mut file = regular_file::open(path)?;
    Sha256Digest::of_reader(&mut file)
}

fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    renameat2(AT_FDCWD, from, AT_FDCWD, to, RenameFlags::RENAME_NOREPLACE).map_err(io::Error::from)
}

/// Remove `dirs` deepest first, each only if it is empty by then. A directory still holding a
/// kept source or a new file stays. Returns the directories removed.
pub fn remove_empty_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut ordered: Vec<&PathBuf> = dirs.iter().collect();
    ordered.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    let mut removed = Vec::new();
    for dir in ordered {
        match fs::remove_dir(dir) {
            Ok(()) => removed.push(dir.clone()),
            Err(e) if matches!(e.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => {
                log::debug!("remove_empty_dirs: {} stays: {e}", dir.display());
            }
            Err(e) => log::warn!("remove_empty_dirs: cannot remove {}: {e}", dir.display()),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn digest(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest::of(bytes)
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn matching_source_is_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        fs::write(&source, b"alpha").unwrap();
        delete_verified(&source, &digest(b"alpha"), &AddSeams::none()).unwrap();
        assert!(files_in(dir.path()).is_empty());
    }

    #[test]
    fn changed_source_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        fs::write(&source, b"alpha, edited").unwrap();
        let kept = delete_verified(&source, &digest(b"alpha"), &AddSeams::none()).unwrap_err();
        assert_eq!(kept.left_at, source);
        assert!(kept.reason.contains("changed"), "{}", kept.reason);
        assert_eq!(fs::read(&source).unwrap(), b"alpha, edited");
        assert_eq!(files_in(dir.path()), vec!["a.txt"]);
    }

    #[test]
    fn changed_source_with_name_taken_stays_under_delete_name() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        fs::write(&source, b"alpha").unwrap();
        let seams = AddSeams {
            after_stage: Some(Box::new(|source, staged| {
                fs::write(staged, b"written through an open fd")?;
                fs::write(source, b"an editor's new file")
            })),
            ..AddSeams::none()
        };
        let kept = delete_verified(&source, &digest(b"alpha"), &seams).unwrap_err();
        assert_eq!(kept.left_at, delete_staging_path(&source));
        assert_eq!(fs::read(&kept.left_at).unwrap(), b"written through an open fd");
        assert_eq!(fs::read(&source).unwrap(), b"an editor's new file");
    }

    #[test]
    fn replaced_after_staging_deletes_only_the_archived_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        fs::write(&source, b"alpha").unwrap();
        let seams = AddSeams {
            after_stage: Some(Box::new(|source, _| fs::write(source, b"replacement"))),
            ..AddSeams::none()
        };
        delete_verified(&source, &digest(b"alpha"), &seams).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"replacement");
        assert_eq!(files_in(dir.path()), vec!["a.txt"]);
    }

    #[test]
    fn symlink_swapped_in_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        fs::write(&target, b"alpha").unwrap();
        let source = dir.path().join("a.txt");
        std::os::unix::fs::symlink(&target, &source).unwrap();
        let kept = delete_verified(&source, &digest(b"alpha"), &AddSeams::none()).unwrap_err();
        assert!(kept.reason.contains("cannot verify"), "{}", kept.reason);
        assert!(fs::symlink_metadata(&source).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"alpha");
    }

    #[test]
    fn stale_delete_name_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        fs::write(&source, b"alpha").unwrap();
        fs::write(delete_staging_path(&source), b"someone else's").unwrap();
        let kept = delete_verified(&source, &digest(b"alpha"), &AddSeams::none()).unwrap_err();
        assert_eq!(kept.left_at, source);
        assert_eq!(fs::read(delete_staging_path(&source)).unwrap(), b"someone else's");
        assert_eq!(fs::read(&source).unwrap(), b"alpha");
    }

    #[test]
    fn empty_dirs_go_bottom_up_and_non_empty_stay() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("docs");
        let empty = top.join("a").join("b");
        let kept = top.join("k");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("still-here.txt"), b"x").unwrap();
        let removed = remove_empty_dirs(&[top.clone(), top.join("a"), empty.clone(), kept.clone()]);
        assert_eq!(removed, vec![empty, top.join("a")]);
        assert!(top.exists() && kept.exists());

        fs::remove_file(kept.join("still-here.txt")).unwrap();
        assert_eq!(remove_empty_dirs(&[top.clone(), kept.clone()]), vec![kept, top]);
    }
}
