//! The operands of `rm`, `get` and `mv`, the entry names they select, and where `get` writes them.
//!
//! - Classification is syntactic: without `--glob` every operand is a literal name (`*`, `?` and
//!   `[` are ordinary characters); with `--glob` (rm only) every operand is a glob pattern. What
//!   the archive holds never changes what an operand means, so a retry means what the first run
//!   meant.
//! - Every operand is normalized as `add` names an entry (`normalize_entry_name`); `..`, NUL, `\`
//!   and an empty result are refused before any matching.
//! - The selectable paths `P` are every entry name plus every implicit directory path (each
//!   proper prefix of an entry name that ends before a `/`). An operand selects paths in `P`, and
//!   each selected path takes its subtree: the entry itself and every entry under `path/`.
//! - A glob matches one path segment per pattern segment (`*`, `?`, `[...]` stay within one); a
//!   `**` segment spans zero or more segments, one or more when it ends the pattern. A path
//!   segment that starts with `.` is matched only by a pattern segment that starts with a literal
//!   `.`, so `**` never crosses one: `add`'s `require_literal_leading_dot`.
//! - An operand that selects nothing is an error naming it, with the entry the user probably
//!   meant, and nothing is removed or written.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use lokr_core::display::shown;
use lokr_core::engine::{EntryInfo, Placement};
use lokr_core::entry::{EntryNameError, normalize_entry_name};
use thiserror::Error;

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
    /// The operand is a literal that looks like a pattern, and the command has `--glob`.
    pub glob_hint: bool,
}

impl std::fmt::Display for NoMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} matches no entry in {}", self.operand, shown(&self.archive))?;
        if let Some(name) = &self.suggestion {
            write!(f, "; did you mean {name}?")?;
        }
        if self.glob_hint {
            write!(f, "; pass --glob to match it as a pattern")?;
        }
        Ok(())
    }
}

impl std::error::Error for NoMatch {}

/// Two `get` operands whose subtrees would land under one root: the same last segment.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{first} and {second} would both be written to {}; nothing was written; get them one at a time with different -o directories",
    shown(.target)
)]
pub struct SameTarget {
    pub first: String,
    pub second: String,
    /// The output directory joined with the shared last segment.
    pub target: PathBuf,
}

/// Why `get`'s operands placed nothing.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlaceError {
    #[error(transparent)]
    NoMatch(#[from] NoMatch),
    #[error(transparent)]
    SameTarget(#[from] SameTarget),
}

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

/// Parsed `rm` or `get` operands, in the order given.
#[derive(Debug, Clone)]
pub struct Operands {
    operands: Vec<Operand>,
    /// Set by `rm`, the one command with `--glob`: an unmatched literal that looks like a pattern
    /// gets told so.
    offer_glob: bool,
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
        Ok(Self {
            operands,
            offer_glob: false,
        })
    }

    /// For a command that has `--glob`: an unmatched literal operand holding `*`, `?` or `[` is
    /// answered with the hint to pass it.
    pub fn offering_glob(mut self) -> Self {
        self.offer_glob = true;
        self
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
            for path in self.selected_paths(archive, operand, &paths)? {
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

    /// Each operand with the path it selects, in the order given: `mv`'s sources. Parsed without
    /// `--glob`, an operand selects exactly one path; the first that selects nothing is an error.
    pub fn paths(&self, archive: &Path, entries: &[EntryInfo]) -> Result<Vec<(String, String)>, NoMatch> {
        let names: BTreeSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        let paths = selectable_paths(&names);
        let mut out = Vec::with_capacity(self.operands.len());
        for operand in &self.operands {
            for path in self.selected_paths(archive, operand, &paths)? {
                out.push((operand.typed.clone(), path.to_string()));
            }
        }
        Ok(out)
    }

    /// `get`'s placements, the `cp -r` layout: each selected path's subtree lands under the
    /// path's last segment, so `trip/x.jpg` is written to `x.jpg`, `trip/sub/y.jpg` (operand
    /// `trip/sub`) to `sub/y.jpg`, and `trip/sub/y.jpg` (operand `trip`) to `trip/sub/y.jpg`. Two
    /// different selected paths with the same last segment would land on one target and are
    /// refused; the same path selected twice is placed once. An entry under two selected paths
    /// (`trip` and `trip/x.jpg`) is placed under both.
    /// `out` only names the target in a refusal.
    pub fn place(&self, archive: &Path, out: &Path, entries: &[EntryInfo]) -> Result<Vec<Placement>, PlaceError> {
        self.place_names(archive, out, entries.iter().map(|e| e.name.as_str()))
    }

    fn place_names<'a>(
        &self,
        archive: &Path,
        out: &Path,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<Placement>, PlaceError> {
        let names: BTreeSet<&str> = names.into_iter().collect();
        let paths = selectable_paths(&names);
        // Each root (a last segment) and the operand and selected path that claimed it.
        let mut roots: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
        let mut placed = Vec::new();
        for operand in &self.operands {
            for path in self.selected_paths(archive, operand, &paths)? {
                let root = path.rsplit('/').next().unwrap_or(path);
                match roots.get(root) {
                    Some((_, claimed)) if *claimed == path => continue,
                    Some((first, _)) => {
                        return Err(PlaceError::SameTarget(SameTarget {
                            first: first.to_string(),
                            second: operand.typed.clone(),
                            target: out.join(root),
                        }));
                    }
                    None => {
                        roots.insert(root, (operand.typed.as_str(), path));
                    }
                }
                for entry in subtree(&names, path) {
                    let target = format!("{root}{}", &entry[path.len()..]);
                    placed.push(Placement::new(entry, target));
                }
            }
        }
        log::debug!(
            "place: {} operands placed {} entries of {} in {}",
            self.operands.len(),
            placed.len(),
            names.len(),
            archive.display()
        );
        Ok(placed)
    }

    /// The paths of `paths` one operand selects; none is a [`NoMatch`] naming it.
    fn selected_paths<'p>(
        &self,
        archive: &Path,
        operand: &Operand,
        paths: &BTreeSet<&'p str>,
    ) -> Result<Vec<&'p str>, NoMatch> {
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
            let glob_hint = self.offer_glob
                && matches!(operand.matcher, Matcher::Literal(_))
                && operand.typed.contains(['*', '?', '[']);
            return Err(NoMatch {
                operand: operand.typed.clone(),
                archive: archive.to_path_buf(),
                suggestion,
                glob_hint,
            });
        }
        Ok(selected)
    }
}

/// Why `normalize_entry_name` refused an operand, without repeating the operand.
pub(crate) fn name_reason(error: &EntryNameError) -> String {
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
pub(crate) fn selectable_paths<'a>(names: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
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
pub(crate) fn subtree<'a>(names: &BTreeSet<&'a str>, path: &str) -> Vec<&'a str> {
    let prefix = format!("{path}/");
    let under = names
        .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
        .copied()
        .take_while(|name| name.starts_with(&prefix));
    names.get(path).copied().into_iter().chain(under).collect()
}

#[cfg(test)]
mod tests;
