//! `add`: append a batch as one solid block. Same name and same content: no new entry. Same name,
//! different content (or kind): the selected input replaces the entry, regardless of mtime, like
//! `7z u`. Only blocks holding an added name that already exists are decoded (to hash the old
//! entry); adding new names decodes no existing block.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::lock::{LockDir, with_archive_lock};
use super::source::EntryKind;
use super::write::{EntrySource, NewEntry, Publish, WriteSpec, confirm_unchanged, open_existing, write_locked};
use crate::digest::Sha256Digest;
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;
use crate::regular_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddAction {
    /// A new name.
    Added,
    /// The name existed with different content or kind; the entry was replaced.
    Replaced,
    /// The name existed with the same content: nothing written for it.
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedItem {
    pub name: String,
    pub action: AddAction,
    /// The SHA-256 the archive now holds for this name; `None` for a directory.
    pub sha256: Option<Sha256Digest>,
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
/// `locks`.
pub fn add(
    archive: &Path,
    key: &ArchiveKey,
    items: Vec<NewEntry>,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<AddReport, EngineError> {
    add_and_then(archive, key, items, locks, hooks, |_| ()).map(|(report, ())| report)
}

/// [`add`], then `then` on the report while the archive lock is still held. A caller that deletes
/// its sources does it here: no other writer can replace an entry between the publish and the
/// delete check against the digest the archive holds. `then` does not run when the add fails,
/// including when the archive changed under it ([`EngineError::ArchiveChanged`]).
pub fn add_and_then<T>(
    archive: &Path,
    key: &ArchiveKey,
    items: Vec<NewEntry>,
    locks: &LockDir,
    hooks: &WriteHooks,
    then: impl FnOnce(&AddReport) -> T,
) -> Result<(AddReport, T), EngineError> {
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    log::debug!("add: {} items to {}", items.len(), archive.display());
    with_archive_lock(locks, &archive, || {
        let report = add_locked(&archive, key, items, hooks)?;
        let after = then(&report);
        Ok((report, after))
    })
}

fn add_locked(
    archive: &Path,
    key: &ArchiveKey,
    items: Vec<NewEntry>,
    hooks: &WriteHooks,
) -> Result<AddReport, EngineError> {
    let archive = archive.to_path_buf();
    {
        let mut existing = open_existing(&archive, key)?;
        let mut seen = BTreeSet::new();
        for item in &items {
            validate_entry_name(item.name())?;
            if !seen.insert(item.name().to_string()) {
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
        let colliding_files: BTreeSet<String> = items
            .iter()
            .filter(|item| matches!(item, NewEntry::File { .. }))
            .filter(|item| matches!(present.get(item.name()), Some(EntryKind::File | EntryKind::EmptyFile)))
            .map(|item| item.name().to_string())
            .collect();
        let (old_digests, hash_decodes) = match existing.as_mut() {
            Some(open) if !colliding_files.is_empty() => {
                let hashed = open.hash_entries(&colliding_files)?;
                (hashed.digests, hashed.blocks_decoded)
            }
            _ => (BTreeMap::new(), 0),
        };

        let mut spec = WriteSpec::default();
        let mut planned = Vec::with_capacity(items.len());
        for item in items {
            let name = item.name().to_string();
            let action = match (present.get(&name), &item) {
                (None, _) => AddAction::Added,
                (Some(EntryKind::Dir), NewEntry::Dir { .. }) => AddAction::Unchanged,
                (Some(_), NewEntry::File { source, .. }) => match old_digests.get(&name) {
                    Some(old) if *old == source_digest(source)? => AddAction::Unchanged,
                    _ => AddAction::Replaced,
                },
                (Some(_), NewEntry::Dir { .. }) => AddAction::Replaced,
            };
            let sha256 = match (action, &item) {
                (AddAction::Unchanged, NewEntry::File { .. }) => old_digests.get(&name).copied(),
                _ => None,
            };
            if action == AddAction::Replaced {
                spec.remove.insert(name.clone());
            }
            if action != AddAction::Unchanged {
                spec.add.push(item);
            }
            planned.push(AddedItem { name, action, sha256 });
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
                item.sha256 = report.written.get(&item.name).copied().flatten();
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
}

/// Pre-hash a source whose name collides, to decide dedupe vs replace. The digest recorded in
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
