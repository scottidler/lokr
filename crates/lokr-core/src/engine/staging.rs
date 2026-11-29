//! Plaintext staging for the writes that decode another archive in full (`merge`'s source,
//! `rekey`'s archive): each file entry is decoded once into its own `0600` file under a private
//! `0700` dir that the caller places on tmpfs, hashed while it is written. The dir is removed when
//! the operation ends, failed or not.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::error::EngineError;
use super::inventory::InventoryMismatch;
use super::source::{BlockDecodes, EntryInfo, EntryKind, OpenArchive};
use super::write::EntryMeta;
use crate::digest::{HashingReader, Sha256Digest};

const STAGED_FILE_MODE: u32 = 0o600;
const STAGING_DIR_MODE: u32 = 0o700;

/// One source file decoded into the staging dir.
#[derive(Debug)]
pub(super) struct StagedFile {
    pub(super) path: PathBuf,
    /// Taken while the entry was decoded, before anything read the staging file back.
    pub(super) sha256: Sha256Digest,
    pub(super) meta: EntryMeta,
}

/// Decode every block of `src` once, writing each file entry (empty ones included) to its own
/// staging file while hashing it. Returns the staged files by entry name and the number of blocks
/// decoded.
pub(super) fn stage_source(
    src: &mut OpenArchive,
    entries: &[EntryInfo],
    staging: &Path,
) -> Result<(BTreeMap<String, StagedFile>, usize), EngineError> {
    let metas: BTreeMap<String, EntryMeta> = src
        .archive()
        .files
        .iter()
        .map(|entry| (entry.name().to_string(), EntryMeta::of(entry)))
        .collect();
    let meta_of = |name: &str| metas.get(name).copied();
    let mut staged = BTreeMap::new();
    let mut next = 0usize;
    let mut stage_path = || {
        next += 1;
        staging.join(next.to_string())
    };

    for entry in entries.iter().filter(|entry| entry.kind == EntryKind::EmptyFile) {
        let path = stage_path();
        create_staged(&path)?;
        let meta = meta_of(&entry.name).ok_or_else(|| not_decoded(src.path(), &entry.name))?;
        staged.insert(
            entry.name.clone(),
            StagedFile {
                path,
                sha256: Sha256Digest::empty(),
                meta,
            },
        );
    }

    let blocks: BTreeSet<usize> = entries.iter().filter_map(|entry| entry.block).collect();
    let mut decodes = BlockDecodes::default();
    let src_path = src.path().to_path_buf();
    let (archive, file, password) = src.parts_mut();
    // The decoder's callback can only fail with an io::Error; the first real cause is kept here,
    // so a full tmpfs is reported as such, not as a wrong password.
    let mut failure: Option<EngineError> = None;
    for block in blocks {
        let decoded = decodes.decode(&src_path, archive, file, password, block, |entry, reader| {
            let path = stage_path();
            let written = create_staged(&path).and_then(|mut out| {
                let (mut hashing, slot) = HashingReader::new(reader);
                io::copy(&mut hashing, &mut out).map_err(|e| EngineError::io("cannot stage", &path, e))?;
                slot.get()
                    .map(|hashed| hashed.sha256)
                    .ok_or_else(|| EngineError::io("short read staging", &path, io::ErrorKind::UnexpectedEof.into()))
            });
            match written {
                Ok(sha256) => {
                    staged.insert(
                        entry.name().to_string(),
                        StagedFile {
                            path,
                            sha256,
                            meta: EntryMeta::of(entry),
                        },
                    );
                    Ok(())
                }
                Err(e) => {
                    let message = e.to_string();
                    failure.get_or_insert(e);
                    Err(io::Error::other(message))
                }
            }
        });
        if let Err(e) = decoded {
            return Err(failure.take().unwrap_or(e));
        }
    }
    let expected = entries.iter().filter(|entry| entry.kind != EntryKind::Dir).count();
    if staged.len() != expected {
        let missing = entries
            .iter()
            .find(|entry| entry.kind != EntryKind::Dir && !staged.contains_key(&entry.name))
            .map_or_else(String::new, |entry| entry.name.clone());
        return Err(not_decoded(&src_path, &missing));
    }
    log::debug!(
        "staging: staged {} files from {} blocks of {}",
        staged.len(),
        decodes.count(),
        src_path.display()
    );
    Ok((staged, decodes.count()))
}

fn not_decoded(archive: &Path, name: &str) -> EngineError {
    EngineError::Inventory {
        archive: archive.to_path_buf(),
        mismatch: InventoryMismatch::NotDecoded(name.to_string()),
    }
}

pub(super) fn create_staged(path: &Path) -> Result<File, EngineError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(STAGED_FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| EngineError::io("cannot create staging file", path, e))
}

/// A fresh `0700` directory under the staging root for one merge or rekey; removed with everything
/// in it on drop, whether the operation succeeded or not.
pub(super) struct StagingDir {
    path: PathBuf,
}

/// Distinguishes the staging dirs of concurrent merges and rekeys in one process.
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

impl StagingDir {
    pub(super) fn create(root: &Path) -> Result<Self, EngineError> {
        loop {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("{}-{seq}", std::process::id()));
            match DirBuilder::new().mode(STAGING_DIR_MODE).create(&path) {
                Ok(()) => {
                    log::debug!("staging: in {}", path.display());
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(EngineError::io("cannot create staging dir", path, e)),
            }
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.path) {
            Ok(()) => log::debug!("staging: removed {}", self.path.display()),
            Err(e) => log::error!("staging: cannot remove {}: {e}", self.path.display()),
        }
    }
}

/// Bytes an unprivileged writer can still put on the filesystem holding `dir` (`statvfs`:
/// `f_bavail * f_frsize`).
pub(super) fn free_bytes(dir: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a NUL-terminated C string that outlives the call, and `stat` points to
    // writable memory the size of a `statvfs`, which the call fills on success.
    let rc = unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned 0, so it initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn free_bytes_reads_the_filesystem_of_a_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_bytes(dir.path()).unwrap() > 0);
    }

    #[test]
    fn free_bytes_of_a_missing_dir_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = free_bytes(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_staging_dir_is_private_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let staging = StagingDir::create(root.path()).unwrap();
        let path = staging.path().to_path_buf();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        drop(create_staged(&path.join("1")).unwrap());
        drop(staging);
        assert!(!path.exists());
    }
}
