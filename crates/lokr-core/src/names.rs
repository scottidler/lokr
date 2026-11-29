//! The one owner of lokr's on-disk helper names: the temp archive, the per-archive lock, and the
//! delete staging name. The watch exclusion uses [`is_lokr_internal`] from here, so the writer and
//! the filter cannot drift apart.
//!
//! Every name built here fits the 255-byte file name limit (`NAME_MAX` on ext4 and tmpfs). A
//! staging name that would not fit, or whose file name already ends in `~` and 16 hex digits,
//! keeps a prefix of the file name plus `~` and 16 hex digits of the full name's SHA-256. The lock
//! lives in the lock dir (`$XDG_RUNTIME_DIR/lokr/locks/`), not beside the archive, and is named by
//! the SHA-256 of the archive identity: 64 hex digits whatever the archive's name.
//!
//! Before locks moved to the runtime dir, every archive had a `<archive>.lokr-lock` sidecar. Such a
//! legacy sidecar is still lokr-internal ([`is_lokr_internal`]), so no add or watch archives one.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::digest::Sha256Digest;

const TEMP_MARKER: &[u8] = b".lokr-tmp-";
const DELETE_MARKER: &[u8] = b".lokr-del-";
/// The suffix of the `<archive>.lokr-lock` sidecar locks of earlier builds.
const LEGACY_LOCK_SUFFIX: &[u8] = b".lokr-lock";

/// The longest file name, in bytes, that ext4 and tmpfs accept.
pub const NAME_MAX: usize = 255;

/// Hex digits of the full name's SHA-256 kept in a shortened staging name.
const SHORTENED_HASH_HEX: usize = 16;

/// `.<archive name>.lokr-tmp-<pid>`, in the archive's own directory (a rename across
/// filesystems would fail).
pub fn temp_path(archive: &Path) -> PathBuf {
    temp_path_for_pid(archive, std::process::id())
}

pub fn temp_path_for_pid(archive: &Path, pid: u32) -> PathBuf {
    hidden_sibling(archive, TEMP_MARKER, pid)
}

/// The lock file of `archive` (an archive identity) in `lock_dir`: the 64 hex digits of the
/// SHA-256 of the identity's bytes. One identity, one name, so every writer of an archive locks the
/// same file.
pub fn lock_path(lock_dir: &Path, archive: &Path) -> PathBuf {
    lock_dir.join(Sha256Digest::of(archive.as_os_str().as_bytes()).to_hex())
}

/// Whether `path` is named like a legacy `<archive>.lokr-lock` sidecar.
pub fn is_legacy_lock_sidecar(path: &Path) -> bool {
    path.file_name()
        .map(OsStr::as_bytes)
        .is_some_and(|name| name.ends_with(LEGACY_LOCK_SUFFIX) && name.len() > LEGACY_LOCK_SUFFIX.len())
}

/// `.<file name>.lokr-del-<pid>`, in the file's own directory: where a source is renamed before it
/// is hashed and unlinked.
pub fn delete_staging_path(file: &Path) -> PathBuf {
    delete_staging_path_for_pid(file, std::process::id())
}

pub fn delete_staging_path_for_pid(file: &Path, pid: u32) -> PathBuf {
    hidden_sibling(file, DELETE_MARKER, pid)
}

/// `.<file name><marker><pid>`, or the shortened form
/// `.<prefix of the file name>~<16 hex of its SHA-256><marker><pid>` when the verbatim form would
/// exceed [`NAME_MAX`] or the file name itself ends in `~<16 hex>`. The second condition keeps the
/// two forms disjoint: a verbatim staging name never ends in `~<16 hex>` before the marker, and a
/// shortened one always does, so distinct file names give distinct staging names (short of a
/// 64-bit hash collision between two shortened names). Both forms match [`is_lokr_internal`].
fn hidden_sibling(path: &Path, marker: &[u8], pid: u32) -> PathBuf {
    let file_name = path.file_name().unwrap_or(path.as_os_str()).as_bytes();
    let pid = pid.to_string();
    let tail = marker.len() + pid.len();
    let mut name = Vec::with_capacity(NAME_MAX);
    name.push(b'.');
    if 1 + file_name.len() + tail <= NAME_MAX && !ends_like_shortened(file_name) {
        name.extend_from_slice(file_name);
    } else {
        let hash = Sha256Digest::of(file_name).to_hex();
        let keep = NAME_MAX - 1 - 1 - SHORTENED_HASH_HEX - tail;
        name.extend_from_slice(prefix_at_char_boundary(file_name, keep));
        name.push(b'~');
        name.extend_from_slice(&hash.as_bytes()[..SHORTENED_HASH_HEX]);
    }
    name.extend_from_slice(marker);
    name.extend_from_slice(pid.as_bytes());
    let name = OsString::from_vec(name);
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// Whether `name` ends in `~` and [`SHORTENED_HASH_HEX`] hex digits, the shape of a shortened
/// staging name's stem.
fn ends_like_shortened(name: &[u8]) -> bool {
    let Some(at) = name.len().checked_sub(SHORTENED_HASH_HEX + 1) else {
        return false;
    };
    name[at] == b'~' && name[at + 1..].iter().all(u8::is_ascii_hexdigit)
}

/// At most `max` bytes of `name`; a UTF-8 name is never cut inside a character, so the shortened
/// name stays readable in logs. A name that is not UTF-8 is cut at `max`.
fn prefix_at_char_boundary(name: &[u8], max: usize) -> &[u8] {
    if name.len() <= max {
        return name;
    }
    match std::str::from_utf8(name) {
        Ok(text) => {
            let end = (0..=max).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
            &name[..end]
        }
        Err(_) => &name[..max],
    }
}

/// Whether `path` names a lokr temp archive, delete staging file, or legacy lock sidecar.
pub fn is_lokr_internal(path: &Path) -> bool {
    let Some(name) = path.file_name().map(OsStr::as_bytes) else {
        return false;
    };
    if is_legacy_lock_sidecar(path) {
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
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn temp_lock_and_delete_names() {
        let archive = Path::new("/data/box/x.7z");
        assert_eq!(temp_path_for_pid(archive, 42), Path::new("/data/box/.x.7z.lokr-tmp-42"));
        assert_eq!(
            lock_path(Path::new("/run/user/1000/lokr/locks"), archive),
            Path::new("/run/user/1000/lokr/locks").join(Sha256Digest::of(b"/data/box/x.7z").to_hex())
        );
        assert_eq!(
            delete_staging_path_for_pid(Path::new("/data/box/a.pdf"), 7),
            Path::new("/data/box/.a.pdf.lokr-del-7")
        );
    }

    #[test]
    fn every_generated_name_is_internal() {
        let archive = Path::new("/d/statements.7z");
        assert!(is_lokr_internal(&temp_path(archive)));
        assert!(
            is_lokr_internal(Path::new("/d/statements.7z.lokr-lock")),
            "a legacy sidecar"
        );
        assert!(is_lokr_internal(&delete_staging_path(Path::new("/d/a.pdf"))));
    }

    #[test]
    fn a_255_byte_name_gives_a_staging_name_within_the_limit() {
        let long = "a".repeat(NAME_MAX);
        let source = PathBuf::from("/d").join(&long);
        for pid in [1, 42, u32::MAX] {
            for staged in [
                delete_staging_path_for_pid(&source, pid),
                temp_path_for_pid(&source, pid),
            ] {
                let name = staged.file_name().unwrap().as_bytes();
                assert!(name.len() <= NAME_MAX, "{} bytes: {}", name.len(), staged.display());
                assert!(is_lokr_internal(&staged), "{} is not internal", staged.display());
                assert_eq!(staged.parent(), Some(Path::new("/d")));
                assert!(name.starts_with(b".aaaa"), "keeps a prefix of the name");
            }
        }
    }

    #[test]
    fn long_names_sharing_a_240_byte_prefix_stage_apart() {
        let prefix = "p".repeat(240);
        let first = PathBuf::from("/d").join(format!("{prefix}-first-file.pdf"));
        let second = PathBuf::from("/d").join(format!("{prefix}-other-file.pdf"));
        let a = delete_staging_path_for_pid(&first, u32::MAX);
        let b = delete_staging_path_for_pid(&second, u32::MAX);
        assert_ne!(a, b);
        assert!(a.file_name().unwrap().len() <= NAME_MAX);
        assert!(b.file_name().unwrap().len() <= NAME_MAX);
    }

    #[test]
    fn a_short_name_spelled_like_a_shortened_one_stages_apart_from_it() {
        // The audit's pair: at pid 42, X is shortened to `.{a*225}~<16 hex of X>`, and Y is that
        // exact spelling, which fits verbatim.
        let long = "a".repeat(245);
        let hash = Sha256Digest::of(long.as_bytes()).to_hex();
        let lookalike = format!("{}~{}", "a".repeat(225), &hash[..SHORTENED_HASH_HEX]);
        for pid in [1, 42, u32::MAX] {
            for stage in [delete_staging_path_for_pid, temp_path_for_pid] {
                let x = stage(&PathBuf::from("/d").join(&long), pid);
                let y = stage(&PathBuf::from("/d").join(&lookalike), pid);
                assert_ne!(x, y, "pid {pid}: {}", x.display());
                assert!(y.file_name().unwrap().len() <= NAME_MAX);
                assert!(is_lokr_internal(&y));
            }
        }
    }

    #[test]
    fn a_short_name_ending_like_a_shortened_one_is_hashed() {
        let name = format!("report~{}", "0123456789abcdef");
        let staged = delete_staging_path_for_pid(&PathBuf::from("/d").join(&name), 7);
        let hash = Sha256Digest::of(name.as_bytes()).to_hex();
        assert_eq!(
            staged.file_name().unwrap().as_bytes(),
            format!(".{name}~{}.lokr-del-7", &hash[..SHORTENED_HASH_HEX]).as_bytes()
        );
    }

    #[test]
    fn a_name_that_fits_is_not_shortened() {
        // `.` + 233 + `.lokr-del-` (10) + 10 pid digits = 254.
        let name = "b".repeat(233);
        let staged = delete_staging_path_for_pid(&PathBuf::from("/d").join(&name), u32::MAX);
        assert_eq!(
            staged.file_name().unwrap().as_bytes(),
            format!(".{name}.lokr-del-{}", u32::MAX).as_bytes()
        );
    }

    #[test]
    fn a_shortened_utf8_name_is_cut_on_a_char_boundary() {
        // 254 bytes; with a 2-digit pid the byte budget for the prefix is odd (225), mid-character.
        let long = "é".repeat(127);
        let staged = delete_staging_path_for_pid(&PathBuf::from("/d").join(&long), 42);
        let name = staged.file_name().unwrap();
        assert!(name.len() <= NAME_MAX);
        assert!(name.to_str().is_some(), "still UTF-8: {}", staged.display());
    }

    #[test]
    fn lock_name_is_64_hex_whatever_the_archive_name() {
        let dir = Path::new("/run/user/1000/lokr/locks");
        let long = Path::new("/d").join("x".repeat(NAME_MAX));
        for archive in [Path::new("/d/a.7z"), long.as_path()] {
            let lock = lock_path(dir, archive);
            assert_eq!(lock.parent(), Some(dir));
            let name = lock.file_name().unwrap().to_str().unwrap();
            assert_eq!(name.len(), 64, "{name}");
            assert!(name.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
        }
        assert_ne!(
            lock_path(dir, Path::new("/d/a.7z")),
            lock_path(dir, Path::new("/e/a.7z"))
        );
    }

    #[test]
    fn legacy_sidecar_names() {
        assert!(is_legacy_lock_sidecar(Path::new("/d/inner.7z.lokr-lock")));
        assert!(!is_legacy_lock_sidecar(Path::new("/d/.lokr-lock")));
        assert!(!is_legacy_lock_sidecar(Path::new("/d/inner.7z")));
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
