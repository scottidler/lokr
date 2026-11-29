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
use std::path::Path;

use sevenz_rust2::Password;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::inventory::InventoryMismatch;
use super::lock::{LockDir, with_archive_lock};
use super::source::{EntryKind, open_accepted, open_with};
use super::staging::{StagingDir, stage_source};
use super::write::{EntrySource, NewEntry, Publish, WriteSpec, write_locked};
use crate::collision::{Placement, Slot, SuffixForm, conflict_name, place_keep_both};
use crate::digest::Sha256Digest;
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;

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

#[cfg(test)]
mod tests;
