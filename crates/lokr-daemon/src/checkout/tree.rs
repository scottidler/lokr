//! A checkout directory on disk: list its files with their content digests, unlink the files the
//! archive already holds, and remove the tree once no file is left.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use eyre::{Context, Result, eyre};
use lokr_core::digest::Sha256Digest;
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
/// archive content: they are logged and skipped (never followed). A file named like one of lokr's
/// own helper files ([`names::is_lokr_internal`]: the temp archive and delete staging files a
/// write to an archive inside the checkout leaves beside it, a legacy lock sidecar) is skipped
/// unless `archived` holds its name: then it is an entry the checkout extracted (an archive can
/// hold such a name, from `mv`, `merge` or another tool), and scanning it is what keeps
/// [`lost`] from counting it as deleted. A name that cannot be an entry name (not UTF-8, a
/// backslash) is an error, so it is never silently dropped.
pub fn scan(dir: &Path, archived: &BTreeMap<String, Sha256Digest>) -> Result<Vec<CheckoutFile>> {
    let mut files = Vec::new();
    walk(dir, dir, archived, &mut files)?;
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

fn walk(
    root: &Path,
    dir: &Path,
    archived: &BTreeMap<String, Sha256Digest>,
    files: &mut Vec<CheckoutFile>,
) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("cannot list {}", dir.display()))? {
        let entry = entry.with_context(|| format!("cannot list {}", dir.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("cannot stat {}", path.display()))?;
        if file_type.is_dir() {
            walk(root, &path, archived, files)?;
        } else if names::is_lokr_internal(&path) && !is_archived(root, &path, archived) {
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

/// Whether `path` under `root` is the file of an entry `archived` holds.
fn is_archived(root: &Path, path: &Path, archived: &BTreeMap<String, Sha256Digest>) -> bool {
    path.strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .is_some_and(|name| archived.contains_key(name))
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

/// What the checkout at `dir` lost: each name of `saved` with no file in `files`. A lost file whose
/// ancestor directory is gone from `dir` is stood for by the topmost gone ancestor, which takes its
/// subtree with it. An ancestor that exists as something other than a directory is not gone: the
/// file is then lost under its own name.
pub fn lost(dir: &Path, files: &[CheckoutFile], saved: &BTreeMap<String, Sha256Digest>) -> Result<BTreeSet<String>> {
    let present: BTreeSet<&str> = files.iter().map(|file| file.name.as_str()).collect();
    let mut lost = BTreeSet::new();
    for name in saved.keys().filter(|name| !present.contains(name.as_str())) {
        let mut gone = None;
        for (at, _) in name.match_indices('/') {
            let ancestor = &name[..at];
            match fs::symlink_metadata(dir.join(ancestor)) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    gone = Some(ancestor);
                    break;
                }
                Err(e) => return Err(e).with_context(|| format!("cannot stat {}", dir.join(ancestor).display())),
            }
        }
        lost.insert(gone.unwrap_or(name).to_string());
    }
    if !lost.is_empty() {
        log::debug!("lost: {} names gone from {}", lost.len(), dir.display());
    }
    Ok(lost)
}

/// Unlink each file under `dir` whose content is what the archive holds for it. Each file is
/// renamed to a private name, hashed and only then unlinked, so an editor's atomic save that lands
/// meanwhile is never the file removed. Returns how many were unlinked.
pub fn unlink_saved(dir: &Path, saved: &BTreeMap<String, Sha256Digest>) -> Result<usize> {
    let mut unlinked = 0;
    for file in scan(dir, saved)? {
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
/// and a legacy lock sidecar (see [`remove_legacy_sidecar`]). Returns whether `dir` is gone.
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
            if !remove_legacy_sidecar(&path)? {
                settled = false;
            }
        } else {
            log::warn!("remove_if_settled: removing non-file {}", path.display());
            fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    Ok(settled)
}

/// Unlink `path` when it is a legacy `<archive>.lokr-lock` sidecar: an empty file an earlier
/// build created beside an archive it locked (a nested checkout's `inner.7z.lokr-lock`). Locks
/// live in the runtime dir now, so no writer holds one; left alone it would keep a checkout
/// recovered from before the upgrade from ever settling. Returns whether it was removed. A file
/// with that name but with bytes is not lokr's, and stays.
fn remove_legacy_sidecar(path: &Path) -> Result<bool> {
    if !names::is_legacy_lock_sidecar(path) {
        return Ok(false);
    }
    let meta = fs::symlink_metadata(path).with_context(|| format!("cannot stat {}", path.display()))?;
    if meta.len() != 0 {
        return Ok(false);
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("cannot remove the legacy lock sidecar {}", path.display())),
    }
    log::info!("remove_if_settled: removed legacy lock sidecar {}", path.display());
    Ok(true)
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
    fn lost_names_gone_files_and_a_gone_dir_stands_for_its_subtree() {
        let (dir, root) = tree();
        let saved = saved(&[
            ("a.txt", b"alpha"),
            ("d/b.txt", b"bravo"),
            ("d/gone.txt", b"g"),
            ("x/y/z.txt", b"z"),
            ("x/y/w.txt", b"w"),
            ("one.log", b"log"),
        ]);
        let files = scan(&root, &BTreeMap::new()).unwrap();
        let lost: Vec<String> = lost(&root, &files, &saved).unwrap().into_iter().collect();
        assert_eq!(lost, ["d/gone.txt", "one.log", "x"]);
        drop(dir);
    }

    #[test]
    fn lost_is_empty_when_every_file_is_there_and_ignores_new_files() {
        let (dir, root) = tree();
        fs::write(root.join("new.txt"), b"new").unwrap();
        let saved = saved(&[("a.txt", b"edited at checkout time"), ("d/b.txt", b"bravo")]);
        let files = scan(&root, &BTreeMap::new()).unwrap();
        assert!(lost(&root, &files, &saved).unwrap().is_empty());
        drop(dir);
    }

    #[test]
    fn lost_under_an_ancestor_that_became_a_file_keeps_its_own_name() {
        let (dir, root) = tree();
        fs::write(root.join("x"), b"now a file").unwrap();
        let saved = saved(&[("x/y.txt", b"y")]);
        let files = scan(&root, &BTreeMap::new()).unwrap();
        let lost: Vec<String> = lost(&root, &files, &saved).unwrap().into_iter().collect();
        assert_eq!(lost, ["x/y.txt"]);
        drop(dir);
    }

    #[test]
    fn scan_lists_regular_files_with_digests_and_skips_symlinks() {
        let (dir, root) = tree();
        std::os::unix::fs::symlink(root.join("a.txt"), root.join("link")).unwrap();
        let files = scan(&root, &BTreeMap::new()).unwrap();
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "d/b.txt"]);
        assert_eq!(files[1].sha256, Sha256Digest::of(b"bravo"));
        drop(dir);
    }

    #[test]
    fn scan_refuses_a_name_that_cannot_be_an_entry() {
        let (dir, root) = tree();
        fs::write(root.join("back\\slash"), b"x").unwrap();
        let err = scan(&root, &BTreeMap::new()).unwrap_err();
        assert!(format!("{err:#}").contains("cannot be written back"), "{err:#}");
        drop(dir);
    }

    #[test]
    fn scan_skips_lokr_helper_files() {
        let (dir, root) = tree();
        for helper in ["inner.7z.lokr-lock", ".inner.7z.lokr-tmp-42", "d/.b.txt.lokr-del-7"] {
            fs::write(root.join(helper), b"").unwrap();
        }
        let names: Vec<_> = scan(&root, &BTreeMap::new())
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, vec!["a.txt", "d/b.txt"]);
        drop(dir);
    }

    /// Staff-engineer audit, P1: a helper-named file the archive holds is an extracted entry, so
    /// the scan lists it and `lost` does not count it as deleted. Other helper names stay skipped.
    #[test]
    fn scan_lists_a_helper_named_file_the_archive_holds() {
        let (dir, root) = tree();
        fs::write(root.join("report.lokr-lock"), b"quarterly").unwrap();
        fs::write(root.join("d/.b.txt.lokr-del-7"), b"").unwrap();
        let archived = saved(&[
            ("a.txt", b"alpha"),
            ("d/b.txt", b"bravo"),
            ("report.lokr-lock", b"quarterly"),
        ]);
        let files = scan(&root, &archived).unwrap();
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "d/b.txt", "report.lokr-lock"]);
        assert!(lost(&root, &files, &archived).unwrap().is_empty());
        assert_eq!(unlink_saved(&root, &archived).unwrap(), 3);
        assert!(!root.join("report.lokr-lock").exists());
        assert!(root.join("d/.b.txt.lokr-del-7").exists(), "not archived: skipped");
        drop(dir);
    }

    #[test]
    fn remove_if_settled_removes_an_empty_legacy_sidecar_but_not_one_with_bytes() {
        let (dir, root) = tree();
        fs::remove_file(root.join("a.txt")).unwrap();
        fs::remove_file(root.join("d/b.txt")).unwrap();
        fs::write(root.join("kept.7z.lokr-lock"), b"not lokr's").unwrap();
        fs::write(root.join("d/gone.7z.lokr-lock"), b"").unwrap();
        assert!(!remove_if_settled(&root).unwrap(), "a file with bytes is left");
        assert!(
            root.join("kept.7z.lokr-lock").exists(),
            "a sidecar name with bytes stays"
        );
        assert!(
            !root.join("d/gone.7z.lokr-lock").exists(),
            "the empty legacy sidecar is removed"
        );

        fs::remove_file(root.join("kept.7z.lokr-lock")).unwrap();
        assert!(remove_if_settled(&root).unwrap());
        assert!(!root.exists());
        drop(dir);
    }

    #[test]
    fn unsaved_is_edited_or_new() {
        let (dir, root) = tree();
        fs::write(root.join("new.txt"), b"new").unwrap();
        let files = scan(&root, &BTreeMap::new()).unwrap();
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
