//! `rm`'s operands and the names they select.
//!
//! - Classification is syntactic: without `--glob` every operand is a literal name (`*`, `?` and
//!   `[` are ordinary characters); with `--glob` every operand is a glob pattern. What the archive
//!   holds never changes what an operand means, so a retry means what the first run meant.
//! - Every operand is normalized as `add` names an entry (`normalize_entry_name`); `..`, NUL, `\`
//!   and an empty result are refused before any matching.
//! - The selectable paths `P` are every entry name plus every implicit directory path (each
//!   proper prefix of an entry name that ends before a `/`). An operand selects paths in `P`, and
//!   each selected path takes its subtree: the entry itself and every entry under `path/`.
//! - A glob matches one path segment per pattern segment (`*`, `?`, `[...]` stay within one); a
//!   `**` segment spans zero or more segments, one or more when it ends the pattern. A path
//!   segment that starts with `.` is matched only by a pattern segment that starts with a literal
//!   `.`, so `**` never crosses one: `add`'s `require_literal_leading_dot`.
//! - An operand that selects nothing is an error naming it, and nothing is removed.

use std::collections::BTreeSet;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use lokr_core::engine::EntryInfo;
use lokr_core::entry::{EntryNameError, normalize_entry_name};
use thiserror::Error;

/// Cap on the encoded JSON size of the names a reply lists (rm's removed names, add's entries). The client reads at most
/// `MAX_LINE_BYTES` (1 MiB) of a reply, so a count cannot bound the line; bytes do.
pub const NAME_PREVIEW_BYTES: usize = 64 * 1024;

/// The pattern segment that spans directories.
const ANY_DEPTH: &str = "**";

/// An operand refused before any matching.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OperandError {
    #[error("{operand} is not a valid entry name: {reason}")]
    InvalidName { operand: String, reason: String },
    #[error("{operand} is not a valid glob pattern: {reason}")]
    BadGlob { operand: String, reason: String },
}

/// An operand that selects no path of the archive, with the entry the user probably meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoMatch {
    pub operand: String,
    pub archive: PathBuf,
    pub suggestion: Option<String>,
}

impl std::fmt::Display for NoMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} matches no entry in {}", self.operand, self.archive.display())?;
        if let Some(name) = &self.suggestion {
            write!(f, "; did you mean {name}?")?;
        }
        Ok(())
    }
}

impl std::error::Error for NoMatch {}

/// The least similar a name may be (strsim's normalized Levenshtein, 0 to 1) and still be offered.
const SUGGESTION_FLOOR: f64 = 0.6;

/// The path of `paths` a mistyped literal `name` most likely meant: one with the same file name
/// first (an entry added under an old long name still ends in its file name), then the closest by
/// edit distance. `paths` iterates in order, so a tie goes to the first.
fn suggest<'a>(name: &str, paths: impl Iterator<Item = &'a str> + Clone) -> Option<String> {
    let file_name = name.rsplit('/').next().unwrap_or(name);
    if let Some(same) = paths.clone().find(|path| path.rsplit('/').next() == Some(file_name)) {
        return Some(same.to_string());
    }
    let mut best: Option<(f64, &str)> = None;
    for path in paths {
        let score = strsim::normalized_levenshtein(name, path);
        if score >= SUGGESTION_FLOOR && best.is_none_or(|(top, _)| score > top) {
            best = Some((score, path));
        }
    }
    best.map(|(_, path)| path.to_string())
}

#[derive(Debug, Clone)]
enum Segment {
    /// `**`: zero or more segments, none hidden.
    AnyDepth,
    /// One segment. `literal_dot`: the pattern segment starts with `.`, so it may match a hidden
    /// segment.
    One { glob: GlobMatcher, literal_dot: bool },
}

#[derive(Debug, Clone)]
enum Matcher {
    Literal(String),
    Glob(Vec<Segment>),
}

#[derive(Debug, Clone)]
struct Operand {
    /// As the user typed it: errors name this.
    typed: String,
    matcher: Matcher,
}

/// Parsed `rm` operands, in the order given.
#[derive(Debug, Clone)]
pub struct Operands {
    operands: Vec<Operand>,
}

impl Operands {
    /// Normalize and classify every operand: all literal names, or all glob patterns under
    /// `glob`. The first refused operand fails the whole command.
    pub fn parse(typed: &[String], glob: bool) -> Result<Self, OperandError> {
        log::debug!("parse: {} operands, glob {glob}", typed.len());
        let mut operands = Vec::with_capacity(typed.len());
        for operand in typed {
            let normalized = normalize_entry_name(operand).map_err(|e| OperandError::InvalidName {
                operand: operand.clone(),
                reason: name_reason(&e),
            })?;
            let matcher = if glob {
                Matcher::Glob(compile(operand, &normalized)?)
            } else {
                Matcher::Literal(normalized)
            };
            operands.push(Operand {
                typed: operand.clone(),
                matcher,
            });
        }
        Ok(Self { operands })
    }

    /// The entry names of `entries` the operands remove: the union of every selected path's
    /// subtree. The first operand (in the order given) that selects nothing is an error.
    pub fn select(&self, archive: &Path, entries: &[EntryInfo]) -> Result<BTreeSet<String>, NoMatch> {
        self.select_names(archive, entries.iter().map(|e| e.name.as_str()))
    }

    fn select_names<'a>(
        &self,
        archive: &Path,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<BTreeSet<String>, NoMatch> {
        let names: BTreeSet<&str> = names.into_iter().collect();
        let paths = selectable_paths(&names);
        let mut removed = BTreeSet::new();
        for operand in &self.operands {
            let selected: Vec<&str> = match &operand.matcher {
                Matcher::Literal(name) => paths.get(name.as_str()).copied().into_iter().collect(),
                Matcher::Glob(segments) => paths
                    .iter()
                    .copied()
                    .filter(|path| glob_matches(segments, &path.split('/').collect::<Vec<_>>()))
                    .collect(),
            };
            if selected.is_empty() {
                let suggestion = match &operand.matcher {
                    Matcher::Literal(name) => suggest(name, paths.iter().copied()),
                    Matcher::Glob(_) => None,
                };
                return Err(NoMatch {
                    operand: operand.typed.clone(),
                    archive: archive.to_path_buf(),
                    suggestion,
                });
            }
            for path in selected {
                removed.extend(subtree(&names, path).into_iter().map(str::to_string));
            }
        }
        log::debug!(
            "select: {} operands selected {} of {} entries in {}",
            self.operands.len(),
            removed.len(),
            names.len(),
            archive.display()
        );
        Ok(removed)
    }
}

/// Why `normalize_entry_name` refused an operand, without repeating the operand.
fn name_reason(error: &EntryNameError) -> String {
    match error {
        EntryNameError::DotDot(_) => "it has a `..` segment".to_string(),
        EntryNameError::Empty(_) => "it is empty after normalization".to_string(),
        EntryNameError::BadCharacter(_) => "it holds a NUL or a backslash".to_string(),
        EntryNameError::NotNormalized { .. } => error.to_string(),
    }
}

/// One matcher per segment of the normalized pattern.
fn compile(typed: &str, normalized: &str) -> Result<Vec<Segment>, OperandError> {
    normalized
        .split('/')
        .map(|segment| {
            if segment == ANY_DEPTH {
                return Ok(Segment::AnyDepth);
            }
            let glob = GlobBuilder::new(segment)
                .literal_separator(true)
                .build()
                .map_err(|e| OperandError::BadGlob {
                    operand: typed.to_string(),
                    reason: e.kind().to_string(),
                })?
                .compile_matcher();
            Ok(Segment::One {
                glob,
                literal_dot: segment.starts_with('.'),
            })
        })
        .collect()
}

fn is_hidden(segment: &str) -> bool {
    segment.starts_with('.')
}

/// Whether `segments` matches the whole of `path`. `matched[i][j]`: pattern `segments[i..]`
/// matches `path[j..]`.
fn glob_matches(segments: &[Segment], path: &[&str]) -> bool {
    let (n, m) = (segments.len(), path.len());
    let mut matched = vec![vec![false; m + 1]; n + 1];
    matched[n][m] = true;
    for i in (0..n).rev() {
        for j in (0..=m).rev() {
            matched[i][j] = match &segments[i] {
                Segment::One { glob, literal_dot } => {
                    j < m && (*literal_dot || !is_hidden(path[j])) && glob.is_match(path[j]) && matched[i + 1][j + 1]
                }
                // A trailing `**` takes everything left, at least one segment.
                Segment::AnyDepth if i + 1 == n => j < m && path[j..].iter().all(|s| !is_hidden(s)),
                Segment::AnyDepth => matched[i + 1][j] || (j < m && !is_hidden(path[j]) && matched[i][j + 1]),
            };
        }
    }
    matched[0][0]
}

/// `P`: every entry name plus each proper prefix of one that ends before a `/`.
fn selectable_paths<'a>(names: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
    let mut paths = BTreeSet::new();
    for name in names {
        paths.insert(*name);
        for (at, _) in name.match_indices('/') {
            paths.insert(&name[..at]);
        }
    }
    paths
}

/// The entry `path`, if there is one, and every entry under `path/`. Slash-bounded: `docs` never
/// takes `docs2/x`.
fn subtree<'a>(names: &BTreeSet<&'a str>, path: &str) -> Vec<&'a str> {
    let prefix = format!("{path}/");
    let under = names
        .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
        .copied()
        .take_while(|name| name.starts_with(&prefix));
    names.get(path).copied().into_iter().chain(under).collect()
}

/// The removed names a reply lists: sorted, as many as fit in `cap` bytes of encoded JSON (each
/// quoted, escaped name plus its separator), and how many more there are.
pub fn preview(removed: &BTreeSet<String>, cap: usize) -> (Vec<String>, u64) {
    let mut listed = Vec::new();
    let mut used = 0usize;
    for name in removed {
        let cost = json_len(name) + 1;
        if used + cost > cap {
            break;
        }
        used += cost;
        listed.push(name.clone());
    }
    let more = u64::try_from(removed.len() - listed.len()).unwrap_or(u64::MAX);
    (listed, more)
}

/// The entries an `ls` reply lists: sorted by name, as many as fit in `cap` bytes of each entry's
/// encoded JSON plus its separator, and how many more there are. The cap counts the whole entry,
/// not the name alone, so the reply line stays far under the client's read limit however short
/// the names are.
pub fn list_preview(entries: &[EntryInfo], cap: usize) -> eyre::Result<(Vec<lokr_ipc::ListedEntry>, u64)> {
    let mut sorted: Vec<&EntryInfo> = entries.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut listed = Vec::new();
    let mut used = 0usize;
    for info in &sorted {
        let (kind, size) = match info.kind {
            lokr_core::engine::EntryKind::Dir => (lokr_ipc::ListedKind::Dir, 0),
            _ => (lokr_ipc::ListedKind::File, info.size),
        };
        let entry = lokr_ipc::ListedEntry {
            name: info.name.clone(),
            kind,
            size,
        };
        let cost = serde_json::to_string(&entry)?.len() + 1;
        if used + cost > cap {
            break;
        }
        used += cost;
        listed.push(entry);
    }
    let more = u64::try_from(sorted.len() - listed.len()).unwrap_or(u64::MAX);
    Ok((listed, more))
}

/// The length of `name` as a JSON string, quotes included, escaped the way serde_json escapes.
pub(crate) fn json_len(name: &str) -> usize {
    2 + name
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            c if u32::from(c) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

#[cfg(test)]
mod tests;
