//! The one owner of lokr's on-disk helper names: the temp archive, the per-archive lock, and the
//! delete staging name. The watch exclusion uses [`is_lokr_internal`] from here, so the writer and
//! the filter cannot drift apart.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

const TEMP_MARKER: &[u8] = b".lokr-tmp-";
const DELETE_MARKER: &[u8] = b".lokr-del-";
const LOCK_SUFFIX: &[u8] = b".lokr-lock";

/// `.<archive name>.lokr-tmp-<pid>`, in the archive's own directory (a rename across
/// filesystems would fail).
pub fn temp_path(archive: &Path) -> PathBuf {
    temp_path_for_pid(archive, std::process::id())
}

pub fn temp_path_for_pid(archive: &Path, pid: u32) -> PathBuf {
    hidden_sibling(archive, TEMP_MARKER, pid)
}

/// `<archive>.lokr-lock`, next to the archive.
pub fn lock_path(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string().into_vec();
    name.extend_from_slice(LOCK_SUFFIX);
    PathBuf::from(OsString::from_vec(name))
}

/// `.<file name>.lokr-del-<pid>`, in the file's own directory: where a source is renamed before it
/// is hashed and unlinked.
pub fn delete_staging_path(file: &Path) -> PathBuf {
    delete_staging_path_for_pid(file, std::process::id())
}

pub fn delete_staging_path_for_pid(file: &Path, pid: u32) -> PathBuf {
    hidden_sibling(file, DELETE_MARKER, pid)
}

fn hidden_sibling(path: &Path, marker: &[u8], pid: u32) -> PathBuf {
    let file_name = path.file_name().unwrap_or(path.as_os_str()).as_bytes();
    let mut name = Vec::with_capacity(file_name.len() + marker.len() + 12);
    name.push(b'.');
    name.extend_from_slice(file_name);
    name.extend_from_slice(marker);
    name.extend_from_slice(pid.to_string().as_bytes());
    let name = OsString::from_vec(name);
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// Whether `path` names a lokr temp archive, lock file, or delete staging file.
pub fn is_lokr_internal(path: &Path) -> bool {
    let Some(name) = path.file_name().map(OsStr::as_bytes) else {
        return false;
    };
    if name.ends_with(LOCK_SUFFIX) && name.len() > LOCK_SUFFIX.len() {
        return true;
    }
    is_hidden_with_pid(name, TEMP_MARKER) || is_hidden_with_pid(name, DELETE_MARKER)
}

/// `.<something><marker><digits>`.
fn is_hidden_with_pid(name: &[u8], marker: &[u8]) -> bool {
    if name.first() != Some(&b'.') {
        return false;
    }
    let Some(at) = find_last(name, marker) else {
        return false;
    };
    let pid = &name[at + marker.len()..];
    at > 1 && !pid.is_empty() && pid.iter().all(u8::is_ascii_digit)
}

fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&i| &haystack[i..i + needle.len()] == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_lock_and_delete_names() {
        let archive = Path::new("/data/box/x.7z");
        assert_eq!(temp_path_for_pid(archive, 42), Path::new("/data/box/.x.7z.lokr-tmp-42"));
        assert_eq!(lock_path(archive), Path::new("/data/box/x.7z.lokr-lock"));
        assert_eq!(
            delete_staging_path_for_pid(Path::new("/data/box/a.pdf"), 7),
            Path::new("/data/box/.a.pdf.lokr-del-7")
        );
    }

    #[test]
    fn every_generated_name_is_internal() {
        let archive = Path::new("/d/statements.7z");
        assert!(is_lokr_internal(&temp_path(archive)));
        assert!(is_lokr_internal(&lock_path(archive)));
        assert!(is_lokr_internal(&delete_staging_path(Path::new("/d/a.pdf"))));
    }

    #[test]
    fn ordinary_files_are_not_internal() {
        for name in [
            "/d/a.pdf",
            "/d/.lokr-lock",
            "/d/x.lokr-tmp-12",
            "/d/.x.lokr-tmp-",
            "/d/.x.lokr-tmp-12a",
            "/d/.lokr-del-5",
            "/d/statement.lokr-1234abcd.pdf",
            "/",
        ] {
            assert!(!is_lokr_internal(Path::new(name)), "{name} is not internal");
        }
    }
}
