//! `get`'s daemon-side rule: no target lands directly in a watched folder. The watcher would
//! archive the file it finds there and delete it, so the plaintext the user asked for would vanish
//! back into an archive. A watcher watches only its folder's own entries, so the rule is on the
//! target's parent directory alone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::watch::WatchSpec;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{target} would land in {folder}, which lokr watches into {archive}; the watch would archive it and delete it, so nothing was written; pass -o another directory"
)]
pub struct IntoWatchedFolder {
    pub target: PathBuf,
    pub folder: PathBuf,
    pub archive: PathBuf,
}

/// A watched folder and the archive its watcher writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watched {
    pub folder: PathBuf,
    pub archive: PathBuf,
}

impl Watched {
    pub fn of(specs: &[WatchSpec]) -> Vec<Self> {
        specs
            .iter()
            .map(|spec| Self {
                folder: spec.dir.clone(),
                archive: spec.archive.clone(),
            })
            .collect()
    }
}

/// Refuse the first target (in name order) of `selected` under `out` whose parent directory is a
/// watched folder. `out` is canonical and entry names hold no `..`, so the lexical parent is the
/// directory the write lands in.
pub fn check_unwatched(out: &Path, selected: &BTreeSet<String>, watched: &[Watched]) -> Result<(), IntoWatchedFolder> {
    for name in selected {
        let target = out.join(name);
        let Some(parent) = target.parent() else {
            continue;
        };
        if let Some(watch) = watched.iter().find(|w| w.folder == parent) {
            log::debug!(
                "check_unwatched: {} lands in watched {}",
                target.display(),
                watch.folder.display()
            );
            return Err(IntoWatchedFolder {
                target: target.clone(),
                folder: watch.folder.clone(),
                archive: watch.archive.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn inbox() -> Vec<Watched> {
        vec![Watched {
            folder: "/home/u/inbox".into(),
            archive: "/home/u/inbox/box.7z".into(),
        }]
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_target_in_a_watched_output_dir_is_refused() {
        let err = check_unwatched(Path::new("/home/u/inbox"), &names(&["x.jpg"]), &inbox()).unwrap_err();
        assert_eq!(err.target, PathBuf::from("/home/u/inbox/x.jpg"));
        assert_eq!(err.folder, PathBuf::from("/home/u/inbox"));
        assert!(err.to_string().contains("pass -o another directory"), "{err}");
    }

    #[test]
    fn a_target_whose_parent_is_a_watched_subdir_of_the_output_dir_is_refused() {
        let err = check_unwatched(Path::new("/home/u"), &names(&["a.txt", "inbox/x.jpg"]), &inbox()).unwrap_err();
        assert_eq!(err.target, PathBuf::from("/home/u/inbox/x.jpg"));
    }

    #[test]
    fn targets_beside_or_below_a_watched_folder_are_allowed() {
        let ok = names(&["x.jpg", "inbox2/x.jpg", "inbox/sub/x.jpg"]);
        assert_eq!(check_unwatched(Path::new("/home/u"), &ok, &inbox()), Ok(()));
        assert_eq!(check_unwatched(Path::new("/home/u/inbox"), &ok, &[]), Ok(()));
    }
}
