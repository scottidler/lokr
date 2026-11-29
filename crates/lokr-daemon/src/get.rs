//! `get`'s daemon-side rule: no target lands directly in a watched folder. The watcher would
//! archive the file it finds there and delete it, so the plaintext the user asked for would vanish
//! back into an archive. A watcher watches only its folder's own entries, so the rule is on the
//! target's parent directory alone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lokr_core::display::shown;
use thiserror::Error;

use crate::watch::WatchSpec;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{} would land in {}, which lokr watches into {}; the watch would archive it and delete it, so nothing was written; pass -o another directory",
    shown(.target),
    shown(.folder),
    shown(.archive)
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

/// Refuse the first target (in target order) of `targets` under `out` whose parent directory is a
/// watched folder. `targets` are relative to `out`, where `get` writes them (the `cp -r` layout,
/// not the entry names); `out` is canonical and targets hold no `..`, so the lexical parent is the
/// directory the write lands in.
pub fn check_unwatched<'a>(
    out: &Path,
    targets: impl IntoIterator<Item = &'a str>,
    watched: &[Watched],
) -> Result<(), IntoWatchedFolder> {
    let targets: BTreeSet<&str> = targets.into_iter().collect();
    for name in targets {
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

    fn names<'a>(list: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
        list.iter().copied()
    }

    #[test]
    fn a_target_in_a_watched_output_dir_is_refused() {
        let err = check_unwatched(Path::new("/home/u/inbox"), names(&["x.jpg"]), &inbox()).unwrap_err();
        assert_eq!(err.target, PathBuf::from("/home/u/inbox/x.jpg"));
        assert_eq!(err.folder, PathBuf::from("/home/u/inbox"));
        assert!(err.to_string().contains("pass -o another directory"), "{err}");
    }

    #[test]
    fn a_target_whose_parent_is_a_watched_subdir_of_the_output_dir_is_refused() {
        let err = check_unwatched(Path::new("/home/u"), names(&["a.txt", "inbox/x.jpg"]), &inbox()).unwrap_err();
        assert_eq!(err.target, PathBuf::from("/home/u/inbox/x.jpg"));
    }

    #[test]
    fn targets_beside_or_below_a_watched_folder_are_allowed() {
        let ok = ["x.jpg", "inbox2/x.jpg", "inbox/sub/x.jpg"];
        assert_eq!(check_unwatched(Path::new("/home/u"), names(&ok), &inbox()), Ok(()));
        assert_eq!(check_unwatched(Path::new("/home/u/inbox"), names(&ok), &[]), Ok(()));
    }
}
