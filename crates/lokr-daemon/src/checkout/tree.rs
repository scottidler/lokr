//! A checkout directory on disk: list its files with their content digests, unlink the files the
//! archive already holds, and remove the tree once no file is left.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use eyre::{Context, Result, eyre};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine;
use lokr_core::entry::validate_entry_name;
use lokr_core::{names, regular_file};

use crate::add::delete_verified;
use crate::seams::AddSeams;

/// A regular file in a checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutFile {
    /// Its path relative to the checkout dir: the entry name it is written back under.
    pub name: String,
    pub path: PathBuf,
    pub sha256: Sha256Digest,
}

/// Every regular file under `dir`, sorted by name. Symlinks, FIFOs, sockets and devices are not
/// archive content: they are logged and skipped (never followed). lokr's own helper files
/// ([`names::is_lokr_internal`]: the lock, temp archive and delete staging files a write to an
/// archive inside the checkout leaves beside it) are skipped too. A name that cannot be an entry
/// name (not UTF-8, a backslash) is an error, so it is never silently dropped.
pub fn scan(dir: &Path) -> Result<Vec<CheckoutFile>> {
    let mut files = Vec::new();
    walk(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<CheckoutFile>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("cannot list {}", dir.display()))? {
        let entry = entry.with_context(|| format!("cannot list {}", dir.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("cannot stat {}", path.display()))?;
        if file_type.is_dir() {
            walk(root, &path, files)?;
        } else if names::is_lokr_internal(&path) {
            log::debug!("scan: {} is a lokr helper file; it is not written back", path.display());
        } else if file_type.is_file() {
            let name = entry_name(root, &path)?;
            match hash(&path) {
                Ok(sha256) => files.push(CheckoutFile { name, path, sha256 }),
                // Removed or replaced by a symlink between the listing and the open.
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound) => {
                    log::debug!("scan: {} vanished", path.display());
                }
                Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
            }
        } else {
            log::warn!("scan: {} is not a regular file; it is not written back", path.display());
        }
    }
    Ok(())
}

fn entry_name(root: &Path, path: &Path) -> Result<String> {
    let relative = path.strip_prefix(root).context("checkout file outside its dir")?;
    let name = relative
        .to_str()
        .ok_or_else(|| eyre!("{} is not valid UTF-8 and cannot be written back", path.display()))?;
    validate_entry_name(name).with_context(|| format!("{} cannot be written back", path.display()))?;
    Ok(name.to_string())
}

pub fn hash(path: &Path) -> io::Result<Sha256Digest> {
    let mut file = regular_file::open(path)?;
    Sha256Digest::of_reader(&mut file)
}

/// Files of `files` that differ from what the archive holds for them (`saved`), or are new.
pub fn unsaved<'a>(files: &'a [CheckoutFile], saved: &BTreeMap<String, Sha256Digest>) -> Vec<&'a CheckoutFile> {
    files
        .iter()
        .filter(|file| saved.get(&file.name) != Some(&file.sha256))
        .collect()
}

/// Unlink each file under `dir` whose content is what the archive holds for it. Each file is
/// renamed to a private name, hashed and only then unlinked, so an editor's atomic save that lands
/// meanwhile is never the file removed. Returns how many were unlinked.
pub fn unlink_saved(dir: &Path, saved: &BTreeMap<String, Sha256Digest>) -> Result<usize> {
    let mut unlinked = 0;
    for file in scan(dir)? {
        let Some(archived) = saved.get(&file.name) else {
            continue;
        };
        if *archived != file.sha256 {
            continue;
        }
        match delete_verified(&file.path, archived, &AddSeams::none()) {
            Ok(()) => unlinked += 1,
            Err(kept) => log::debug!("unlink_saved: {} stays: {}", kept.path.display(), kept.reason),
        }
    }
    Ok(unlinked)
}

/// Remove `dir` bottom-up when no regular file is left in it: directories with `rmdir` (which
/// fails on anything that appeared meanwhile), other non-files (symlinks, FIFOs) with a warning,
/// and the lock file of an archive that is no longer there (see [`remove_orphan_lock`]). Returns
/// whether `dir` is gone.
pub fn remove_if_settled(dir: &Path) -> Result<bool> {
    let settled = remove_below(dir)?;
    if !settled {
        return Ok(false);
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e).with_context(|| format!("cannot remove {}", dir.display())),
    }
}

fn remove_below(dir: &Path) -> Result<bool> {
    let mut settled = true;
    for entry in fs::read_dir(dir).with_context(|| format!("cannot list {}", dir.display()))? {
        let entry = entry.with_context(|| format!("cannot list {}", dir.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("cannot stat {}", path.display()))?;
        if file_type.is_dir() {
            if remove_below(&path)? {
                match fs::remove_dir(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => settled = false,
                    Err(e) => return Err(e).with_context(|| format!("cannot remove {}", path.display())),
                }
            } else {
                settled = false;
            }
        } else if file_type.is_file() {
            if !remove_orphan_lock(&path)? {
                settled = false;
            }
        } else {
            log::warn!("remove_if_settled: removing non-file {}", path.display());
            fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    Ok(settled)
}

/// Unlink `path` when it is the lock file of an archive that no longer exists, holding that lock
/// while it unlinks, so no write to the archive is in flight. Returns whether it was removed. A
/// lock file is otherwise never deleted (`engine::lock`); a checkout dir that is being removed is
/// the one place its archive is gone for good.
fn remove_orphan_lock(path: &Path) -> Result<bool> {
    let Some(archive) = names::archive_of_lock(path) else {
        return Ok(false);
    };
    if fs::symlink_metadata(&archive).is_ok() {
        return Ok(false);
    }
    let removed = engine::with_archive_lock(&archive, || {
        if fs::symlink_metadata(&archive).is_ok() {
            return Ok(Ok(false));
        }
        Ok(match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e),
        })
    })
    .with_context(|| format!("cannot lock {}", archive.display()))?
    .with_context(|| format!("cannot remove the orphan lock file {}", path.display()))?;
    if removed {
        log::debug!("remove_if_settled: removed orphan lock file {}", path.display());
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("co");
        fs::create_dir_all(root.join("d/empty-dir")).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("d/b.txt"), b"bravo").unwrap();
        (dir, root)
    }

    fn saved(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Sha256Digest> {
        pairs
            .iter()
            .map(|(n, b)| (n.to_string(), Sha256Digest::of(b)))
            .collect()
    }

    #[test]
    fn scan_lists_regular_files_with_digests_and_skips_symlinks() {
        let (dir, root) = tree();
        std::os::unix::fs::symlink(root.join("a.txt"), root.join("link")).unwrap();
        let files = scan(&root).unwrap();
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "d/b.txt"]);
        assert_eq!(files[1].sha256, Sha256Digest::of(b"bravo"));
        drop(dir);
    }

    #[test]
    fn scan_refuses_a_name_that_cannot_be_an_entry() {
        let (dir, root) = tree();
        fs::write(root.join("back\\slash"), b"x").unwrap();
        let err = scan(&root).unwrap_err();
        assert!(format!("{err:#}").contains("cannot be written back"), "{err:#}");
        drop(dir);
    }

    #[test]
    fn scan_skips_lokr_helper_files() {
        let (dir, root) = tree();
        for helper in ["inner.7z.lokr-lock", ".inner.7z.lokr-tmp-42", "d/.b.txt.lokr-del-7"] {
            fs::write(root.join(helper), b"").unwrap();
        }
        let names: Vec<_> = scan(&root).unwrap().into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["a.txt", "d/b.txt"]);
        drop(dir);
    }

    #[test]
    fn remove_if_settled_removes_an_orphan_lock_but_not_a_live_one() {
        let (dir, root) = tree();
        fs::remove_file(root.join("a.txt")).unwrap();
        fs::remove_file(root.join("d/b.txt")).unwrap();
        fs::write(root.join("kept.7z"), b"archive").unwrap();
        fs::write(root.join("kept.7z.lokr-lock"), b"").unwrap();
        fs::write(root.join("d/gone.7z.lokr-lock"), b"").unwrap();
        assert!(!remove_if_settled(&root).unwrap(), "kept.7z is still there");
        assert!(
            root.join("kept.7z.lokr-lock").exists(),
            "its archive exists, so its lock stays"
        );
        assert!(!root.join("d/gone.7z.lokr-lock").exists(), "orphan lock removed");

        fs::remove_file(root.join("kept.7z")).unwrap();
        assert!(remove_if_settled(&root).unwrap());
        assert!(!root.exists());
        drop(dir);
    }

    #[test]
    fn unsaved_is_edited_or_new() {
        let (dir, root) = tree();
        fs::write(root.join("new.txt"), b"new").unwrap();
        let files = scan(&root).unwrap();
        let got: Vec<_> = unsaved(&files, &saved(&[("a.txt", b"alpha"), ("d/b.txt", b"old")]))
            .into_iter()
            .map(|f| f.name.clone())
            .collect();
        assert_eq!(got, vec!["d/b.txt", "new.txt"]);
        drop(dir);
    }

    #[test]
    fn unlink_saved_removes_only_matching_files_then_the_tree_goes() {
        let (dir, root) = tree();
        let n = unlink_saved(&root, &saved(&[("a.txt", b"alpha"), ("d/b.txt", b"edited")])).unwrap();
        assert_eq!(n, 1);
        assert!(!root.join("a.txt").exists());
        assert!(root.join("d/b.txt").exists());
        assert!(!remove_if_settled(&root).unwrap(), "a file is left");
        assert!(root.join("d/b.txt").exists());

        fs::remove_file(root.join("d/b.txt")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", root.join("d/dangling")).unwrap();
        assert!(remove_if_settled(&root).unwrap());
        assert!(!root.exists());
        drop(dir);
    }
}
