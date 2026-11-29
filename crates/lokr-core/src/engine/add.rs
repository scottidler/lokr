//! `add`: append a batch as one solid block. Same name and same content: no new entry. Same name,
//! different content (or kind), by the [`ClashRule`]:
//! - `KeepBoth`: the incoming file is stored under its keep-both name
//!   (`collision::place_keep_both`), so the entry already there is never lost. A directory
//!   arriving on a file is refused.
//! - `Replace`: the incoming input replaces the entry, regardless of mtime, like `7z u`.
//!
//! Only blocks holding an added name that already exists (or one of its keep-both names) are
//! decoded, to hash the old entry; adding new names decodes no existing block.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::lock::{LockDir, with_archive_lock};
use super::source::EntryKind;
use super::write::{EntrySource, NewEntry, Publish, WriteSpec, confirm_unchanged, open_existing, write_locked};
use crate::collision::{Placement, Slot, SuffixForm, conflict_name, place_keep_both};
use crate::digest::Sha256Digest;
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;
use crate::regular_file;

/// What an add does with an input whose name the archive already holds with other content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClashRule {
    /// Store the incoming file under its keep-both name; refuse a directory arriving on a file.
    KeepBoth,
    /// The incoming input replaces the entry.
    Replace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddAction {
    /// A new entry, under the requested name or its keep-both name.
    Added,
    /// The name existed with different content or kind; the entry was replaced (`Replace` only).
    Replaced,
    /// The archive already held the same content, at the requested name or its keep-both name:
    /// nothing written for it.
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedItem {
    /// The name the input asked for.
    pub requested: String,
    /// The name the archive holds it under: `requested`, or its keep-both name.
    pub stored: String,
    pub action: AddAction,
    /// The SHA-256 the archive holds at `stored`; `None` for a directory.
    pub sha256: Option<Sha256Digest>,
}

impl AddedItem {
    /// Stored under its keep-both name because `requested` held other content.
    pub fn kept_both(&self) -> bool {
        self.stored != self.requested
    }
}

#[derive(Debug)]
pub struct AddReport {
    /// One per input, in input order.
    pub items: Vec<AddedItem>,
    /// `None` when every input was unchanged, nothing was written, the archive and its
    /// directory were fsynced, and the archive was still the one opened (otherwise the add fails
    /// with `ArchiveChanged`). `PublishedUncertain` when that fsync failed: callers keep every
    /// source, as for a write whose directory fsync failed.
    pub publish: Option<Publish>,
    /// Existing blocks decoded, to hash colliding names and to re-encode survivors of a replace.
    pub source_blocks_decoded: usize,
    /// Existing blocks copied without a decode.
    pub raw_copied_blocks: usize,
}

/// Add `items` to the archive at `archive`, creating it when missing, under the archive's lock in
/// `locks`. A name the archive holds with other content is settled by `clash`.
pub fn add(
    archive: &Path,
    key: &ArchiveKey,
    items: Vec<NewEntry>,
    clash: ClashRule,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<AddReport, EngineError> {
    add_and_then(archive, key, items, clash, locks, hooks, |_| ()).map(|(report, ())| report)
}

/// [`add`], then `then` on the report while the archive lock is still held. A caller that deletes
/// its sources does it here: no other writer can replace an entry between the publish and the
/// delete check against the digest the archive holds. `then` does not run when the add fails,
/// including when the archive changed under it ([`EngineError::ArchiveChanged`]).
pub fn add_and_then<T>(
    archive: &Path,
    key: &ArchiveKey,
    items: Vec<NewEntry>,
    clash: ClashRule,
    locks: &LockDir,
    hooks: &WriteHooks,
    then: impl FnOnce(&AddReport) -> T,
) -> Result<(AddReport, T), EngineError> {
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    log::debug!("add: {} items to {} ({clash:?})", items.len(), archive.display());
    with_archive_lock(locks, &archive, || {
        let report = add_locked(&archive, key, items, clash, hooks)?;
        let after = then(&report);
        Ok((report, after))
    })
}

fn add_locked(
    archive: &Path,
    key: &ArchiveKey,
    items: Vec<NewEntry>,
    clash: ClashRule,
    hooks: &WriteHooks,
) -> Result<AddReport, EngineError> {
    let archive = archive.to_path_buf();
    let mut existing = open_existing(&archive, key)?;
    let mut batch = BTreeSet::new();
    for item in &items {
        validate_entry_name(item.name())?;
        if !batch.insert(item.name().to_string()) {
            return Err(EngineError::InvalidSpec {
                archive: archive.clone(),
                problem: SpecProblem::DuplicateName(item.name().to_string()),
            });
        }
    }

    let present: BTreeMap<String, EntryKind> = existing
        .as_ref()
        .map(|open| open.entries().into_iter().map(|e| (e.name, e.kind)).collect())
        .unwrap_or_default();
    // Pre-hash every file input whose name is taken: dedupe, replace and keep-both all need it.
    let mut incoming: BTreeMap<String, Sha256Digest> = BTreeMap::new();
    for item in &items {
        if let NewEntry::File { name, source } = item
            && present.contains_key(name)
        {
            incoming.insert(name.clone(), source_digest(source)?);
        }
    }
    // Every archived file a placement can look at: each taken name and both keep-both forms.
    let candidates: BTreeSet<String> = incoming
        .iter()
        .flat_map(|(name, sha)| {
            [
                name.clone(),
                conflict_name(name, sha, SuffixForm::Short),
                conflict_name(name, sha, SuffixForm::Full),
            ]
        })
        .filter(|name| matches!(present.get(name), Some(EntryKind::File | EntryKind::EmptyFile)))
        .collect();
    let (old_digests, hash_decodes) = match existing.as_mut() {
        Some(open) if !candidates.is_empty() => {
            let hashed = open.hash_entries(&candidates)?;
            (hashed.digests, hashed.blocks_decoded)
        }
        _ => (BTreeMap::new(), 0),
    };
    let slots: BTreeMap<String, Slot> = present
        .iter()
        .filter_map(|(name, kind)| match kind {
            EntryKind::Dir => Some((name.clone(), Slot::Dir)),
            EntryKind::File | EntryKind::EmptyFile => old_digests.get(name).map(|d| (name.clone(), Slot::File(*d))),
        })
        .collect();

    let mut spec = WriteSpec::default();
    let mut planned = Vec::with_capacity(items.len());
    for item in items {
        let requested = item.name().to_string();
        let (action, stored, sha256) = match (present.get(&requested), &item, clash) {
            (None, _, _) => (AddAction::Added, requested.clone(), None),
            (Some(EntryKind::Dir), NewEntry::Dir { .. }, _) => (AddAction::Unchanged, requested.clone(), None),
            (Some(_), NewEntry::Dir { .. }, ClashRule::Replace) => (AddAction::Replaced, requested.clone(), None),
            (Some(_), NewEntry::Dir { .. }, ClashRule::KeepBoth) => {
                return Err(EngineError::InvalidSpec {
                    archive: archive.clone(),
                    problem: SpecProblem::DirOverFileNeedsReplace(requested),
                });
            }
            (Some(_), NewEntry::File { .. }, ClashRule::Replace) => {
                match (old_digests.get(&requested), incoming.get(&requested)) {
                    (Some(old), Some(new)) if old == new => (AddAction::Unchanged, requested.clone(), Some(*old)),
                    _ => (AddAction::Replaced, requested.clone(), None),
                }
            }
            (Some(_), NewEntry::File { .. }, ClashRule::KeepBoth) => {
                let sha = incoming
                    .get(&requested)
                    .copied()
                    .ok_or_else(|| EngineError::InvalidSpec {
                        archive: archive.clone(),
                        problem: SpecProblem::NameExists(requested.clone()),
                    })?;
                // The requested name is judged by the archive alone; any other name another input
                // of this batch claims is taken.
                let slot = |name: &str| {
                    if name != requested && batch.contains(name) {
                        Slot::Dir
                    } else {
                        slots.get(name).copied().unwrap_or(Slot::Free)
                    }
                };
                match place_keep_both(&requested, &sha, slot)? {
                    Placement::Dedupe { name } => (AddAction::Unchanged, name, Some(sha)),
                    Placement::Insert { name } => {
                        log::info!("add: {requested} holds other content; keeping both, the new one as {name}");
                        batch.insert(name.clone());
                        (AddAction::Added, name, None)
                    }
                }
            }
        };
        if action == AddAction::Replaced {
            spec.remove.insert(requested.clone());
        }
        if action != AddAction::Unchanged {
            spec.add.push(item.renamed(stored.clone()));
        }
        planned.push(AddedItem {
            requested,
            stored,
            action,
            sha256,
        });
    }

    if spec.add.is_empty() {
        log::debug!("add: {} unchanged, nothing to write", archive.display());
        return Ok(AddReport {
            items: planned,
            publish: confirm_unchanged(&archive, existing.as_ref(), hooks)?,
            source_blocks_decoded: hash_decodes,
            raw_copied_blocks: 0,
        });
    }
    let report = write_locked(&archive, key, existing, spec, hooks)?;
    for item in &mut planned {
        if item.action != AddAction::Unchanged {
            item.sha256 = report.written.get(&item.stored).copied().flatten();
        }
    }
    log::debug!(
        "add: {} done, {} source blocks decoded, {} raw-copied",
        archive.display(),
        hash_decodes + report.source_blocks_decoded,
        report.raw_copied_blocks
    );
    Ok(AddReport {
        items: planned,
        publish: Some(report.publish),
        source_blocks_decoded: hash_decodes + report.source_blocks_decoded,
        raw_copied_blocks: report.raw_copied_blocks,
    })
}

/// Pre-hash a source whose name is taken, to decide dedupe, replace or keep-both. The digest recorded in
/// the archive is still the one taken while the source feeds the encoder.
fn source_digest(source: &EntrySource) -> Result<Sha256Digest, EngineError> {
    match source {
        EntrySource::Bytes(bytes) => Ok(Sha256Digest::of(bytes)),
        EntrySource::Path(path) | EntrySource::Staged { path, .. } => {
            let mut file = regular_file::open(path).map_err(|e| EngineError::io("cannot open source", path, e))?;
            Sha256Digest::of_reader(&mut file).map_err(|e| EngineError::io("cannot read source", path, e))
        }
    }
}

#[cfg(test)]
mod tests;
