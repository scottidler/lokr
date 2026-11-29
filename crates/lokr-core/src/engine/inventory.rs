//! The inventory gate: the proof required before any source is deleted. The expected set has one
//! `(name, kind, size, digest)` per entry. Raw-copied entries carry the source header's CRC32 and
//! must sit in the raw-copied block they came from, at the same ordinal inside it as in the
//! source: a raw copy keeps a block's entry order, so a name bound to another entry of its block
//! (a rename map misapplied, even between two entries of equal size and CRC32) is caught by its
//! position. Added and re-encoded entries carry the
//! SHA-256 taken while reading their sources (a rekey: while decoding the old archive) and must sit
//! in their new block, which is decoded in full. Raw-copied blocks are proven byte-identical by hashing their packed streams, without a
//! decode. Any difference fails the write.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use thiserror::Error;

use super::crypto::ArchiveKey;
use super::error::EngineError;
use super::source::{self, BlockDecodes, EntryKind, OpenArchive};
use crate::digest::Sha256Digest;

/// What an expected entry's content must match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExpectedContent {
    /// Raw-copied: the source header's CRC32, in this block of the new archive, at this ordinal
    /// among the block's entries with data (the entry's ordinal in its source block).
    Raw { crc32: u32, block: usize, ordinal: usize },
    /// Added or re-encoded: the SHA-256 of the bytes, in this new block of the new archive (new
    /// blocks follow the raw-copied ones).
    Encoded { sha256: Sha256Digest, block: usize },
    /// A directory or an empty file.
    NoData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExpectedEntry {
    pub kind: EntryKind,
    pub size: u64,
    pub content: ExpectedContent,
}

/// The expected set for one write.
#[derive(Debug, Default)]
pub(crate) struct ExpectedInventory {
    entries: BTreeMap<String, ExpectedEntry>,
    /// For each raw-copied block of the new archive, in order, its index in the source archive.
    raw_blocks: Vec<usize>,
    /// Blocks encoded by this write, after the raw-copied ones.
    new_blocks: usize,
}

impl ExpectedInventory {
    pub(crate) fn insert(&mut self, name: &str, entry: ExpectedEntry) -> Result<(), InventoryMismatch> {
        if self.entries.insert(name.to_string(), entry).is_some() {
            return Err(InventoryMismatch::DuplicateName(name.to_string()));
        }
        Ok(())
    }

    /// Record a raw-copied block; returns its index in the new archive.
    pub(crate) fn push_raw_block(&mut self, source_block: usize) -> usize {
        self.raw_blocks.push(source_block);
        self.raw_blocks.len() - 1
    }

    pub(crate) fn raw_block_count(&self) -> usize {
        self.raw_blocks.len()
    }

    /// Record a block encoded by this write, after every raw-copied block; returns its index in
    /// the new archive.
    pub(crate) fn push_new_block(&mut self) -> usize {
        self.new_blocks += 1;
        self.raw_blocks.len() + self.new_blocks - 1
    }
}

/// Why the gate failed, by entry name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InventoryMismatch {
    #[error("entry {0:?} appears more than once")]
    DuplicateName(String),
    #[error("entry {0:?} is missing")]
    Missing(String),
    #[error("entry {0:?} was not expected")]
    Unexpected(String),
    #[error("entry {name:?} is a {actual}, expected a {expected}")]
    KindDiffers {
        name: String,
        expected: EntryKind,
        actual: EntryKind,
    },
    #[error("entry {name:?} has {actual} bytes, expected {expected}")]
    SizeDiffers { name: String, expected: u64, actual: u64 },
    #[error("entry {name:?} has CRC32 {actual}, expected {expected:08x}")]
    Crc32Differs {
        name: String,
        expected: u32,
        actual: Crc32Display,
    },
    #[error("entry {name:?} is in block {actual:?}, expected block {expected:?}")]
    WrongBlock {
        name: String,
        expected: Option<usize>,
        actual: Option<usize>,
    },
    #[error("entry {name:?} is entry {actual:?} of its block, expected entry {expected}")]
    WrongPosition {
        name: String,
        expected: usize,
        actual: Option<usize>,
    },
    #[error("entry {name:?} has SHA-256 {actual}, expected {expected}")]
    Sha256Differs {
        name: String,
        expected: Sha256Digest,
        actual: Sha256Digest,
    },
    #[error("raw-copied entry {0:?} has no CRC32 in the source header")]
    MissingCrc32(String),
    #[error("added entry {0:?} was never fed to the encoder")]
    NotEncoded(String),
    #[error("entry {0:?} was not found when its block was decoded")]
    NotDecoded(String),
    #[error("archive has {actual} blocks, expected {expected}")]
    BlockCount { expected: usize, actual: usize },
    #[error("raw-copied block {block} does not have the source's packed bytes")]
    PackedStreamsDiffer { block: usize },
}

/// A CRC32 that may be absent from a header, for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crc32Display(pub Option<u32>);

impl fmt::Display for Crc32Display {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(crc) => write!(f, "{crc:08x}"),
            None => f.write_str("<none>"),
        }
    }
}

/// Re-open the temp archive and prove it holds exactly the expected set. Returns how many blocks
/// of the temp archive were decoded (the new blocks only).
pub(crate) fn verify(
    temp: &Path,
    key: &ArchiveKey,
    expected: &ExpectedInventory,
    mut source: Option<&mut OpenArchive>,
) -> Result<usize, EngineError> {
    log::debug!(
        "verify: {} expecting {} entries",
        temp.display(),
        expected.entries.len()
    );
    let fail = |mismatch: InventoryMismatch| EngineError::Inventory {
        archive: temp.to_path_buf(),
        mismatch,
    };
    let mut written = source::open(temp, key)?;

    let expected_blocks = expected.raw_blocks.len() + expected.new_blocks;
    let actual_blocks = written.archive().blocks.len();
    if actual_blocks != expected_blocks {
        return Err(fail(InventoryMismatch::BlockCount {
            expected: expected_blocks,
            actual: actual_blocks,
        }));
    }

    for (block, source_block) in expected.raw_blocks.iter().enumerate() {
        let source = source
            .as_deref_mut()
            .ok_or_else(|| fail(InventoryMismatch::PackedStreamsDiffer { block }))?;
        if source.packed_stream_digests(*source_block)? != written.packed_stream_digests(block)? {
            return Err(fail(InventoryMismatch::PackedStreamsDiffer { block }));
        }
    }

    let ordinals = source::block_ordinals(written.archive());
    let mut seen = BTreeSet::new();
    for (entry, ordinal) in source::header_inventory(written.archive()).into_iter().zip(ordinals) {
        if !seen.insert(entry.name.clone()) {
            return Err(fail(InventoryMismatch::DuplicateName(entry.name)));
        }
        let want = expected
            .entries
            .get(&entry.name)
            .ok_or_else(|| fail(InventoryMismatch::Unexpected(entry.name.clone())))?;
        if entry.kind != want.kind {
            return Err(fail(InventoryMismatch::KindDiffers {
                name: entry.name,
                expected: want.kind,
                actual: entry.kind,
            }));
        }
        if entry.size != want.size {
            return Err(fail(InventoryMismatch::SizeDiffers {
                name: entry.name,
                expected: want.size,
                actual: entry.size,
            }));
        }
        let (want_block, want_ordinal) = match want.content {
            ExpectedContent::Raw { crc32, block, ordinal } => {
                if entry.crc32 != Some(crc32) {
                    return Err(fail(InventoryMismatch::Crc32Differs {
                        name: entry.name,
                        expected: crc32,
                        actual: Crc32Display(entry.crc32),
                    }));
                }
                (Some(block), Some(ordinal))
            }
            ExpectedContent::Encoded { block, .. } => (Some(block), None),
            ExpectedContent::NoData => (None, None),
        };
        if entry.block != want_block {
            return Err(fail(InventoryMismatch::WrongBlock {
                name: entry.name,
                expected: want_block,
                actual: entry.block,
            }));
        }
        if let Some(expected) = want_ordinal
            && ordinal != Some(expected)
        {
            return Err(fail(InventoryMismatch::WrongPosition {
                name: entry.name,
                expected,
                actual: ordinal,
            }));
        }
    }
    if let Some(missing) = expected.entries.keys().find(|name| !seen.contains(*name)) {
        return Err(fail(InventoryMismatch::Missing(missing.clone())));
    }

    let mut decodes = BlockDecodes::default();
    let mut decoded = BTreeMap::new();
    let (archive, file, password) = written.parts_mut();
    for block in expected.raw_blocks.len()..expected_blocks {
        decodes.decode(temp, archive, file, password, block, |entry, reader| {
            decoded.insert(entry.name().to_string(), Sha256Digest::of_reader(reader)?);
            Ok(())
        })?;
    }
    for (name, want) in &expected.entries {
        let ExpectedContent::Encoded { sha256: want_sha, .. } = want.content else {
            continue;
        };
        let actual = *decoded
            .get(name)
            .ok_or_else(|| fail(InventoryMismatch::NotDecoded(name.clone())))?;
        if actual != want_sha {
            return Err(fail(InventoryMismatch::Sha256Differs {
                name: name.clone(),
                expected: want_sha,
                actual,
            }));
        }
    }
    log::debug!("verify: {} passed, {} blocks decoded", temp.display(), decodes.count());
    Ok(decodes.count())
}
