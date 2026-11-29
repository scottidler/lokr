//! `remove`: drop the entries a caller's selector chooses, under the archive lock. The selector
//! runs on the inventory read under that lock, so what it sees is what the write removes from. A
//! block whose every entry is removed is dropped without a decode; a block with a survivor is
//! decoded and its survivors re-encoded; every other block is raw-copied.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::lock::{LockDir, with_archive_lock};
use super::source::{EntryInfo, OpenArchive, open_accepted};
use super::write::{Publish, WriteSpec, write_locked};
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;

#[derive(Debug)]
pub struct RemoveReport {
    /// The removed entry names, sorted.
    pub removed: BTreeSet<String>,
    /// `PublishedUncertain` when the archive was renamed into place but its directory fsync failed.
    pub publish: Publish,
    /// Existing blocks decoded to re-encode the survivors of a removal.
    pub source_blocks_decoded: usize,
    /// Existing blocks copied without a decode.
    pub raw_copied_blocks: usize,
    /// Existing blocks whose every entry was removed: neither decoded nor copied.
    pub dropped_blocks: usize,
}

/// Remove from the archive at `archive` the entries `select` chooses from its inventory. Under the
/// archive lock in `locks`: the archive must exist, its inventory must hold no duplicate or invalid name,
/// then `select` runs, then the write. A selector error is returned as is and nothing is written;
/// an empty selection is [`SpecProblem::NothingSelected`] and nothing is written.
pub fn remove<E>(
    archive: &Path,
    key: &ArchiveKey,
    select: impl FnOnce(&[EntryInfo]) -> Result<BTreeSet<String>, E>,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<RemoveReport, E>
where
    E: From<EngineError>,
{
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    log::debug!("remove: {}", archive.display());
    let outcome = with_archive_lock(locks, &archive, || Ok(remove_locked(&archive, key, select, hooks)))?;
    let report = outcome?;
    log::debug!(
        "remove: {} done, {} removed, {} decoded, {} raw-copied, {} dropped",
        archive.display(),
        report.removed.len(),
        report.source_blocks_decoded,
        report.raw_copied_blocks,
        report.dropped_blocks
    );
    Ok(report)
}

/// The locked body. Its error is the caller's `E`, so a selector refusal and an engine failure
/// come back through one channel.
fn remove_locked<E>(
    archive: &Path,
    key: &ArchiveKey,
    select: impl FnOnce(&[EntryInfo]) -> Result<BTreeSet<String>, E>,
    hooks: &WriteHooks,
) -> Result<RemoveReport, E>
where
    E: From<EngineError>,
{
    let open = open_for_selection(archive, key)?;
    let entries = open.entries();

    let removed = select(&entries)?;
    log::debug!("remove: {} selected {} entries", archive.display(), removed.len());
    if removed.is_empty() {
        return Err(EngineError::InvalidSpec {
            archive: archive.to_path_buf(),
            problem: SpecProblem::NothingSelected,
        }
        .into());
    }
    let spec = WriteSpec {
        remove: removed.clone(),
        ..WriteSpec::default()
    };
    let report = write_locked(archive, key, Some(open), spec, hooks)?;
    Ok(RemoveReport {
        removed,
        publish: report.publish,
        source_blocks_decoded: report.source_blocks_decoded,
        raw_copied_blocks: report.raw_copied_blocks,
        dropped_blocks: report.dropped_blocks,
    })
}

/// The existing archive a selector picks entries of, opened under the caller's archive lock: a
/// missing archive is [`EngineError::NoArchive`], and its inventory must pass [`check_inventory`].
pub(super) fn open_for_selection(archive: &Path, key: &ArchiveKey) -> Result<OpenArchive, EngineError> {
    match fs::symlink_metadata(archive) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(EngineError::NoArchive {
                archive: archive.to_path_buf(),
            });
        }
        Err(e) => return Err(EngineError::io("cannot stat archive", archive, e)),
    }
    let open = open_accepted(archive, key)?;
    check_inventory(archive, &open.entries())?;
    Ok(open)
}

/// Refuse an inventory a selector cannot address one name at a time: an invalid name, or a name
/// held twice (removing or renaming it by name would act on both).
fn check_inventory(archive: &Path, entries: &[EntryInfo]) -> Result<(), EngineError> {
    let mut seen = BTreeSet::new();
    for entry in entries {
        validate_entry_name(&entry.name)?;
        if !seen.insert(entry.name.as_str()) {
            return Err(EngineError::DuplicateEntry {
                archive: archive.to_path_buf(),
                name: entry.name.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
