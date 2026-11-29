//! `merge`: dedupe-merge a source archive (SRC) into a destination archive (DST), under DST's lock.
//!
//! - DST must be accepted by the archive policy; SRC may be any readable 7z (its entries are
//!   re-encoded, so none of its coders survive). SRC is never written to and never deleted.
//! - SRC is decoded once with SRC's key (or no key, for an archive that needs none). Each entry
//!   is hashed while it is written to a private staging dir under `staging_root`, which the
//!   caller places on tmpfs. The staging dir is removed when the merge ends, failed or not.
//! - DST entries are hashed only at the names a placement can look at (each SRC name and both of
//!   its keep-both forms), so only the DST blocks holding those names are decoded.
//! - The dedupe key is `(name, SHA-256)`. A name that holds other content keeps both: the incoming
//!   entry goes under `collision::place_keep_both`'s name, so a re-merge dedupes.
//! - Every DST block is copied raw; the new SRC entries become one new block under DST's key.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sevenz_rust2::Password;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::inventory::InventoryMismatch;
use super::lock::{LockDir, with_archive_lock};
use super::source::{BlockDecodes, EntryInfo, EntryKind, OpenArchive, open_accepted, open_with};
use super::write::{EntryMeta, EntrySource, NewEntry, Publish, WriteSpec, write_locked};
use crate::collision::{Placement, Slot, SuffixForm, conflict_name, place_keep_both};
use crate::digest::{HashingReader, Sha256Digest};
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;

const STAGED_FILE_MODE: u32 = 0o600;
const STAGING_DIR_MODE: u32 = 0o700;

/// What happened to one SRC entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeAction {
    /// The name was free in DST; the entry was added under it.
    Added,
    /// DST holds other content at the name; the entry was added as `saved_as`.
    Renamed { saved_as: String },
    /// DST already holds this content at `name` (the entry's own name or its keep-both name), or
    /// already has this directory.
    Deduped { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeItem {
    /// The entry's name in SRC.
    pub name: String,
    pub action: MergeAction,
}

#[derive(Debug)]
pub struct MergeReport {
    /// One per SRC entry, in SRC header order.
    pub items: Vec<MergeItem>,
    /// `None` when DST already held everything and nothing was written.
    pub publish: Option<Publish>,
    /// SRC blocks decoded (each at most once).
    pub src_blocks_decoded: usize,
    /// DST blocks decoded to hash the entries at the names placements looked at.
    pub dst_blocks_hashed: usize,
    /// DST blocks copied raw into the new DST; 0 when nothing was written.
    pub raw_copied_blocks: usize,
}

/// Merge the archive at `src` into the archive at `dst`. `src_key` is `None` for a SRC that needs
/// no password. Plaintext is staged only under `staging_root`, an existing private directory. DST
/// is locked in `locks`.
pub fn merge(
    src: &Path,
    src_key: Option<&ArchiveKey>,
    dst: &Path,
    dst_key: &ArchiveKey,
    staging_root: &Path,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<MergeReport, EngineError> {
    let src = archive_identity(src).map_err(|e| EngineError::io("cannot resolve archive", src, e))?;
    let dst = archive_identity(dst).map_err(|e| EngineError::io("cannot resolve archive", dst, e))?;
    log::debug!("merge: {} into {}", src.display(), dst.display());
    if src == dst {
        return Err(EngineError::SameArchive { archive: dst });
    }
    with_archive_lock(locks, &dst, || {
        merge_locked(&src, src_key, &dst, dst_key, staging_root, hooks)
    })
}

fn merge_locked(
    src: &Path,
    src_key: Option<&ArchiveKey>,
    dst: &Path,
    dst_key: &ArchiveKey,
    staging_root: &Path,
    hooks: &WriteHooks,
) -> Result<MergeReport, EngineError> {
    // DST first: a refused DST fails before SRC is decoded or anything is staged.
    let mut dst_open = open_accepted(dst, dst_key)?;
    let password = src_key.map_or_else(Password::empty, |key| key.password().clone());
    let mut src_open = open_with(src, password)?;
    if src_open.file_id()? == dst_open.file_id()? {
        return Err(EngineError::SameArchive {
            archive: dst.to_path_buf(),
        });
    }
    let src_entries = src_open.entries();
    let mut seen = BTreeSet::new();
    for entry in &src_entries {
        validate_entry_name(&entry.name)?;
        if !seen.insert(entry.name.as_str()) {
            return Err(EngineError::DuplicateEntry {
                archive: src.to_path_buf(),
                name: entry.name.clone(),
            });
        }
    }

    let staging = StagingDir::create(staging_root)?;
    let (staged, src_blocks_decoded) = stage_source(&mut src_open, &src_entries, staging.path())?;

    let present: BTreeMap<String, EntryKind> = dst_open.entries().into_iter().map(|e| (e.name, e.kind)).collect();
    // Every name a placement can look at: each SRC file's own name and both keep-both forms.
    let candidates: BTreeSet<String> = staged
        .iter()
        .flat_map(|(name, file)| {
            [
                name.clone(),
                conflict_name(name, &file.sha256, SuffixForm::Short),
                conflict_name(name, &file.sha256, SuffixForm::Full),
            ]
        })
        .filter(|name| matches!(present.get(name), Some(EntryKind::File | EntryKind::EmptyFile)))
        .collect();
    let hashed = dst_open.hash_entries(&candidates)?;
    let mut slots: BTreeMap<String, Slot> = present
        .iter()
        .filter_map(|(name, kind)| match kind {
            EntryKind::Dir => Some((name.clone(), Slot::Dir)),
            EntryKind::File | EntryKind::EmptyFile => hashed.digests.get(name).map(|d| (name.clone(), Slot::File(*d))),
        })
        .collect();

    let mut spec = WriteSpec::default();
    let mut items = Vec::with_capacity(src_entries.len());
    let mut planned: BTreeMap<String, Sha256Digest> = BTreeMap::new();
    for entry in &src_entries {
        let action = match entry.kind {
            EntryKind::Dir => match (slots.get(&entry.name), present.get(&entry.name)) {
                (Some(Slot::Dir), _) => MergeAction::Deduped {
                    name: entry.name.clone(),
                },
                // A DST file's slot is known only when its name was a candidate; `present` has it.
                (Some(Slot::File(_)), _) | (_, Some(EntryKind::File | EntryKind::EmptyFile)) => {
                    return Err(EngineError::InvalidSpec {
                        archive: dst.to_path_buf(),
                        problem: SpecProblem::DirOverFile(entry.name.clone()),
                    });
                }
                _ => {
                    slots.insert(entry.name.clone(), Slot::Dir);
                    spec.add.push(NewEntry::Dir {
                        name: entry.name.clone(),
                    });
                    MergeAction::Added
                }
            },
            EntryKind::File | EntryKind::EmptyFile => {
                let file = staged.get(&entry.name).ok_or_else(|| EngineError::Inventory {
                    archive: src.to_path_buf(),
                    mismatch: InventoryMismatch::NotDecoded(entry.name.clone()),
                })?;
                let placement = place_keep_both(&entry.name, &file.sha256, |name| {
                    slots.get(name).copied().unwrap_or(Slot::Free)
                })?;
                match placement {
                    Placement::Dedupe { name } => MergeAction::Deduped { name },
                    Placement::Insert { name } => {
                        slots.insert(name.clone(), Slot::File(file.sha256));
                        planned.insert(name.clone(), file.sha256);
                        spec.add.push(NewEntry::File {
                            name: name.clone(),
                            source: EntrySource::Staged {
                                path: file.path.clone(),
                                meta: file.meta,
                            },
                        });
                        if name == entry.name {
                            MergeAction::Added
                        } else {
                            MergeAction::Renamed { saved_as: name }
                        }
                    }
                }
            }
        };
        log::debug!("merge: {} -> {action:?}", entry.name);
        items.push(MergeItem {
            name: entry.name.clone(),
            action,
        });
    }

    let mut report = MergeReport {
        items,
        publish: None,
        src_blocks_decoded,
        dst_blocks_hashed: hashed.blocks_decoded,
        raw_copied_blocks: 0,
    };
    if spec.add.is_empty() {
        log::debug!(
            "merge: {} already holds every entry of {}",
            dst.display(),
            src.display()
        );
        return Ok(report);
    }
    let written = write_locked(dst, dst_key, Some(dst_open), spec, hooks)?;
    // The bytes fed to the encoder came back from the staging files: they must be the bytes
    // hashed while SRC was decoded.
    for (name, sha256) in &planned {
        if written.written.get(name).copied().flatten() != Some(*sha256) {
            return Err(EngineError::Inventory {
                archive: dst.to_path_buf(),
                mismatch: InventoryMismatch::NotEncoded(name.clone()),
            });
        }
    }
    report.publish = Some(written.publish);
    report.raw_copied_blocks = written.raw_copied_blocks;
    log::debug!(
        "merge: {} into {} done, {} raw-copied blocks",
        src.display(),
        dst.display(),
        report.raw_copied_blocks
    );
    Ok(report)
}

/// One SRC file decoded into the staging dir.
#[derive(Debug)]
struct StagedFile {
    path: PathBuf,
    sha256: Sha256Digest,
    meta: EntryMeta,
}

/// Decode every SRC block once, writing each file entry (empty ones included) to its own staging
/// file while hashing it. Returns the staged files by entry name and the number of blocks decoded.
fn stage_source(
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
        "merge: staged {} files from {} blocks of {}",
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

fn create_staged(path: &Path) -> Result<File, EngineError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(STAGED_FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| EngineError::io("cannot create staging file", path, e))
}

/// A fresh `0700` directory under the staging root for one merge; removed with everything in it
/// on drop, whether the merge succeeded or not.
struct StagingDir {
    path: PathBuf,
}

/// Distinguishes the staging dirs of concurrent merges in one process.
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

impl StagingDir {
    fn create(root: &Path) -> Result<Self, EngineError> {
        loop {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("{}-{seq}", std::process::id()));
            match DirBuilder::new().mode(STAGING_DIR_MODE).create(&path) {
                Ok(()) => {
                    log::debug!("merge: staging in {}", path.display());
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(EngineError::io("cannot create staging dir", path, e)),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.path) {
            Ok(()) => log::debug!("merge: removed staging dir {}", self.path.display()),
            Err(e) => log::error!("merge: cannot remove staging dir {}: {e}", self.path.display()),
        }
    }
}

#[cfg(test)]
mod tests;
