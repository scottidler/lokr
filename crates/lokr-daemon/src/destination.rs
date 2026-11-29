//! Where an archive lokr writes may live. lokr's runtime dir (`$XDG_RUNTIME_DIR/lokr/`) holds the
//! socket, the checkouts and the merge staging, which the daemon clears at startup: an archive
//! written there could be deleted by an ordinary restart, after `add` deleted its sources. Every
//! write destination (an `add` archive, a merge DST, a watch archive) is refused there.

use std::path::{Path, PathBuf};

use lokr_core::display::shown;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "archive {} is under lokr's runtime dir {}, which the daemon clears; pick a path outside it",
    shown(.archive),
    shown(.runtime_dir)
)]
pub struct ArchiveUnderRuntimeDir {
    pub archive: PathBuf,
    pub runtime_dir: PathBuf,
}

/// Refuse `archive` (an archive identity) when it is under `runtime_dir` (canonicalized).
pub fn check_archive_destination(archive: &Path, runtime_dir: &Path) -> Result<(), ArchiveUnderRuntimeDir> {
    if archive.starts_with(runtime_dir) {
        log::debug!(
            "check_archive_destination: {} is under {}",
            archive.display(),
            runtime_dir.display()
        );
        return Err(ArchiveUnderRuntimeDir {
            archive: archive.to_path_buf(),
            runtime_dir: runtime_dir.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_under_the_runtime_dir_is_refused() {
        let runtime = Path::new("/run/user/1000/lokr");
        for archive in ["/run/user/1000/lokr/merge/saved.7z", "/run/user/1000/lokr/box.7z"] {
            assert_eq!(
                check_archive_destination(Path::new(archive), runtime),
                Err(ArchiveUnderRuntimeDir {
                    archive: archive.into(),
                    runtime_dir: runtime.into(),
                })
            );
        }
    }

    #[test]
    fn archive_outside_the_runtime_dir_is_allowed() {
        let runtime = Path::new("/run/user/1000/lokr");
        for archive in [
            "/home/x/box.7z",
            "/run/user/1000/box.7z",
            "/run/user/1000/lokr-other/box.7z",
        ] {
            assert_eq!(check_archive_destination(Path::new(archive), runtime), Ok(()));
        }
    }
}
