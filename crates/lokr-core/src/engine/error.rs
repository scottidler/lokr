//! Typed engine errors. Callers match on variants (a wrong password, a refused archive, a write
//! that was not published); nothing parses a message.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

use super::inventory::InventoryMismatch;
use crate::collision::CollisionError;
use crate::display::shown;
use crate::entry::EntryNameError;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("an archive password must not be empty")]
    EmptyPassword,

    #[error("wrong password for {}", shown(.archive))]
    WrongPassword { archive: PathBuf },

    #[error("{} needs a password", shown(.archive))]
    PasswordRequired { archive: PathBuf },

    #[error("{} cannot be read as a 7z archive: {source}", shown(.archive))]
    Unreadable {
        archive: PathBuf,
        #[source]
        source: sevenz_rust2::Error,
    },

    #[error("{} is refused by the archive policy: {violation}", shown(.archive))]
    Policy {
        archive: PathBuf,
        violation: PolicyViolation,
    },

    #[error("invalid write to {}: {problem}", shown(.archive))]
    InvalidSpec { archive: PathBuf, problem: SpecProblem },

    #[error(transparent)]
    EntryName(#[from] EntryNameError),

    #[error("cannot check a password against {}: {reason}", shown(.archive))]
    PasswordUncheckable { archive: PathBuf, reason: &'static str },

    #[error("cannot merge {} into itself", shown(.archive))]
    SameArchive { archive: PathBuf },

    /// A merge SRC named like a lokr temp archive or delete staging file. The write's temp-file
    /// setup could remove it before anything is published, so it is refused before any lock.
    #[error("{} is a lokr temp file or a delete staging file; lokr owns it, so it is not merged", shown(.archive))]
    LokrInternalSource { archive: PathBuf },

    /// The archive at the path is not the one this write opened (another inode, or a different
    /// size or mtime), or a new archive's path was taken meanwhile. Checked under the archive
    /// lock just before the rename, and before an unchanged add or write-back returns: nothing is
    /// published and the caller deletes no source.
    #[error("{} changed while lokr was writing it (another writer?); nothing was published and no source was deleted", shown(.archive))]
    ArchiveChanged { archive: PathBuf },

    /// `checkin --prune` found the archive changed (or gone) since the checkout was extracted: the
    /// lost names may not be what the user saw, so nothing is pruned and nothing is written.
    #[error("{} changed since the checkout; pruned nothing", shown(.archive))]
    ChangedSinceCheckout { archive: PathBuf },

    /// A write that only changes an existing archive (remove) found none at the path.
    #[error("no archive at {}", shown(.archive))]
    NoArchive { archive: PathBuf },

    /// `get` found something at a target's path before it wrote anything, or something took the
    /// path after that check. Nothing is overwritten.
    #[error(
        "{} already exists; lokr get never overwrites, so nothing was written; move it away or pass -o another directory",
        shown(.target)
    )]
    TargetExists { target: PathBuf },

    /// `get` found a non-directory (a symlink included) where a target needs a directory.
    #[error(
        "{} is in the way of {}: it is not a directory, so nothing was written",
        shown(.path),
        shown(.target)
    )]
    TargetBlocked { path: PathBuf, target: PathBuf },

    #[error("{} holds entry {name:?} more than once", shown(.archive))]
    DuplicateEntry { archive: PathBuf, name: String },

    /// A merge input whose inventory dedupe cannot prove against: a 7z anti-item in SRC or DST,
    /// a name DST holds twice, or a DST name `get` would refuse. Refused before anything is staged
    /// or written.
    #[error("{} holds {}; merge refuses it", shown(.archive), .why.holding(.entry))]
    Unmergeable {
        archive: PathBuf,
        entry: String,
        why: Unmergeable,
    },

    #[error(transparent)]
    Collision(#[from] CollisionError),

    #[error("{context} {}: {source}", shown(.path))]
    Io {
        context: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("encoding {} failed: {source}", shown(.archive))]
    Encode {
        archive: PathBuf,
        #[source]
        source: sevenz_rust2::Error,
    },

    #[error("inventory check of {} failed: {mismatch}", shown(.archive))]
    Inventory {
        archive: PathBuf,
        mismatch: InventoryMismatch,
    },

    /// The staging filesystem has less free space than the plaintext a rekey would stage.
    #[error("not enough space in {} to stage {}: {free} bytes free, {needed} bytes needed", shown(.dir), shown(.archive))]
    NoSpace {
        archive: PathBuf,
        dir: PathBuf,
        free: u64,
        needed: u64,
    },

    /// The write failed before the rename: the original archive is untouched and the temp file
    /// is removed.
    #[error("archive {} not published: {cause}", shown(.archive))]
    NotPublished {
        archive: PathBuf,
        #[source]
        cause: Box<EngineError>,
    },
}

/// Why [`EngineError::Unmergeable`] refused an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmergeable {
    /// The entry is a 7z anti-item: a delete marker, which reads as an empty file or a directory.
    DeleteMarker,
    /// DST holds the entry's name more than once.
    DuplicateName,
    /// A DST entry name `validate_entry_name` rejects, so `get` and `extract` refuse DST.
    InvalidName,
}

impl Unmergeable {
    fn holding(self, entry: &str) -> String {
        match self {
            Self::DeleteMarker => format!("a delete marker ({entry:?})"),
            Self::DuplicateName => format!("{entry:?} twice"),
            Self::InvalidName => format!("an invalid entry name ({entry:?})"),
        }
    }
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
    #[error("entry {0:?} is to be renamed but is not in the archive")]
    RenameMissing(String),
    #[error("entry {0:?} is to be both removed and renamed")]
    RenameRemoved(String),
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
