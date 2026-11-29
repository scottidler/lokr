//! `mv`'s operands and the rename plan they make, `mv` style:
//!
//! - `TO` ending in `/` (read before normalization strips it), or naming a directory of the
//!   archive (an explicit dir entry or an implicit one, a prefix of entry names), is a directory:
//!   each `FROM` moves into it under its last segment.
//! - Otherwise there is exactly one `FROM`, renamed to `TO`.
//! - A `FROM` is a literal entry name or directory path, matched as `rm` matches it; a directory
//!   takes its subtree. Missing parent directories of a target are created as dir entries.
//! - Refused before any write: a target that exists, a `FROM` that is already its target, a
//!   directory moved into its own subtree, two sources on one target, and overlapping sources
//!   (`a` and `a/b`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lokr_core::display::shown;
use lokr_core::engine::{EntryInfo, EntryKind, RenamePlan};
use lokr_core::entry::normalize_entry_name;
use lokr_ipc::MovedEntry;
use thiserror::Error;

use crate::select::{NoMatch, OperandError, Operands, name_reason, selectable_paths, subtree};

/// Why `mv` moved nothing.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MoveError {
    #[error(transparent)]
    NoMatch(#[from] NoMatch),
    #[error("{target} already exists in {}; nothing was moved", shown(.archive))]
    TargetExists { target: String, archive: PathBuf },
    #[error("{from} is already {target}; nothing was moved")]
    SameName { from: String, target: String },
    #[error("cannot move {from} into itself ({target}); nothing was moved")]
    IntoItself { from: String, target: String },
    #[error("{first} and {second} would both move to {target}; nothing was moved")]
    SameTarget {
        first: String,
        second: String,
        target: String,
    },
    #[error("{inner} is inside {outer}, which is also moved; name only {outer}")]
    Overlap { outer: String, inner: String },
    #[error(
        "moving several entries needs a directory: {to} is not a directory of {}; end it with / to create one",
        shown(.archive)
    )]
    NotADirectory { to: String, archive: PathBuf },
}

/// Parsed `mv` operands.
#[derive(Debug, Clone)]
pub struct MoveOperands {
    from: Operands,
    /// `TO` normalized.
    to: String,
    /// `TO` as typed, for messages.
    to_typed: String,
    /// `TO` ended in `/`: a directory, created when missing.
    to_is_dir: bool,
}

impl MoveOperands {
    /// Normalize every operand; the first refused one fails the command. The trailing `/` of `to`
    /// is read first, since normalization strips it.
    pub fn parse(from: &[String], to: &str) -> Result<Self, OperandError> {
        log::debug!("parse: {} sources to {to:?}", from.len());
        let to_is_dir = to.ends_with('/');
        let normalized = normalize_entry_name(to).map_err(|e| OperandError::InvalidName {
            operand: to.to_string(),
            reason: name_reason(&e),
        })?;
        Ok(Self {
            from: Operands::parse(from, false)?,
            to: normalized,
            to_typed: to.to_string(),
            to_is_dir,
        })
    }

    /// The renames and the dirs to create, from the archive's inventory `entries`.
    pub fn plan(&self, archive: &Path, entries: &[EntryInfo]) -> Result<RenamePlan, MoveError> {
        let names: BTreeSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        let paths = selectable_paths(&names);
        let explicit_dirs: BTreeSet<&str> = entries
            .iter()
            .filter(|e| e.kind == EntryKind::Dir)
            .map(|e| e.name.as_str())
            .collect();
        let is_dir = |path: &str| paths.contains(path) && (explicit_dirs.contains(path) || !names.contains(path));

        let sources = self.from.paths(archive, entries)?;
        check_overlap(&sources)?;
        let into = self.to_is_dir || is_dir(&self.to);
        if !into && sources.len() > 1 {
            return Err(MoveError::NotADirectory {
                to: self.to_typed.clone(),
                archive: archive.to_path_buf(),
            });
        }

        // Each target and the source typed for it.
        let mut targets: BTreeMap<String, &str> = BTreeMap::new();
        let mut rename = BTreeMap::new();
        for (typed, path) in &sources {
            let target = if into {
                let last = path.rsplit('/').next().unwrap_or(path);
                format!("{}/{last}", self.to)
            } else {
                self.to.clone()
            };
            if target == *path {
                return Err(MoveError::SameName {
                    from: typed.clone(),
                    target,
                });
            }
            if target.starts_with(&format!("{path}/")) {
                return Err(MoveError::IntoItself {
                    from: typed.clone(),
                    target,
                });
            }
            if let Some(first) = targets.get(&target) {
                return Err(MoveError::SameTarget {
                    first: first.to_string(),
                    second: typed.clone(),
                    target,
                });
            }
            for entry in subtree(&names, path) {
                rename.insert(entry.to_string(), format!("{target}{}", &entry[path.len()..]));
            }
            targets.insert(target, typed);
        }

        let unmoved: BTreeSet<&str> = names
            .iter()
            .copied()
            .filter(|name| !rename.contains_key(*name))
            .collect();
        let unmoved_paths = selectable_paths(&unmoved);
        if let Some(target) = targets.keys().find(|target| unmoved_paths.contains(target.as_str())) {
            return Err(MoveError::TargetExists {
                target: target.clone(),
                archive: archive.to_path_buf(),
            });
        }
        let mut dirs = BTreeSet::new();
        for target in targets.keys() {
            for (at, _) in target.match_indices('/') {
                let parent = &target[..at];
                if !unmoved_paths.contains(parent) {
                    dirs.insert(parent.to_string());
                }
            }
        }
        log::debug!(
            "plan: {} sources, {} renames, {} dirs created in {}",
            sources.len(),
            rename.len(),
            dirs.len(),
            archive.display()
        );
        Ok(RenamePlan { rename, dirs })
    }
}

/// Refuse a source inside another source: moving the outer one already moves it.
fn check_overlap(sources: &[(String, String)]) -> Result<(), MoveError> {
    for (outer_typed, outer) in sources {
        for (inner_typed, inner) in sources {
            if inner.starts_with(&format!("{outer}/")) {
                return Err(MoveError::Overlap {
                    outer: outer_typed.clone(),
                    inner: inner_typed.clone(),
                });
            }
        }
    }
    Ok(())
}

/// The renames a reply lists: sorted by old name, as many as fit in `cap` bytes of each pair's
/// encoded JSON plus its separator, and how many more there are.
pub fn preview(renamed: &BTreeMap<String, String>, cap: usize) -> eyre::Result<(Vec<MovedEntry>, u64)> {
    let mut listed = Vec::new();
    let mut used = 0usize;
    for (from, to) in renamed {
        let entry = MovedEntry {
            from: from.clone(),
            to: to.clone(),
        };
        let cost = serde_json::to_string(&entry)?.len() + 1;
        if used + cost > cap {
            break;
        }
        used += cost;
        listed.push(entry);
    }
    let more = u64::try_from(renamed.len() - listed.len()).unwrap_or(u64::MAX);
    Ok((listed, more))
}

#[cfg(test)]
mod tests;
