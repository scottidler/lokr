//! The SRC delete at the end of a merge, run under both archive locks once DST is durable:
//!
//! 1. The `before_src_delete` hook (a test seam).
//! 2. `lstat` SRC: any of `(dev, ino, size, mtime_ns, ctime_ns)` differing from the stamp taken
//!    when SRC was opened keeps it in place. ctime cannot be set from user space, so any write to
//!    the inode since the open shows here.
//! 3. Rename SRC to its private delete name (`.<src>.lokr-del-<pid>`), never over an existing file.
//! 4. `lstat` the delete name: the `(dev, ino)` merged is unlinked. Anything else is renamed back
//!    when SRC's name is free, else left at the delete name and reported there.

use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::SrcOutcome;
use crate::engine::hooks::WriteHooks;
use crate::engine::stamp::rename_noreplace;
use crate::names;

const NANOS_PER_SEC: i128 = 1_000_000_000;

pub(super) const SRC_CHANGED: &str = "SRC changed during the merge";
pub(super) const SRC_NAME_TAKEN: &str = "SRC's name was taken";

/// One version of SRC's inode as `lstat` sees it. Unlike [`crate::engine::ArchiveStamp`] it
/// carries ctime, which no user-space write can preserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SrcStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

impl SrcStamp {
    pub(super) fn of(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.size(),
            mtime_ns: i128::from(metadata.mtime()) * NANOS_PER_SEC + i128::from(metadata.mtime_nsec()),
            ctime_ns: i128::from(metadata.ctime()) * NANOS_PER_SEC + i128::from(metadata.ctime_nsec()),
        }
    }

    pub(super) fn same_inode(&self, other: &Self) -> bool {
        (self.dev, self.ino) == (other.dev, other.ino)
    }
}

/// Delete `src` if it is still the inode stamped `before`; otherwise keep it and say where. Logs
/// the outcome at info.
pub(super) fn delete_src(src: &Path, before: &SrcStamp, hooks: &WriteHooks) -> SrcOutcome {
    let outcome = stage_and_unlink(src, before, hooks);
    match &outcome {
        SrcOutcome::Deleted => log::info!("merge: {} deleted", src.display()),
        SrcOutcome::Kept { left_at, reason } => {
            log::info!("merge: {} kept at {}: {reason}", src.display(), left_at.display());
        }
        SrcOutcome::Untouched => {}
    }
    outcome
}

fn stage_and_unlink(src: &Path, before: &SrcStamp, hooks: &WriteHooks) -> SrcOutcome {
    if let Err(e) = WriteHooks::run(&hooks.before_src_delete, src) {
        return kept(src, format!("before-src-delete hook failed: {e}"));
    }
    match fs::symlink_metadata(src) {
        Ok(now) if SrcStamp::of(&now) == *before => {}
        Ok(now) => {
            log::warn!(
                "merge: {} changed since it was opened: {before:?} -> {:?}",
                src.display(),
                SrcStamp::of(&now)
            );
            return kept(src, SRC_CHANGED.to_string());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::warn!("merge: {} is gone since it was opened", src.display());
            return kept(src, SRC_CHANGED.to_string());
        }
        Err(e) => return kept(src, format!("cannot stat SRC: {e}")),
    }
    let staged = names::delete_staging_path(src);
    if let Err(e) = rename_noreplace(src, &staged) {
        return kept(src, format!("cannot rename SRC to {}: {e}", staged.display()));
    }
    log::debug!("merge: {} staged as {}", src.display(), staged.display());
    unlink_staged(src, &staged, before)
}

/// SRC was renamed to `staged`: unlink it when it is the inode stamped `before`, else put it back.
pub(super) fn unlink_staged(src: &Path, staged: &Path, before: &SrcStamp) -> SrcOutcome {
    let same = match fs::symlink_metadata(staged) {
        Ok(now) => SrcStamp::of(&now).same_inode(before),
        Err(e) => return kept(staged, format!("cannot stat {}: {e}", staged.display())),
    };
    if !same {
        log::warn!(
            "merge: {} is not the inode merged; restoring it to {}",
            staged.display(),
            src.display()
        );
        return restore(src, staged);
    }
    match fs::remove_file(staged) {
        Ok(()) => SrcOutcome::Deleted,
        Err(e) => kept(staged, format!("cannot unlink {}: {e}", staged.display())),
    }
}

/// Put a staged file that is not the merged SRC back under SRC's name, unless that name was taken
/// meanwhile.
fn restore(src: &Path, staged: &Path) -> SrcOutcome {
    match rename_noreplace(staged, src) {
        Ok(()) => kept(src, SRC_CHANGED.to_string()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => kept(staged, SRC_NAME_TAKEN.to_string()),
        Err(e) => kept(
            staged,
            format!("{SRC_CHANGED}; cannot rename it back to {}: {e}", src.display()),
        ),
    }
}

fn kept(left_at: &Path, reason: String) -> SrcOutcome {
    SrcOutcome::Kept {
        left_at: PathBuf::from(left_at),
        reason,
    }
}

#[cfg(test)]
mod tests;
