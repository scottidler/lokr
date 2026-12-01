//! `merge`: dedupe-merge a source archive (SRC) into a destination archive (DST), then delete SRC.
//!
//! - Both archives are locked, in [`with_two_archive_locks`]'s order, for the whole merge and the
//!   delete: a watch batch or an `add` into either waits, so nothing lands in SRC between the
//!   decode and the delete, and two merges in opposite directions never deadlock.
//! - DST must be accepted by the archive policy; SRC may be any readable 7z (its entries are
//!   re-encoded, so none of its coders survive). SRC is opened without following a symlink, and
//!   its `lstat` stamp, ctime included, is taken against the opened file.
//! - Refused before any lock: a SRC named like a lokr temp or delete staging file
//!   ([`names::is_lokr_internal`]), which the write's temp-file setup could remove.
//! - Refused before anything is staged: a duplicate or invalid SRC name, a 7z anti-item (delete
//!   marker) in either archive, a name DST holds twice or an invalid DST name (`get` refuses
//!   either). Then the caller's guard runs, still under both locks (the daemon refuses a live
//!   checkout of SRC there).
//! - SRC is decoded once with SRC's key (or no key, for an archive that needs none). Each entry
//!   is hashed while it is written to a private staging dir under `staging_root`, which the
//!   caller places on tmpfs. The staging dir is removed when the merge ends, failed or not.
//! - DST entries are hashed only at the names a placement can look at (each SRC name and both of
//!   its keep-both forms), so only the DST blocks holding those names are decoded.
//! - The dedupe key is `(name, SHA-256)`. A name that holds other content keeps both: the incoming
//!   entry goes under `collision::place_keep_both`'s name.
//! - Every DST block is copied raw; the new SRC entries become one new block under DST's key. When
//!   DST already holds everything, nothing is written and DST is fsynced and stamp-checked instead.
//! - SRC is deleted only once DST is durable (`Published`, or the confirmed no-op) and SRC is
//!   still the inode merged (`delete`): [`SrcOutcome::Deleted`]. A SRC that changed or cannot be
//!   unlinked is [`SrcOutcome::Kept`]; DST published with durability unconfirmed leaves SRC
//!   [`SrcOutcome::Untouched`]; any error leaves SRC in place.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use sevenz_rust2::Password;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem, Unmergeable};
use super::hooks::WriteHooks;
use super::inventory::InventoryMismatch;
use super::lock::{LockDir, with_two_archive_locks};
use super::source::{EntryInfo, EntryKind, OpenArchive, open_accepted, open_file_with};
use super::staging::{StagingDir, stage_source};
use super::write::{EntrySource, NewEntry, Publish, WriteSpec, confirm_unchanged, write_locked};
use crate::collision::{Placement, Slot, SuffixForm, conflict_name, place_keep_both};
use crate::digest::Sha256Digest;
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;
use crate::{names, regular_file};

mod delete;

use delete::SrcStamp;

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

/// What became of SRC after a merge that returned a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SrcOutcome {
    /// SRC was unlinked: it was still the inode merged, and DST was durable.
    Deleted,
    /// DST is durable but SRC was not deleted. `left_at` is SRC's own path, or its private delete
    /// name when SRC was renamed there and its name was taken meanwhile.
    Kept { left_at: PathBuf, reason: String },
    /// Only with `publish: Some(PublishedUncertain)`: DST's durability is not confirmed, so SRC
    /// was left as it was.
    Untouched,
}

#[derive(Debug)]
pub struct MergeReport {
    /// One per SRC entry, in SRC header order.
    pub items: Vec<MergeItem>,
    /// `None` when DST already held everything, nothing was written, and DST's fsync and stamp
    /// check passed; `Some(PublishedUncertain)` when that fsync failed.
    pub publish: Option<Publish>,
    /// What became of SRC.
    pub src: SrcOutcome,
    /// SRC blocks decoded (each at most once).
    pub src_blocks_decoded: usize,
    /// DST blocks decoded to hash the entries at the names placements looked at.
    pub dst_blocks_hashed: usize,
    /// DST blocks copied raw into the new DST; 0 when nothing was written.
    pub raw_copied_blocks: usize,
}

/// Merge the archive at `src` into the archive at `dst`, then delete `src`. `src_key` is `None`
/// for a SRC that needs no password. Plaintext is staged only under `staging_root`, an existing
/// private directory. Both archives are locked in `locks` for the whole merge. `guard` runs under
/// both locks after the inventory refusals, before anything is staged; its error is returned as
/// is and nothing is written or deleted.
#[allow(clippy::too_many_arguments)]
pub fn merge<E>(
    src: &Path,
    src_key: Option<&ArchiveKey>,
    dst: &Path,
    dst_key: &ArchiveKey,
    staging_root: &Path,
    locks: &LockDir,
    hooks: &WriteHooks,
    guard: impl FnOnce() -> Result<(), E>,
) -> Result<MergeReport, E>
where
    E: From<EngineError>,
{
    if names::is_lokr_internal(src) {
        return Err(EngineError::LokrInternalSource {
            archive: src.to_path_buf(),
        }
        .into());
    }
    let src = archive_identity(src).map_err(|e| EngineError::io("cannot resolve archive", src, e))?;
    let dst = archive_identity(dst).map_err(|e| EngineError::io("cannot resolve archive", dst, e))?;
    log::debug!("merge: {} into {}", src.display(), dst.display());
    if src == dst {
        return Err(EngineError::SameArchive { archive: dst }.into());
    }
    // `(src, dst)`: two archives sharing one lock file are reported as DST, as above.
    with_two_archive_locks(locks, &src, &dst, || {
        Ok(merge_locked(&src, src_key, &dst, dst_key, staging_root, hooks, guard))
    })?
}

/// The locked body. Its error is the caller's `E`, so a guard refusal and an engine failure come
/// back through one channel.
fn merge_locked<E>(
    src: &Path,
    src_key: Option<&ArchiveKey>,
    dst: &Path,
    dst_key: &ArchiveKey,
    staging_root: &Path,
    hooks: &WriteHooks,
    guard: impl FnOnce() -> Result<(), E>,
) -> Result<MergeReport, E>
where
    E: From<EngineError>,
{
    // DST first: a refused DST fails before SRC is decoded or anything is staged.
    let mut dst_open = open_accepted(dst, dst_key)?;
    let (mut src_open, src_before) = open_src(src, src_key)?;
    if src_open.file_id()? == dst_open.file_id()? {
        return Err(EngineError::SameArchive {
            archive: dst.to_path_buf(),
        }
        .into());
    }
    let src_entries = src_open.entries();
    let mut seen = BTreeSet::new();
    for entry in &src_entries {
        validate_entry_name(&entry.name).map_err(EngineError::from)?;
        if !seen.insert(entry.name.as_str()) {
            return Err(EngineError::DuplicateEntry {
                archive: src.to_path_buf(),
                name: entry.name.clone(),
            }
            .into());
        }
    }
    let dst_entries = dst_open.entries();
    refuse_unmergeable(src, &src_entries, dst, &dst_entries)?;
    guard()?;

    let staging = StagingDir::create(staging_root)?;
    let (staged, src_blocks_decoded) = stage_source(&mut src_open, &src_entries, staging.path())?;

    let present: BTreeMap<String, EntryKind> = dst_entries.into_iter().map(|e| (e.name, e.kind)).collect();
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
                    }
                    .into());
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
                })
                .map_err(EngineError::from)?;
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
        src: SrcOutcome::Untouched,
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
        // Nothing written proves nothing durable: fsync DST and check it is the archive opened.
        report.publish = confirm_unchanged(dst, Some(&dst_open), hooks)?;
    } else {
        let written = write_locked(dst, dst_key, Some(dst_open), spec, hooks)?;
        // The bytes fed to the encoder came back from the staging files: they must be the bytes
        // hashed while SRC was decoded.
        for (name, sha256) in &planned {
            if written.written.get(name).copied().flatten() != Some(*sha256) {
                return Err(EngineError::Inventory {
                    archive: dst.to_path_buf(),
                    mismatch: InventoryMismatch::NotEncoded(name.clone()),
                }
                .into());
            }
        }
        report.publish = Some(written.publish);
        report.raw_copied_blocks = written.raw_copied_blocks;
    }
    drop(src_open);
    report.src = match &report.publish {
        Some(Publish::PublishedUncertain { error }) => {
            log::info!(
                "merge: {} untouched: durability of {} not confirmed: {error}",
                src.display(),
                dst.display()
            );
            SrcOutcome::Untouched
        }
        Some(Publish::Published) | None => delete::delete_src(src, &src_before, hooks),
    };
    log::debug!(
        "merge: {} into {} done, {} raw-copied blocks, SRC {:?}",
        src.display(),
        dst.display(),
        report.raw_copied_blocks,
        report.src
    );
    Ok(report)
}

/// Open SRC without following a symlink, and stamp the path with `lstat`: the path must name the
/// inode opened, or SRC changed between the open and the stamp.
fn open_src(src: &Path, src_key: Option<&ArchiveKey>) -> Result<(OpenArchive, SrcStamp), EngineError> {
    let file = regular_file::open(src).map_err(|e| EngineError::io("cannot open archive", src, e))?;
    let opened = file
        .metadata()
        .map_err(|e| EngineError::io("cannot stat archive", src, e))?;
    let linked = SrcStamp::of(&fs::symlink_metadata(src).map_err(|e| EngineError::io("cannot stat archive", src, e))?);
    if !linked.same_inode(&SrcStamp::of(&opened)) {
        log::warn!("merge: {} is not the file opened", src.display());
        return Err(EngineError::ArchiveChanged {
            archive: src.to_path_buf(),
        });
    }
    let password = src_key.map_or_else(Password::empty, |key| key.password().clone());
    Ok((open_file_with(src, file, password)?, linked))
}

/// Refuse what dedupe cannot prove against: an anti-item reads as an empty file or a directory, so
/// a DST delete marker would dedupe a real SRC entry and a SRC one would merge as a real entry; a
/// name DST holds twice collapses to one slot here while `get` refuses the archive; a DST name
/// `validate_entry_name` rejects lets a SRC entry dedupe into an archive `get` refuses whole.
fn refuse_unmergeable(
    src: &Path,
    src_entries: &[EntryInfo],
    dst: &Path,
    dst_entries: &[EntryInfo],
) -> Result<(), EngineError> {
    let refuse = |archive: &Path, entry: &EntryInfo, why: Unmergeable| EngineError::Unmergeable {
        archive: archive.to_path_buf(),
        entry: entry.name.clone(),
        why,
    };
    for (archive, entries) in [(src, src_entries), (dst, dst_entries)] {
        if let Some(entry) = entries.iter().find(|entry| entry.anti) {
            return Err(refuse(archive, entry, Unmergeable::DeleteMarker));
        }
    }
    let mut seen = BTreeSet::new();
    for entry in dst_entries {
        if validate_entry_name(&entry.name).is_err() {
            return Err(refuse(dst, entry, Unmergeable::InvalidName));
        }
        if !seen.insert(entry.name.as_str()) {
            return Err(refuse(dst, entry, Unmergeable::DuplicateName));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
