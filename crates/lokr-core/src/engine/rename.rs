//! `rename`: give kept entries new names, under the archive lock, with no block decoded. The
//! planner runs on the inventory read under that lock, so what it sees is what the write renames.
//! A raw-copied block keeps its packed bytes; only the header names change, and the inventory gate
//! expects each entry under its new name at its source position.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::lock::{LockDir, with_archive_lock};
use super::remove::open_for_selection;
use super::source::EntryInfo;
use super::write::{NewEntry, Publish, WriteSpec, write_locked};
use crate::identity::archive_identity;

/// What a planner asks of one rename write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenamePlan {
    /// Old name to new name, for entries the archive holds.
    pub rename: BTreeMap<String, String>,
    /// Directory entries to create: a new name's missing parents.
    pub dirs: BTreeSet<String>,
}

#[derive(Debug)]
pub struct RenameReport {
    /// Old name to new name, every renamed entry.
    pub renamed: BTreeMap<String, String>,
    /// Directory entries created for missing parents.
    pub dirs: BTreeSet<String>,
    /// `PublishedUncertain` when the archive was renamed into place but its directory fsync failed.
    pub publish: Publish,
    /// Existing blocks decoded; a rename decodes none.
    pub source_blocks_decoded: usize,
    /// Existing blocks copied without a decode.
    pub raw_copied_blocks: usize,
}

/// Rename the entries `plan` chooses from the inventory of the archive at `archive`. Under the
/// archive lock in `locks`: the archive must exist, its inventory must hold no duplicate or invalid
/// name, then `plan` runs, then the write. A planner error is returned as is and nothing is
/// written; a plan that renames nothing is [`SpecProblem::NothingSelected`] and nothing is written.
pub fn rename<E>(
    archive: &Path,
    key: &ArchiveKey,
    plan: impl FnOnce(&[EntryInfo]) -> Result<RenamePlan, E>,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<RenameReport, E>
where
    E: From<EngineError>,
{
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    log::debug!("rename: {}", archive.display());
    let outcome = with_archive_lock(locks, &archive, || Ok(rename_locked(&archive, key, plan, hooks)))?;
    let report = outcome?;
    log::debug!(
        "rename: {} done, {} renamed, {} dirs created, {} decoded, {} raw-copied",
        archive.display(),
        report.renamed.len(),
        report.dirs.len(),
        report.source_blocks_decoded,
        report.raw_copied_blocks
    );
    Ok(report)
}

/// The locked body. Its error is the caller's `E`, so a planner refusal and an engine failure come
/// back through one channel.
fn rename_locked<E>(
    archive: &Path,
    key: &ArchiveKey,
    plan: impl FnOnce(&[EntryInfo]) -> Result<RenamePlan, E>,
    hooks: &WriteHooks,
) -> Result<RenameReport, E>
where
    E: From<EngineError>,
{
    let open = open_for_selection(archive, key)?;
    let RenamePlan { rename, dirs } = plan(&open.entries())?;
    log::debug!(
        "rename: {} planned {} renames, {} dirs",
        archive.display(),
        rename.len(),
        dirs.len()
    );
    if rename.is_empty() {
        return Err(EngineError::InvalidSpec {
            archive: archive.to_path_buf(),
            problem: SpecProblem::NothingSelected,
        }
        .into());
    }
    let spec = WriteSpec {
        rename: rename.clone(),
        add: dirs.iter().map(|name| NewEntry::Dir { name: name.clone() }).collect(),
        ..WriteSpec::default()
    };
    let report = write_locked(archive, key, Some(open), spec, hooks)?;
    Ok(RenameReport {
        renamed: rename,
        dirs,
        publish: report.publish,
        source_blocks_decoded: report.source_blocks_decoded,
        raw_copied_blocks: report.raw_copied_blocks,
    })
}

#[cfg(test)]
mod tests;
