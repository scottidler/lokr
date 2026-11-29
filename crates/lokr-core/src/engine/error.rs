//! Typed engine errors. Callers match on variants (a wrong password, a refused archive, a write
//! that was not published); nothing parses a message.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

use super::inventory::InventoryMismatch;
use crate::collision::CollisionError;
use crate::entry::EntryNameError;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("an archive password must not be empty")]
    EmptyPassword,

    #[error("wrong password for {archive}")]
    WrongPassword { archive: PathBuf },

    #[error("{archive} needs a password")]
    PasswordRequired { archive: PathBuf },

    #[error("{archive} cannot be read as a 7z archive: {source}")]
    Unreadable {
        archive: PathBuf,
        #[source]
        source: sevenz_rust2::Error,
    },

    #[error("{archive} is refused by the archive policy: {violation}")]
    Policy {
        archive: PathBuf,
        violation: PolicyViolation,
    },

    #[error("invalid write to {archive}: {problem}")]
    InvalidSpec { archive: PathBuf, problem: SpecProblem },

    #[error(transparent)]
    EntryName(#[from] EntryNameError),

    #[error("cannot check a password against {archive}: {reason}")]
    PasswordUncheckable { archive: PathBuf, reason: &'static str },

    #[error("cannot merge {archive} into itself")]
    SameArchive { archive: PathBuf },

    /// The archive at the path is not the one this write opened (another inode, or a different
    /// size or mtime), or a new archive's path was taken meanwhile. Checked under the archive
    /// lock just before the rename, and before an unchanged add or write-back returns: nothing is
    /// published and the caller deletes no source.
    #[error(
        "{archive} changed while lokr was writing it (another writer?); nothing was published and no source was deleted"
    )]
    ArchiveChanged { archive: PathBuf },

    /// A write that only changes an existing archive (remove) found none at the path.
    #[error("no archive at {archive}")]
    NoArchive { archive: PathBuf },

    /// `get` found something at a target's path before it wrote anything, or something took the
    /// path after that check. Nothing is overwritten.
    #[error(
        "{target} already exists; lokr get never overwrites, so nothing was written; move it away or pass -o another directory"
    )]
    TargetExists { target: PathBuf },

    /// `get` found a non-directory (a symlink included) where a target needs a directory.
    #[error("{path} is in the way of {target}: it is not a directory, so nothing was written")]
    TargetBlocked { path: PathBuf, target: PathBuf },

    #[error("{archive} holds entry {name:?} more than once")]
    DuplicateEntry { archive: PathBuf, name: String },

    #[error(transparent)]
    Collision(#[from] CollisionError),

    #[error("{context} {path}: {source}")]
    Io {
        context: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("encoding {archive} failed: {source}")]
    Encode {
        archive: PathBuf,
        #[source]
        source: sevenz_rust2::Error,
    },

    #[error("inventory check of {archive} failed: {mismatch}")]
    Inventory {
        archive: PathBuf,
        mismatch: InventoryMismatch,
    },

    /// The write failed before the rename: the original archive is untouched and the temp file
    /// is removed.
    #[error("archive {archive} not published: {cause}")]
    NotPublished {
        archive: PathBuf,
        #[source]
        cause: Box<EngineError>,
    },
}

impl EngineError {
    pub(crate) fn io(context: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            context,
            path: path.into(),
            source,
        }
    }

    /// Classify an error from reading an archive: a wrong or missing password is its own
    /// variant, never folded into "unreadable".
    pub(crate) fn from_read(archive: impl Into<PathBuf>, source: sevenz_rust2::Error) -> Self {
        let archive = archive.into();
        match source {
            sevenz_rust2::Error::MaybeBadPassword(_) => Self::WrongPassword { archive },
            sevenz_rust2::Error::PasswordRequired => Self::PasswordRequired { archive },
            source => Self::Unreadable { archive, source },
        }
    }
}

/// Why the archive policy refuses an archive. Raw copy keeps a block's original coders, so a
/// plaintext or weak block would survive under a new, encrypted header.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PolicyViolation {
    #[error("its header is not encrypted")]
    HeaderNotEncrypted,
    #[error("block {block} is not AES-encrypted")]
    BlockNotEncrypted { block: usize },
    #[error("block {block} uses a weak key derivation (num_cycles_power {num_cycles_power}, need >= {minimum})")]
    WeakKdf {
        block: usize,
        num_cycles_power: u8,
        minimum: u8,
    },
}

/// A write that is rejected before any byte is written.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SpecProblem {
    #[error("entry {0:?} is listed twice")]
    DuplicateName(String),
    #[error("entry {0:?} already exists and is not being replaced")]
    NameExists(String),
    #[error("entry {0:?} is to be removed but is not in the archive")]
    RemoveMissing(String),
    #[error("directory entry {0:?} would land on a file of the same name; remove or rename one of them first")]
    DirOverFile(String),
    /// `add` without `--replace`: the file stays unless the user says to replace it.
    #[error("directory entry {0:?} would land on a file of the same name; add with --replace to replace the file")]
    DirOverFileNeedsReplace(String),
    /// The resulting tree would hold a file `file` and an entry `entry` under it: no checkout
    /// can create both, so the archive could never be extracted again.
    #[error("entry {entry:?} needs {file:?} to be a directory, but the archive would hold {file:?} as a file")]
    FileIsParent { file: String, entry: String },
    /// A remove or a get whose selector chose no entry: nothing is written.
    #[error("no entry is selected")]
    NothingSelected,
    /// A selector chose a name the archive does not hold.
    #[error("entry {0:?} is not in the archive")]
    NotInArchive(String),
    /// A `get` selector placed two different entries on one target: neither is written.
    #[error("{first:?} and {second:?} would both be written to {target:?}")]
    SameTarget {
        target: String,
        first: String,
        second: String,
    },
}
