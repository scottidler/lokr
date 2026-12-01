//! Reading an archive: open with a password, list, stream-hash entries, the archive policy check,
//! and the packed-stream hashes the inventory gate compares. Every block decode goes through
//! [`BlockDecodes::decode`], which counts it: that counter is the seam the "adding a new name
//! decodes no existing block" test pins.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use sevenz_rust2::{Archive, ArchiveEntry, BlockDecoder, Coder, EncoderMethod, Password, SIGNATURE_HEADER_SIZE};

use super::crypto::{ArchiveKey, KDF_NUM_CYCLES_POWER};
use super::error::{EngineError, PolicyViolation};
use super::stamp::ArchiveStamp;
use crate::digest::Sha256Digest;

/// The kind of an archive entry, as the inventory gate compares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryKind {
    File,
    EmptyFile,
    Dir,
}

impl EntryKind {
    pub(crate) fn of(entry: &ArchiveEntry) -> Self {
        if entry.is_directory() {
            Self::Dir
        } else if entry.has_stream() {
            Self::File
        } else {
            Self::EmptyFile
        }
    }
}

impl fmt::Display for EntryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::File => "file",
            Self::EmptyFile => "empty file",
            Self::Dir => "dir",
        })
    }
}

/// One entry of an archive's header inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryInfo {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    /// CRC32 from the header; `None` for entries without data.
    pub crc32: Option<u32>,
    /// The block holding the entry's data; `None` for entries without data.
    pub block: Option<usize>,
    /// A 7z anti-item (a delete marker in an update archive). lokr never writes one; `kind`
    /// reads it as an empty file or a directory.
    pub anti: bool,
}

/// An archive opened with a key: its parsed header, plus the file to read blocks from.
pub struct OpenArchive {
    path: PathBuf,
    archive: Archive,
    file: File,
    password: Password,
    /// The opened file's `(dev, ino, size, mtime)`, from `fstat` on `file`: a write checks the
    /// path still carries it before it publishes.
    stamp: ArchiveStamp,
}

impl fmt::Debug for OpenArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenArchive")
            .field("path", &self.path)
            .field("entries", &self.archive.files.len())
            .field("blocks", &self.archive.blocks.len())
            .finish_non_exhaustive()
    }
}

/// Open `path` with `key`, any readable 7z (a merge source may be one lokr did not write). Use
/// [`open_accepted`] before writing to an archive.
pub fn open(path: &Path, key: &ArchiveKey) -> Result<OpenArchive, EngineError> {
    open_with(path, key.password().clone())
}

/// [`open`] with a raw password; the empty password opens an archive that needs none (a merge
/// source whose header and blocks are plaintext).
pub(crate) fn open_with(path: &Path, password: Password) -> Result<OpenArchive, EngineError> {
    let file = File::open(path).map_err(|e| EngineError::io("cannot open archive", path, e))?;
    open_file_with(path, file, password)
}

/// [`open_with`] over a file the caller already opened from `path` (merge opens SRC without
/// following a symlink).
pub(crate) fn open_file_with(path: &Path, mut file: File, password: Password) -> Result<OpenArchive, EngineError> {
    log::debug!("open: {}", path.display());
    let stamp = ArchiveStamp::of(
        &file
            .metadata()
            .map_err(|e| EngineError::io("cannot stat archive", path, e))?,
    );
    let archive = Archive::read(&mut file, &password).map_err(|e| EngineError::from_read(path, e))?;
    log::debug!(
        "open: {} has {} entries in {} blocks",
        path.display(),
        archive.files.len(),
        archive.blocks.len()
    );
    Ok(OpenArchive {
        path: path.to_path_buf(),
        archive,
        file,
        password,
        stamp,
    })
}

/// Open `path` and apply the archive policy: lokr writes only to an archive whose header is
/// encrypted and whose every block is AES with `num_cycles_power >= 19`.
pub fn open_accepted(path: &Path, key: &ArchiveKey) -> Result<OpenArchive, EngineError> {
    let header_encrypted = header_is_encrypted(path)?;
    let opened = open(path, key)?;
    check_policy(&opened.archive, header_encrypted).map_err(|violation| EngineError::Policy {
        archive: path.to_path_buf(),
        violation,
    })?;
    Ok(opened)
}

/// Whether the header of the archive at `path` is encrypted: parsing it without a password must
/// stop at the AES coder. A plaintext header parses under any key, so this runs before any key
/// is tried.
pub fn header_is_encrypted(path: &Path) -> Result<bool, EngineError> {
    let mut file = File::open(path).map_err(|e| EngineError::io("cannot open archive", path, e))?;
    match Archive::read(&mut file, &Password::empty()) {
        Ok(_) => Ok(false),
        Err(sevenz_rust2::Error::PasswordRequired) => Ok(true),
        Err(source) => Err(EngineError::Unreadable {
            archive: path.to_path_buf(),
            source,
        }),
    }
}

/// The archive policy over a parsed header. Pure, so it is testable without crafting files.
pub fn check_policy(archive: &Archive, header_encrypted: bool) -> Result<(), PolicyViolation> {
    if !header_encrypted {
        return Err(PolicyViolation::HeaderNotEncrypted);
    }
    for (block, coders) in archive.blocks.iter().map(|b| &b.coders).enumerate() {
        let aes = aes_coder(coders).ok_or(PolicyViolation::BlockNotEncrypted { block })?;
        let num_cycles_power = aes.properties().first().map_or(0, |b0| b0 & 0x3F);
        // 0x3F is 7z's raw-key mode: no key derivation at all.
        if !(KDF_NUM_CYCLES_POWER..0x3F).contains(&num_cycles_power) {
            return Err(PolicyViolation::WeakKdf {
                block,
                num_cycles_power,
                minimum: KDF_NUM_CYCLES_POWER,
            });
        }
    }
    Ok(())
}

/// The AES coder of a block's coder chain, if it has one.
pub(crate) fn aes_coder(coders: &[Coder]) -> Option<&Coder> {
    coders
        .iter()
        .find(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
}

impl OpenArchive {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The `(device, inode)` of the opened file: two paths name the same archive when these match.
    pub(crate) fn file_id(&self) -> Result<(u64, u64), EngineError> {
        let meta = self
            .file
            .metadata()
            .map_err(|e| EngineError::io("cannot stat archive", self.path.clone(), e))?;
        Ok((meta.dev(), meta.ino()))
    }

    pub(crate) fn archive(&self) -> &Archive {
        &self.archive
    }

    /// The opened file's stamp, taken at open.
    pub(crate) fn stamp(&self) -> ArchiveStamp {
        self.stamp
    }

    /// The header, the file and the password at once, for a raw copy or a decode.
    pub(crate) fn parts_mut(&mut self) -> (&Archive, &mut File, &Password) {
        (&self.archive, &mut self.file, &self.password)
    }

    /// The header inventory, in header order.
    pub fn entries(&self) -> Vec<EntryInfo> {
        header_inventory(&self.archive)
    }

    /// SHA-256 of each named entry, streamed through the decoder. Only blocks holding a named
    /// entry with data are decoded; an empty file hashes without a decode; a directory or an
    /// unknown name gets no digest.
    pub fn hash_entries(&mut self, names: &BTreeSet<String>) -> Result<HashedEntries, EngineError> {
        log::debug!("hash_entries: {} names in {}", names.len(), self.path.display());
        let mut digests = BTreeMap::new();
        let mut blocks = BTreeSet::new();
        for (index, entry) in self.archive.files.iter().enumerate() {
            if !names.contains(entry.name()) {
                continue;
            }
            match (
                EntryKind::of(entry),
                self.archive.stream_map.file_block_index.get(index),
            ) {
                (EntryKind::EmptyFile, _) => {
                    digests.insert(entry.name().to_string(), Sha256Digest::empty());
                }
                (EntryKind::File, Some(Some(block))) => {
                    blocks.insert(*block);
                }
                _ => {}
            }
        }
        let mut decodes = BlockDecodes::default();
        for block in blocks {
            decodes.decode(
                &self.path,
                &self.archive,
                &mut self.file,
                &self.password,
                block,
                |entry, reader| {
                    if names.contains(entry.name()) {
                        digests.insert(entry.name().to_string(), Sha256Digest::of_reader(reader)?);
                    }
                    Ok(())
                },
            )?;
        }
        log::debug!(
            "hash_entries: {} digests, {} blocks decoded",
            digests.len(),
            decodes.count()
        );
        Ok(HashedEntries {
            digests,
            blocks_decoded: decodes.count(),
        })
    }

    /// SHA-256 of every packed stream of `block`, read raw: no decode, no key.
    pub(crate) fn packed_stream_digests(&mut self, block: usize) -> Result<Vec<Sha256Digest>, EngineError> {
        packed_stream_digests(&self.archive, &mut self.file, block)
            .map_err(|e| EngineError::io("cannot read packed streams of", self.path.clone(), e))
    }
}

/// Digests from [`OpenArchive::hash_entries`], plus how many blocks were decoded to get them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashedEntries {
    pub digests: BTreeMap<String, Sha256Digest>,
    pub blocks_decoded: usize,
}

pub(crate) fn header_inventory(archive: &Archive) -> Vec<EntryInfo> {
    archive
        .files
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let kind = EntryKind::of(entry);
            let block = archive.stream_map.file_block_index.get(index).copied().flatten();
            EntryInfo {
                name: entry.name().to_string(),
                kind,
                size: entry.size(),
                crc32: (kind == EntryKind::File && entry.has_crc).then_some(entry.crc as u32),
                block: if kind == EntryKind::File { block } else { None },
                anti: entry.is_anti_item(),
            }
        })
        .collect()
}

/// Each header entry's ordinal among the entries with data in its block, aligned with
/// [`header_inventory`]: `None` for an entry without data. A raw copy keeps a block's entries in
/// this order, so the inventory gate binds a raw-copied name to its source position with it.
pub(crate) fn block_ordinals(archive: &Archive) -> Vec<Option<usize>> {
    let mut next: BTreeMap<usize, usize> = BTreeMap::new();
    header_inventory(archive)
        .into_iter()
        .map(|entry| {
            entry.block.map(|block| {
                let slot = next.entry(block).or_insert(0);
                let ordinal = *slot;
                *slot += 1;
                ordinal
            })
        })
        .collect()
}

/// The one place a block is decoded; each call is counted.
#[derive(Debug, Default)]
pub(crate) struct BlockDecodes {
    count: usize,
}

impl BlockDecodes {
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    /// Decode `block`, calling `each` for every entry with data in it. Unread data is drained and
    /// CRC-checked by the decoder.
    pub(crate) fn decode<R: Read + Seek>(
        &mut self,
        archive_path: &Path,
        archive: &Archive,
        source: &mut R,
        password: &Password,
        block: usize,
        mut each: impl FnMut(&ArchiveEntry, &mut dyn Read) -> io::Result<()>,
    ) -> Result<(), EngineError> {
        self.count += 1;
        log::trace!("decode block {block}");
        BlockDecoder::new(1, block, archive, password, source)
            .for_each_entries(&mut |entry, reader| {
                if entry.has_stream() {
                    each(entry, reader)?;
                }
                Ok(true)
            })
            .map(|_| ())
            .map_err(|e| EngineError::from_read(archive_path, e))
    }
}

/// SHA-256 of each packed stream of `block`, in order.
pub(crate) fn packed_stream_digests<R: Read + Seek>(
    archive: &Archive,
    source: &mut R,
    block: usize,
) -> io::Result<Vec<Sha256Digest>> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("block {block}: {what}"));
    let firsts = archive.stream_map.block_first_pack_stream_index();
    let first = *firsts.get(block).ok_or_else(|| invalid("not in the stream map"))?;
    let end = firsts.get(block + 1).copied().unwrap_or(archive.pack_sizes().len());
    let mut digests = Vec::with_capacity(end.saturating_sub(first));
    for stream in first..end {
        let size = *archive
            .pack_sizes()
            .get(stream)
            .ok_or_else(|| invalid("pack size missing"))?;
        let offset = *archive
            .stream_map
            .pack_stream_offsets()
            .get(stream)
            .ok_or_else(|| invalid("pack offset missing"))?;
        let start = SIGNATURE_HEADER_SIZE
            .checked_add(archive.pack_pos())
            .and_then(|pos| pos.checked_add(offset))
            .ok_or_else(|| invalid("pack offset overflows"))?;
        source.seek(SeekFrom::Start(start))?;
        let mut take = (&mut *source).take(size);
        let digest = Sha256Digest::of_reader(&mut take)?;
        if take.limit() != 0 {
            return Err(invalid("packed stream is truncated"));
        }
        digests.push(digest);
    }
    Ok(digests)
}
