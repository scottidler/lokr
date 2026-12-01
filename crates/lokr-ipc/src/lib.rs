//! lokr wire contract: newline-delimited JSON between `lokr` and `lokr-daemon`.
//!
//! Every message is an [`Envelope`]: a `version` field plus the tagged body.

#![deny(clippy::unwrap_used)]

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const PROTOCOL_VERSION: u32 = 2;

/// Checkout ids are 8 lowercase hex digits: safe as a file name, never a path.
pub const CHECKOUT_ID_LEN: usize = 8;

/// Whether `id` is a well-formed checkout id. The CLI uses it to tell an id from an archive path,
/// and the daemon refuses anything else before it touches a path.
pub fn is_checkout_id(id: &str) -> bool {
    id.len() == CHECKOUT_ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Longest accepted line, newline excluded. The daemon refuses anything longer.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Bound on reading a request line and on writing either side's line: a peer that connects and
/// stalls must not hold a connection open forever.
pub const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Request {
    Unlock {
        archive: String,
        /// Zeroed on drop on both sides of the socket.
        password: Zeroizing<String>,
    },
    Add {
        archive: String,
        paths: Vec<AddPath>,
        cwd: String,
        /// An incoming file replaces an entry of the same name that holds different bytes;
        /// otherwise both are kept, the incoming one under its keep-both name.
        replace: bool,
    },
    /// A live checkout of the archive is returned, its expiry extended to the later of its own
    /// and now + `duration`; otherwise a new one is made.
    Checkout {
        archive: String,
        /// humantime string; `None` means the daemon's configured default.
        duration: Option<String>,
    },
    Checkin {
        /// A checkout id, or an archive's absolute path: an absolute path naming an existing file
        /// is the archive, whose one checkout is checked in; anything else is an id. The daemon
        /// resolves an archive to its checkout id before asking for a password, and names the id
        /// in its `NeedPassword`, so the resend carries the id.
        id_or_archive: String,
        /// Also remove the entries whose files are gone from the checkout, in the same write; only
        /// while the archive is unchanged since the checkout and lokr itself removed no file from
        /// it.
        prune: bool,
    },
    Merge {
        src: String,
        dst: String,
    },
    Remove {
        archive: String,
        /// Operands as typed; the daemon normalizes and matches them.
        names: Vec<String>,
        /// Every operand is a glob pattern; otherwise every operand is a literal name.
        glob: bool,
    },
    /// The entries of an archive, read from its header. Takes no lock and decodes no block.
    List {
        archive: String,
    },
    /// Write the named entries into `dir` in the `cp -r` layout: each name's subtree lands under
    /// its last segment, so `trip/x.jpg` is written to `<dir>/x.jpg` and `trip` to
    /// `<dir>/trip/...`. Two names with the same last segment are refused before any write. Takes
    /// no lock; decodes only the blocks holding a named file.
    Get {
        archive: String,
        /// Literal entry names as typed; the daemon normalizes and matches them as `rm` does.
        names: Vec<String>,
        /// The output directory, canonicalized by the client.
        dir: String,
    },
    /// Rename entries, `mv` style, without decoding a block. When `to` ends in `/` or names a
    /// directory of the archive, each `from` moves into it under its last segment; otherwise there
    /// is exactly one `from`, renamed to `to`. A directory takes its subtree, and missing parent
    /// directories are created as directory entries. Refused before any write: a target that
    /// exists, `from == to`, a directory moved into itself, two sources on one target, and a live
    /// checkout of the archive.
    Move {
        archive: String,
        /// Entry names as typed; the daemon normalizes and matches them literally.
        from: Vec<String>,
        /// As typed: a trailing `/` is read before normalization strips it.
        to: String,
    },
    /// Drop cached keys and mark their identities locked, so no sibling's key re-opens them by
    /// probing until an unlock. Exactly one of `archive` and `all` is set.
    Lock {
        /// One archive's identity: its key, if any, is dropped and the identity marked.
        archive: Option<String>,
        /// Every cached key is dropped and each dropped identity marked.
        all: bool,
    },
    /// Resolve the archive's key without doing an operation: `OpResult::Ready` when a key is cached
    /// or a cached key opens it, otherwise `NeedPassword`. `passwd` sends it first, so the current
    /// password is asked for before the new one.
    Ready {
        archive: String,
    },
    /// Re-encrypt the archive under `new_password`, keeping its block boundaries, and cache the
    /// new key for this archive only once the result is published. Sent only after `Ready`
    /// succeeded; a `NeedPassword` answer means a `lock` dropped the key meanwhile.
    Passwd {
        archive: String,
        /// Zeroed on drop on both sides of the socket.
        new_password: Zeroizing<String>,
    },
    Status,
}

/// One `add` argument: the absolute path the daemon opens. The daemon names the entry from its
/// canonical path, never from how it was typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddPath {
    pub path: String,
}

/// Hand-written so a logged request can never carry the password.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Request::Unlock { archive, .. } => f
                .debug_struct("Unlock")
                .field("archive", archive)
                .field("password", &format_args!("<redacted>"))
                .finish(),
            Request::Add {
                archive,
                paths,
                cwd,
                replace,
            } => f
                .debug_struct("Add")
                .field("archive", archive)
                .field("paths", paths)
                .field("cwd", cwd)
                .field("replace", replace)
                .finish(),
            Request::Checkout { archive, duration } => f
                .debug_struct("Checkout")
                .field("archive", archive)
                .field("duration", duration)
                .finish(),
            Request::Checkin { id_or_archive, prune } => f
                .debug_struct("Checkin")
                .field("id_or_archive", id_or_archive)
                .field("prune", prune)
                .finish(),
            Request::Merge { src, dst } => f.debug_struct("Merge").field("src", src).field("dst", dst).finish(),
            Request::Remove { archive, names, glob } => f
                .debug_struct("Remove")
                .field("archive", archive)
                .field("names", names)
                .field("glob", glob)
                .finish(),
            Request::List { archive } => f.debug_struct("List").field("archive", archive).finish(),
            Request::Get { archive, names, dir } => f
                .debug_struct("Get")
                .field("archive", archive)
                .field("names", names)
                .field("dir", dir)
                .finish(),
            Request::Move { archive, from, to } => f
                .debug_struct("Move")
                .field("archive", archive)
                .field("from", from)
                .field("to", to)
                .finish(),
            Request::Lock { archive, all } => f
                .debug_struct("Lock")
                .field("archive", archive)
                .field("all", all)
                .finish(),
            Request::Ready { archive } => f.debug_struct("Ready").field("archive", archive).finish(),
            Request::Passwd { archive, .. } => f
                .debug_struct("Passwd")
                .field("archive", archive)
                .field("new_password", &format_args!("<redacted>"))
                .finish(),
            Request::Status => f.write_str("Status"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Response {
    Ok {
        result: OpResult,
    },
    NeedPassword {
        archive: String,
        create: bool,
        /// For a `Checkin` by archive: the checkout id the archive resolved to. The client resends
        /// the checkin by this id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout: Option<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum OpResult {
    Unlocked,
    Added {
        added: u32,
        replaced: u32,
        unchanged: u32,
        /// Sources not deleted because they no longer matched the archived content; the CLI
        /// names each one and exits 1.
        kept: Vec<KeptSource>,
        /// In argument order, up to a cap on their encoded size: every entry added under its own
        /// name, and every input stored under its keep-both name.
        entries: Vec<AddedEntry>,
        /// Entries past the cap, not listed.
        more: u64,
    },
    CheckedOut {
        id: String,
        dir: String,
        expires_at: String,
    },
    CheckedIn {
        id: String,
        /// The checkout's archive identity, for the `lokr rm` hint.
        archive: String,
        /// Edited and new files written to the archive.
        written: u32,
        /// Files kept both ways because the archive entry changed since checkout.
        saved_as: Vec<SavedAs>,
        /// What the checkout lost: files gone from it, a gone directory standing for its subtree.
        /// Sorted, up to a cap on their encoded size. Without `prune` they are still in the
        /// archive; with it they were removed (`pruned` counts the entries).
        deleted: Vec<String>,
        /// Deleted names past the cap, not listed.
        deleted_more: u64,
        /// Files were missing from the checkout, but lokr had removed unchanged files from it
        /// itself (a checkin that gave up partway), so it cannot tell which the user deleted: `deleted` is empty
        /// rather than naming files the user kept.
        deleted_unknown: bool,
        /// Archive entries `prune` removed: the deleted files, and each deleted directory's
        /// entries.
        pruned: u64,
    },
    Merged {
        /// SRC entries added under their own name.
        added: u32,
        /// SRC entries already in DST (same name and content, or same content at the keep-both
        /// name), and directories DST already has.
        deduped: u32,
        /// SRC entries whose name holds other content in DST, added under the keep-both name.
        renamed: Vec<SavedAs>,
        /// SRC when DST holds every entry but SRC was not deleted; `None` when SRC was deleted.
        kept: Option<KeptSource>,
    },
    Removed {
        /// Entries removed.
        removed: u64,
        /// The removed names, sorted, up to a cap on their encoded size.
        names: Vec<String>,
        /// Removed names past the cap, not listed.
        more: u64,
    },
    Listed {
        /// Sorted by name, up to a cap on their encoded size.
        entries: Vec<ListedEntry>,
        /// Entries past the cap, not listed.
        more: u64,
    },
    Got {
        /// The output directory written into.
        dir: String,
        /// Entries written: files and directory entries.
        written: u64,
        /// The written paths, relative to `dir`, sorted, up to a cap on their encoded size.
        names: Vec<String>,
        /// Written paths past the cap, not listed.
        more: u64,
    },
    Moved {
        /// Entries renamed: every entry of each moved subtree.
        moved: u64,
        /// Old and new name of each, sorted by old name, up to a cap on their encoded size.
        entries: Vec<MovedEntry>,
        /// Renamed entries past the cap, not listed.
        more: u64,
    },
    Locked {
        /// The identities locked, sorted: the one named, or every one whose key `--all` dropped
        /// (empty when nothing was cached).
        archives: Vec<String>,
    },
    /// A key for the archive is cached.
    Ready,
    /// The archive was re-encrypted under the new password, which is now its cached key.
    Rekeyed,
    Status(StatusReport),
}

/// One entry of an archive as `ls` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedEntry {
    pub name: String,
    pub kind: ListedKind,
    /// Uncompressed bytes; 0 for a directory and for an empty file.
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListedKind {
    File,
    Dir,
}

/// One entry `mv` renamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedEntry {
    pub from: String,
    pub to: String,
}

/// An entry name `add` reports, so the user sees the name to use with `rm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedEntry {
    /// The name the archive holds.
    pub name: String,
    /// The name asked for, when it already held different bytes and `name` is its keep-both
    /// name.
    pub kept_both_of: Option<String>,
}

/// A source `add` archived but did not delete, or a SRC `merge` merged but did not delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptSource {
    /// The source as added.
    pub path: String,
    /// Where the file is now: `path` when it was restored, else its private delete name.
    pub left_at: String,
    pub reason: String,
}

/// An entry written under its keep-both name: at checkout write-back, the archive entry at `name`
/// changed since checkout; at merge, DST holds other content at `name`. Both versions are kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAs {
    pub name: String,
    pub saved_as: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReport {
    /// Archive paths only, never key material.
    pub unlocked: Vec<String>,
    pub checkouts: Vec<CheckoutInfo>,
    pub watchers: Vec<WatcherInfo>,
    pub memory: MemoryLock,
}

/// Whether the daemon's memory is locked out of swap (`mlockall`). JSON: `"locked"` or
/// `{"not-locked":{"limit":8388608}}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryLock {
    Locked,
    /// The hard `RLIMIT_MEMLOCK`, in bytes, was finite, so the daemon did not lock its memory.
    NotLocked {
        limit: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutInfo {
    pub id: String,
    pub archive: String,
    pub expires_at: String,
    pub unsaved_edits: bool,
    /// `lokr unlock <archive>` when no key is cached for the archive (a lock, a screen lock, a
    /// sleep or a restart dropped it): edits made now are deleted at expiry unless it is unlocked.
    pub fix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherInfo {
    pub path: String,
    pub archive: String,
    #[serde(flatten)]
    pub state: WatchState,
}

/// Where a watcher stands, as its worker last wrote it. `pending` counts every candidate file in
/// the watched folder not yet archived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum WatchState {
    /// A key is cached for the archive and nothing is blocked.
    Watching { pending: u64 },
    /// No key is cached for the archive: ready files wait for `lokr unlock`.
    WaitingForKey { pending: u64 },
    /// Getting the archive's key failed for a reason other than a missing key.
    KeyError { pending: u64, message: String },
    /// The watch never registered.
    Inactive { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub version: u32,
    #[serde(flatten)]
    pub body: T,
}

impl<T> Envelope<T> {
    pub fn new(body: T) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    TooLong { len: usize },
    VersionMismatch { ours: u32, theirs: u32 },
    Malformed(String),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::TooLong { len } => write!(f, "line of {len} bytes exceeds the {MAX_LINE_BYTES} byte limit"),
            WireError::VersionMismatch { ours, theirs } => {
                write!(f, "protocol version mismatch: ours is {ours}, peer sent {theirs}")
            }
            WireError::Malformed(why) => write!(f, "malformed message: {why}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Serialize one message as a single line ending in `\n`.
pub fn encode_line<T: Serialize>(body: T) -> Result<String, WireError> {
    let mut line = serde_json::to_string(&Envelope::new(body)).map_err(|e| WireError::Malformed(e.to_string()))?;
    line.push('\n');
    Ok(line)
}

/// Serialize one message as a single line ending in `\n`, appended to `out`. A caller that
/// sends a password passes a `Zeroizing` buffer reserved with [`MAX_LINE_BYTES`] + 1 bytes, so
/// the line never reallocates and leaves no unzeroed copy behind. A line over the cap is an error.
pub fn encode_line_into<T: Serialize>(body: T, out: &mut Vec<u8>) -> Result<(), WireError> {
    let start = out.len();
    serde_json::to_writer(&mut *out, &Envelope::new(body)).map_err(|e| WireError::Malformed(e.to_string()))?;
    let len = out.len() - start;
    if len > MAX_LINE_BYTES {
        return Err(WireError::TooLong { len });
    }
    out.push(b'\n');
    Ok(())
}

/// Parse one line (trailing newline optional), enforcing the length cap and the version.
pub fn decode_line<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, WireError> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.len() > MAX_LINE_BYTES {
        return Err(WireError::TooLong { len: line.len() });
    }
    let value: serde_json::Value = serde_json::from_str(line).map_err(|e| WireError::Malformed(e.to_string()))?;
    let theirs = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| WireError::Malformed("missing numeric `version`".to_string()))?;
    if theirs != u64::from(PROTOCOL_VERSION) {
        return Err(WireError::VersionMismatch {
            ours: PROTOCOL_VERSION,
            theirs: u32::try_from(theirs).unwrap_or(u32::MAX),
        });
    }
    let envelope: Envelope<T> = serde_json::from_value(value).map_err(|e| WireError::Malformed(e.to_string()))?;
    Ok(envelope.body)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
