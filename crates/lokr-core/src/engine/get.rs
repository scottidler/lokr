//! `get`: write the entries a caller's selector chooses into an existing output directory, as
//! `<dir>/<entry name>`. Files are `0600`, directories `0700`; a selected directory entry is
//! created empty.
//!
//! - Every target is checked before the first write: an existing target (anything at its path, a
//!   symlink included), or a non-directory (a symlink included) in the way of one of its parents,
//!   is an error and nothing is written.
//! - Writes are anchored to the output directory's fd: each directory on the way is opened with
//!   `O_NOFOLLOW` and each file created with `O_EXCL | O_NOFOLLOW`, so a race after the check can
//!   neither redirect a write nor overwrite a file.
//! - Only blocks holding a selected file are decoded; the other entries of a decoded block are
//!   drained by the decoder.
//! - No archive lock: the archive is read through one open fd, so a concurrent publish (a rename)
//!   leaves this read on the archive it opened.
//! - A failure after the first write removes what this `get` created, so a retry is not refused
//!   by its own leftovers. Each path is removed only while it is still the file or directory this
//!   `get` made (same device and inode): one replaced since, by an editor's atomic save say, is
//!   the user's and stays.

mod anchor;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::ExtractHooks;
use super::source::{BlockDecodes, EntryInfo, EntryKind, open_accepted};
use crate::entry::validate_entry_name;
use anchor::{Anchor, Ident, Made, Removal, create_at, mkdir_at};

/// What [`get`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetReport {
    /// Every selected entry written, sorted: files (empty ones included) and directory entries.
    pub written: BTreeSet<String>,
    pub files: usize,
    pub dirs: usize,
    /// Blocks decoded to write the selected files.
    pub blocks_decoded: usize,
    /// Blocks the archive holds.
    pub blocks: usize,
}

/// Write into `out` (an existing directory, canonical) the entries of `archive` that `select`
/// chooses from its inventory. The inventory must hold no duplicate or invalid name; then `select`
/// runs; then every target is checked; then the writes. A selector error is returned as is and
/// nothing is written; an empty selection is [`SpecProblem::NothingSelected`].
pub fn get<E>(
    archive: &Path,
    key: &ArchiveKey,
    out: &Path,
    select: impl FnOnce(&[EntryInfo]) -> Result<BTreeSet<String>, E>,
    hooks: &ExtractHooks,
) -> Result<GetReport, E>
where
    E: From<EngineError>,
{
    log::debug!("get: {} into {}", archive.display(), out.display());
    let mut open = open_accepted(archive, key)?;
    let entries = open.entries();
    let mut by_name: BTreeMap<&str, &EntryInfo> = BTreeMap::new();
    for entry in &entries {
        validate_entry_name(&entry.name).map_err(EngineError::from)?;
        if by_name.insert(entry.name.as_str(), entry).is_some() {
            return Err(EngineError::DuplicateEntry {
                archive: archive.to_path_buf(),
                name: entry.name.clone(),
            }
            .into());
        }
    }
    let selected = select(&entries)?;
    let invalid = |problem| EngineError::InvalidSpec {
        archive: archive.to_path_buf(),
        problem,
    };
    if selected.is_empty() {
        return Err(invalid(SpecProblem::NothingSelected).into());
    }
    let mut chosen: Vec<&EntryInfo> = Vec::with_capacity(selected.len());
    for name in &selected {
        match by_name.get(name.as_str()) {
            Some(entry) => chosen.push(entry),
            None => return Err(invalid(SpecProblem::NotInArchive(name.clone())).into()),
        }
    }
    check_targets(out, &selected)?;

    let anchor = Anchor::open(out).map_err(|e| EngineError::io("cannot open output directory", out, e))?;
    let mut made = Vec::new();
    let written = write_chosen(&mut open, archive, out, &anchor, &chosen, hooks, &mut made);
    match written {
        Ok(report) => {
            log::debug!(
                "get: {} files, {} dirs into {}, {} of {} blocks decoded",
                report.files,
                report.dirs,
                out.display(),
                report.blocks_decoded,
                report.blocks
            );
            Ok(report)
        }
        Err(e) => {
            remove_made(&anchor, out, &made);
            Err(e.into())
        }
    }
}

/// Refuse a target that exists, or one with a non-directory in the way of a parent. Paths are
/// checked with `lstat`, so a symlink counts as in the way: the anchored writes would refuse it.
fn check_targets(out: &Path, selected: &BTreeSet<String>) -> Result<(), EngineError> {
    for name in selected {
        let target = out.join(name);
        let mut walked = out.to_path_buf();
        let mut parents_exist = true;
        if let Some((dirs, _)) = name.rsplit_once('/') {
            for segment in dirs.split('/') {
                walked.push(segment);
                match fs::symlink_metadata(&walked) {
                    Ok(meta) if meta.file_type().is_dir() => {}
                    Ok(_) => {
                        return Err(EngineError::TargetBlocked { path: walked, target });
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        parents_exist = false;
                        break;
                    }
                    Err(e) => return Err(EngineError::io("cannot check", walked, e)),
                }
            }
        }
        if !parents_exist {
            continue;
        }
        match fs::symlink_metadata(&target) {
            Ok(_) => return Err(EngineError::TargetExists { target }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(EngineError::io("cannot check", target, e)),
        }
    }
    Ok(())
}

/// Directory entries first (sorted, so a parent entry precedes its children), then empty files,
/// then one decode per block holding a chosen file.
fn write_chosen(
    open: &mut super::source::OpenArchive,
    archive: &Path,
    out: &Path,
    anchor: &Anchor,
    chosen: &[&EntryInfo],
    hooks: &ExtractHooks,
    made: &mut Vec<Made>,
) -> Result<GetReport, EngineError> {
    let mut written = BTreeSet::new();
    let mut dirs = 0;
    let mut files = 0;
    for entry in chosen.iter().filter(|e| e.kind == EntryKind::Dir) {
        let (parent, leaf) = anchor
            .parent_of(&entry.name, made)
            .map_err(|e| EngineError::io("cannot create directory", out.join(&entry.name), e))?;
        mkdir_at(parent.as_fd(), leaf).map_err(|e| target_error(out, &entry.name, e, "cannot create directory"))?;
        let ident = Ident::at(parent.as_fd(), leaf)
            .map_err(|e| EngineError::io("cannot stat created directory", out.join(&entry.name), e))?;
        made.push(Made {
            name: entry.name.clone(),
            dir: true,
            ident,
        });
        written.insert(entry.name.clone());
        dirs += 1;
    }
    for entry in chosen.iter().filter(|e| e.kind == EntryKind::EmptyFile) {
        create_file(anchor, out, &entry.name, made)?;
        run_hook(hooks, &out.join(&entry.name))?;
        written.insert(entry.name.clone());
        files += 1;
    }

    let wanted: BTreeSet<&str> = chosen
        .iter()
        .filter(|e| e.kind == EntryKind::File)
        .map(|e| e.name.as_str())
        .collect();
    let blocks: BTreeSet<usize> = chosen.iter().filter_map(|e| e.block).collect();
    let total_blocks = open.archive().blocks.len();
    let mut decodes = BlockDecodes::default();
    let (source_archive, source_file, password) = open.parts_mut();
    // The decoder's callback can only fail with an io::Error; the first real cause is kept here.
    let mut failure: Option<EngineError> = None;
    for block in blocks {
        let decoded = decodes.decode(
            archive,
            source_archive,
            source_file,
            password,
            block,
            |entry, reader| {
                if !wanted.contains(entry.name()) {
                    return Ok(());
                }
                let result = create_file(anchor, out, entry.name(), made).and_then(|mut file| {
                    io::copy(reader, &mut file)
                        .map_err(|e| EngineError::io("cannot write", out.join(entry.name()), e))?;
                    run_hook(hooks, &out.join(entry.name()))
                });
                match result {
                    Ok(()) => {
                        written.insert(entry.name().to_string());
                        files += 1;
                        Ok(())
                    }
                    Err(e) => {
                        let message = e.to_string();
                        failure.get_or_insert(e);
                        Err(io::Error::other(message))
                    }
                }
            },
        );
        if let Err(e) = decoded {
            return Err(failure.take().unwrap_or(e));
        }
    }
    if written.len() != chosen.len() {
        return Err(EngineError::io(
            "not every selected entry was decoded from",
            archive,
            io::ErrorKind::UnexpectedEof.into(),
        ));
    }
    Ok(GetReport {
        written,
        files,
        dirs,
        blocks_decoded: decodes.count(),
        blocks: total_blocks,
    })
}

fn create_file(anchor: &Anchor, out: &Path, name: &str, made: &mut Vec<Made>) -> Result<fs::File, EngineError> {
    let (parent, leaf) = anchor
        .parent_of(name, made)
        .map_err(|e| EngineError::io("cannot create directory for", out.join(name), e))?;
    let file = create_at(parent.as_fd(), leaf).map_err(|e| target_error(out, name, e, "cannot create"))?;
    let ident = Ident::of(file.as_fd()).map_err(|e| EngineError::io("cannot stat created file", out.join(name), e))?;
    made.push(Made {
        name: name.to_string(),
        dir: false,
        ident,
    });
    Ok(file)
}

/// Something took the target's name after the check: never overwritten, reported as existing.
fn target_error(out: &Path, name: &str, e: io::Error, context: &'static str) -> EngineError {
    let target: PathBuf = out.join(name);
    if e.kind() == io::ErrorKind::AlreadyExists {
        EngineError::TargetExists { target }
    } else {
        EngineError::io(context, target, e)
    }
}

fn run_hook(hooks: &ExtractHooks, path: &Path) -> Result<(), EngineError> {
    match &hooks.after_entry {
        Some(hook) => hook(path).map_err(|e| EngineError::io("cannot write", path, e)),
        None => Ok(()),
    }
}

/// Remove what a failed `get` created, last first, skipping a path replaced since. A failure here
/// is logged: the original error is what the caller sees.
fn remove_made(anchor: &Anchor, out: &Path, made: &[Made]) {
    let mut removed = 0;
    for item in made.iter().rev() {
        match anchor.remove(item) {
            Ok(Removal::Removed) => removed += 1,
            Ok(Removal::Replaced) => log::warn!(
                "get: {} was replaced after this get created it; left in place",
                out.join(&item.name).display()
            ),
            Err(e) => log::warn!(
                "get: cannot remove {} after a failed get: {e}",
                out.join(&item.name).display()
            ),
        }
    }
    log::debug!("get: removed {removed} of {} paths after a failure", made.len());
}

#[cfg(test)]
mod tests;
