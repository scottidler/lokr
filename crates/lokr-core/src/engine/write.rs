//! The atomic write: temp file -> write -> fsync -> inventory gate -> rename -> fsync dir.
//!
//! Existing blocks are copied raw (their compressed, encrypted bytes are not decoded), except a
//! block holding an entry being removed or replaced: that block is decoded and its surviving
//! entries are re-encoded; a block whose every entry is removed is dropped without a decode.
//! Survivors and added files with data become one new solid block.
//! Empty files and directories belong to no block and are pushed on their own.
//! A rename map renames kept entries wherever they land (a raw-copied block's header names, a
//! re-encoded survivor, an entry without data) and never decodes a block on its own.
//!
//! Just before the rename, the archive path must still carry the stamp the write opened it with
//! (`stamp`); a new archive is published with `RENAME_NOREPLACE`. Either check failing is
//! [`EngineError::ArchiveChanged`] inside [`EngineError::NotPublished`].
//!
//! A failure before the rename leaves the original untouched, removes the temp file, and returns
//! [`EngineError::NotPublished`]. A failure after the rename (the directory fsync) returns
//! [`Publish::PublishedUncertain`]: callers keep every source.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufWriter, Cursor, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime, SourceReader};

use super::crypto::{ArchiveKey, WriteCrypto};
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::inventory::{self, ExpectedContent, ExpectedEntry, ExpectedInventory, InventoryMismatch};
use super::lock::{LockDir, with_archive_lock};
use super::source::{self, BlockDecodes, EntryInfo, EntryKind, OpenArchive};
use super::stamp::{self, ArchiveStamp};
use crate::digest::{DigestSlot, HashingReader, Sha256Digest};
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;
use crate::{names, regular_file};

/// Mode of a newly created archive. A rewrite keeps the original's mode.
const NEW_ARCHIVE_MODE: u32 = 0o600;

/// Where an added file's bytes come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntrySource {
    /// A file on disk, streamed and hashed while it feeds the encoder. Opened with `O_NOFOLLOW`:
    /// a symlink at the path is refused, never followed.
    Path(PathBuf),
    /// Bytes already in memory.
    Bytes(Vec<u8>),
    /// A file decoded from another archive into a private staging dir (a merge source entry). Read
    /// like [`EntrySource::Path`], but the entry keeps the times and attributes of the entry it
    /// was decoded from, not the staging file's.
    Staged { path: PathBuf, meta: EntryMeta },
}

/// The times and attributes of an entry of another archive, carried onto the entry written for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryMeta {
    created: Option<NtTime>,
    modified: Option<NtTime>,
    accessed: Option<NtTime>,
    windows_attributes: Option<u32>,
}

impl EntryMeta {
    pub(crate) fn of(entry: &ArchiveEntry) -> Self {
        Self {
            created: entry.has_creation_date.then_some(entry.creation_date),
            modified: entry.has_last_modified_date.then_some(entry.last_modified_date),
            accessed: entry.has_access_date.then_some(entry.access_date),
            windows_attributes: entry.has_windows_attributes.then_some(entry.windows_attributes),
        }
    }

    fn file_entry(&self, name: &str) -> ArchiveEntry {
        let mut entry = ArchiveEntry::new_file(name);
        if let Some(date) = self.created {
            entry.creation_date = date;
            entry.has_creation_date = true;
        }
        if let Some(date) = self.modified {
            entry.last_modified_date = date;
            entry.has_last_modified_date = true;
        }
        if let Some(date) = self.accessed {
            entry.access_date = date;
            entry.has_access_date = true;
        }
        if let Some(attributes) = self.windows_attributes {
            entry.windows_attributes = attributes;
            entry.has_windows_attributes = true;
        }
        entry
    }
}

/// An entry to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewEntry {
    File { name: String, source: EntrySource },
    Dir { name: String },
}

impl NewEntry {
    /// The same input under `name`.
    pub fn renamed(self, name: String) -> Self {
        match self {
            Self::File { source, .. } => Self::File { name, source },
            Self::Dir { .. } => Self::Dir { name },
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Dir { name } => name,
        }
    }
}

/// One write: entries to remove from the archive, kept entries to rename, then entries to add.
/// Replacing an entry is removing and adding the same name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteSpec {
    pub remove: BTreeSet<String>,
    /// Old name to new name, for entries the archive holds and keeps. The inventory gate expects
    /// each under its new name, at its source position.
    pub rename: BTreeMap<String, String>,
    pub add: Vec<NewEntry>,
}

impl WriteSpec {
    /// The name a kept entry `name` is written under.
    fn renamed<'a>(&'a self, name: &'a str) -> &'a str {
        self.rename.get(name).map_or(name, String::as_str)
    }
}

/// Whether the rename's durability is confirmed.
#[derive(Debug)]
pub enum Publish {
    Published,
    /// The archive was renamed into place, but the directory fsync failed: callers keep every
    /// source and report `archive written, durability not confirmed`.
    PublishedUncertain {
        error: io::Error,
    },
}

impl Publish {
    pub fn is_published(&self) -> bool {
        matches!(self, Self::Published)
    }
}

#[derive(Debug)]
pub struct WriteReport {
    pub publish: Publish,
    /// Each added entry's SHA-256 as archived (taken while it fed the encoder, and matched by
    /// the inventory gate); `None` for a directory.
    pub written: BTreeMap<String, Option<Sha256Digest>>,
    /// Existing blocks decoded to re-encode survivors of a remove or replace.
    pub source_blocks_decoded: usize,
    /// Existing blocks copied without a decode.
    pub raw_copied_blocks: usize,
    /// Existing blocks whose every entry was removed: neither decoded nor copied.
    pub dropped_blocks: usize,
    /// Blocks of the new archive decoded by the inventory gate.
    pub verify_blocks_decoded: usize,
}

/// Apply `spec` to the archive at `archive` (created when missing) under the archive's lock in
/// `locks`.
pub fn write(
    archive: &Path,
    key: &ArchiveKey,
    spec: WriteSpec,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<WriteReport, EngineError> {
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    with_archive_lock(locks, &archive, || {
        let existing = open_existing(&archive, key)?;
        write_locked(&archive, key, existing, spec, hooks)
    })
}

/// The accepted archive at `archive`, or `None` when it does not exist yet.
pub(crate) fn open_existing(archive: &Path, key: &ArchiveKey) -> Result<Option<OpenArchive>, EngineError> {
    match fs::symlink_metadata(archive) {
        Ok(_) => source::open_accepted(archive, key).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(EngineError::io("cannot stat archive", archive, e)),
    }
}

/// The write itself; the caller holds the archive lock and has opened `existing` under it.
pub(crate) fn write_locked(
    archive: &Path,
    key: &ArchiveKey,
    mut existing: Option<OpenArchive>,
    spec: WriteSpec,
    hooks: &WriteHooks,
) -> Result<WriteReport, EngineError> {
    log::debug!(
        "write: {} remove={} rename={} add={} existing={}",
        archive.display(),
        spec.remove.len(),
        spec.rename.len(),
        spec.add.len(),
        existing.is_some()
    );
    validate_spec(archive, existing.as_ref(), &spec)?;
    let opened = existing.as_ref().map(OpenArchive::stamp);
    let temp = names::temp_path(archive);
    let not_published = |cause: EngineError| EngineError::NotPublished {
        archive: archive.to_path_buf(),
        cause: Box::new(cause),
    };

    let built = build_verified(archive, &temp, key, existing.as_mut(), spec, hooks);
    let built = match built {
        Ok(built) => built,
        Err(cause) => {
            discard_temp(&temp);
            return Err(not_published(cause));
        }
    };
    let publish = publish_verified(archive, &temp, opened.as_ref(), hooks)?;
    log::debug!("write: {} done, {:?}", archive.display(), publish);
    Ok(WriteReport { publish, ..built })
}

/// Publish a temp archive that passed the inventory gate: the before-rename hook, the rename (over
/// `archive` only while it still carries `opened`; a new archive with `RENAME_NOREPLACE`), then
/// the directory fsync. A failure before the rename removes the temp and is
/// [`EngineError::NotPublished`]; a failure after it is [`Publish::PublishedUncertain`].
pub(super) fn publish_verified(
    archive: &Path,
    temp: &Path,
    opened: Option<&ArchiveStamp>,
    hooks: &WriteHooks,
) -> Result<Publish, EngineError> {
    let not_published = |cause: EngineError| EngineError::NotPublished {
        archive: archive.to_path_buf(),
        cause: Box::new(cause),
    };
    if let Err(e) = WriteHooks::run(&hooks.before_rename, temp) {
        discard_temp(temp);
        return Err(not_published(EngineError::io("before-rename hook failed for", temp, e)));
    }
    if let Err(cause) = publish(temp, archive, opened) {
        discard_temp(temp);
        return Err(not_published(cause));
    }
    Ok(
        match WriteHooks::run(&hooks.after_rename, archive).and_then(|()| sync_parent_dir(archive)) {
            Ok(()) => Publish::Published,
            Err(error) => {
                log::error!(
                    "write: {} renamed, durability not confirmed: {error}",
                    archive.display()
                );
                Publish::PublishedUncertain { error }
            }
        },
    )
}

/// Rename `temp` onto `archive`. Over an existing archive, only when the path still carries
/// `opened`, the stamp it was opened with; a new archive (`opened` is `None`) with
/// `RENAME_NOREPLACE`, so one created meanwhile is never replaced.
fn publish(temp: &Path, archive: &Path, opened: Option<&ArchiveStamp>) -> Result<(), EngineError> {
    match opened {
        Some(opened) => {
            stamp::ensure_unchanged(archive, opened)?;
            fs::rename(temp, archive).map_err(|e| EngineError::io("cannot rename temp archive onto", archive, e))
        }
        None => stamp::rename_noreplace(temp, archive).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => {
                log::warn!("write: {} was created by another writer meanwhile", archive.display());
                EngineError::ArchiveChanged {
                    archive: archive.to_path_buf(),
                }
            }
            _ => EngineError::io("cannot rename temp archive onto", archive, e),
        }),
    }
}

fn validate_spec(archive: &Path, existing: Option<&OpenArchive>, spec: &WriteSpec) -> Result<(), EngineError> {
    let problem = |problem: SpecProblem| EngineError::InvalidSpec {
        archive: archive.to_path_buf(),
        problem,
    };
    let present: BTreeSet<String> = existing
        .map(|open| open.entries().into_iter().map(|entry| entry.name).collect())
        .unwrap_or_default();
    if let Some(missing) = spec.remove.iter().find(|name| !present.contains(*name)) {
        return Err(problem(SpecProblem::RemoveMissing(missing.clone())));
    }
    for (old, new) in &spec.rename {
        if !present.contains(old) {
            return Err(problem(SpecProblem::RenameMissing(old.clone())));
        }
        if spec.remove.contains(old) {
            return Err(problem(SpecProblem::RenameRemoved(old.clone())));
        }
        validate_entry_name(new)?;
    }
    // The kept entries under the names they are written with: two landing on one name is refused.
    let mut kept = BTreeSet::new();
    for name in present.iter().filter(|name| !spec.remove.contains(*name)) {
        let renamed = spec.renamed(name);
        if !kept.insert(renamed) {
            return Err(problem(SpecProblem::NameExists(renamed.to_string())));
        }
    }
    let mut adding = BTreeSet::new();
    for entry in &spec.add {
        let name = entry.name();
        validate_entry_name(name)?;
        if !adding.insert(name) {
            return Err(problem(SpecProblem::DuplicateName(name.to_string())));
        }
        if kept.contains(name) {
            return Err(problem(SpecProblem::NameExists(name.to_string())));
        }
    }
    check_tree_extractable(existing, spec).map_err(problem)
}

/// Refuse a resulting tree where a file is the parent of another entry (file `a` beside `a/b`).
/// The inventory gate proves bytes, not that the tree can be extracted, so this is checked on the
/// whole tree every writer (add, checkout write-back, merge) would publish, implicit parents
/// included.
fn check_tree_extractable(existing: Option<&OpenArchive>, spec: &WriteSpec) -> Result<(), SpecProblem> {
    let kept = existing
        .map(|open| open.entries())
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| !spec.remove.contains(&entry.name))
        .map(|entry| (spec.renamed(&entry.name).to_string(), entry.kind != EntryKind::Dir));
    let added = spec
        .add
        .iter()
        .map(|entry| (entry.name().to_string(), matches!(entry, NewEntry::File { .. })));
    let tree: BTreeMap<String, bool> = kept.chain(added).collect();
    for name in tree.keys() {
        let mut parent = name.as_str();
        while let Some((up, _)) = parent.rsplit_once('/') {
            if tree.get(up) == Some(&true) {
                return Err(SpecProblem::FileIsParent {
                    file: up.to_string(),
                    entry: name.clone(),
                });
            }
            parent = up;
        }
    }
    Ok(())
}

/// An entry headed for the new solid block.
struct Pending {
    entry: ArchiveEntry,
    reader: Box<dyn Read>,
}

/// Write the temp archive, fsync it, and run the inventory gate on it.
///
/// The expected set is built from the source header and the spec, not from what is pushed, so an
/// entry the push steps drop is caught by the gate as missing. A kept entry is expected under its
/// new name; a raw-copied one also at its source position, read from the source header and not
/// from the rename closure.
fn build_verified(
    archive: &Path,
    temp: &Path,
    key: &ArchiveKey,
    mut existing: Option<&mut OpenArchive>,
    spec: WriteSpec,
    hooks: &WriteHooks,
) -> Result<WriteReport, EngineError> {
    let encode = |source: sevenz_rust2::Error| EngineError::Encode {
        archive: archive.to_path_buf(),
        source,
    };
    let mismatch = |mismatch| EngineError::Inventory {
        archive: temp.to_path_buf(),
        mismatch,
    };
    let expect = |expected: &mut ExpectedInventory, name: &str, kind, size, content| {
        expected
            .insert(name, ExpectedEntry { kind, size, content })
            .map_err(mismatch)
    };
    let mode = match existing {
        Some(_) => {
            fs::metadata(archive)
                .map_err(|e| EngineError::io("cannot stat archive", archive, e))?
                .permissions()
                .mode()
                & 0o7777
        }
        None => NEW_ARCHIVE_MODE,
    };
    let file = BufWriter::with_capacity(TEMP_WRITE_BUFFER, create_temp(temp, mode)?);
    let crypto = WriteCrypto::new(key);
    let mut writer = ArchiveWriter::new(file).map_err(encode)?;
    writer.set_content_methods(crypto.content_methods());

    let mut expected = ExpectedInventory::default();
    let mut source_decodes = BlockDecodes::default();
    let mut pending: Vec<Pending> = Vec::new();
    let mut no_data: Vec<ArchiveEntry> = Vec::new();
    let mut written = BTreeMap::new();
    let mut dropped_blocks = 0;
    // Survivors re-encoded into the new block: name, size, SHA-256 of the decoded bytes.
    let mut reencoded: Vec<(String, u64, Sha256Digest)> = Vec::new();

    if let Some(open) = existing.as_deref_mut() {
        let (source_archive, source_file, password) = open.parts_mut();
        let inventory = source::header_inventory(source_archive);
        let ordinals = source::block_ordinals(source_archive);
        let plan = BlockPlan::of(&inventory, &spec.remove);
        dropped_blocks = plan.dropped.len();
        let decoded_blocks = plan.decoded;
        let mut raw_block_of = BTreeMap::new();
        for block in (0..source_archive.blocks.len()).filter(|b| !plan.touched.contains(b)) {
            raw_block_of.insert(block, expected.push_raw_block(block));
        }
        for (entry, ordinal) in inventory.iter().zip(&ordinals) {
            if spec.remove.contains(&entry.name) {
                continue;
            }
            let name = spec.renamed(&entry.name);
            match (entry.block, ordinal) {
                (Some(block), Some(ordinal)) => {
                    if let Some(new_block) = raw_block_of.get(&block) {
                        let crc32 = entry
                            .crc32
                            .ok_or_else(|| mismatch(InventoryMismatch::MissingCrc32(entry.name.clone())))?;
                        let content = ExpectedContent::Raw {
                            crc32,
                            block: *new_block,
                            ordinal: *ordinal,
                        };
                        expect(&mut expected, name, EntryKind::File, entry.size, content)?;
                    }
                }
                _ => expect(&mut expected, name, entry.kind, 0, ExpectedContent::NoData)?,
            }
        }

        let mut survivors: BTreeMap<String, (ArchiveEntry, Vec<u8>)> = BTreeMap::new();
        for block in 0..source_archive.blocks.len() {
            if plan.dropped.contains(&block) {
                log::debug!("write: block {block} has no survivors, dropped without a decode");
                continue;
            }
            if !decoded_blocks.contains(&block) {
                writer
                    .push_raw_block(source_archive, block, source_file, |entry| {
                        hooks.raw_name(spec.renamed(entry.name()))
                    })
                    .map_err(encode)?;
                continue;
            }
            source_decodes.decode(
                archive,
                source_archive,
                source_file,
                password,
                block,
                |entry, reader| {
                    if !spec.remove.contains(entry.name()) {
                        let mut bytes = Vec::with_capacity(entry.size() as usize);
                        reader.read_to_end(&mut bytes)?;
                        survivors.insert(entry.name().to_string(), (entry.clone(), bytes));
                    }
                    Ok(())
                },
            )?;
        }
        // Survivors are expected by the source header, and must have come out of their decode.
        for entry in &inventory {
            let in_decoded_block = entry.block.is_some_and(|block| decoded_blocks.contains(&block));
            if !in_decoded_block || spec.remove.contains(&entry.name) {
                continue;
            }
            let (mut archive_entry, bytes) = survivors
                .remove(&entry.name)
                .ok_or_else(|| mismatch(InventoryMismatch::NotDecoded(entry.name.clone())))?;
            let name = spec.renamed(&entry.name);
            reencoded.push((name.to_string(), bytes.len() as u64, Sha256Digest::of(&bytes)));
            archive_entry.name = name.to_string();
            pending.push(Pending {
                entry: archive_entry,
                reader: Box::new(Cursor::new(bytes)),
            });
        }
        for entry in &source_archive.files {
            if !entry.has_stream() && !spec.remove.contains(entry.name()) {
                no_data.push(ArchiveEntry {
                    name: spec.renamed(entry.name()).to_string(),
                    ..entry.clone()
                });
            }
        }
    }
    log::debug!(
        "write: {} raw-copied blocks, {} source blocks decoded, {} dropped",
        expected.raw_block_count(),
        source_decodes.count(),
        dropped_blocks
    );

    // Added files are hashed while they feed the encoder; the slot stays empty for one that was
    // never fed, which fails the write.
    let mut added_slots: Vec<(String, DigestSlot)> = Vec::new();
    for new in spec.add {
        match new {
            NewEntry::Dir { name } => {
                expect(&mut expected, &name, EntryKind::Dir, 0, ExpectedContent::NoData)?;
                written.insert(name.clone(), None);
                no_data.push(ArchiveEntry::new_directory(&name));
            }
            NewEntry::File { name, source } => match open_source(&name, source)? {
                Opened::Empty(entry) => {
                    expect(&mut expected, &name, EntryKind::EmptyFile, 0, ExpectedContent::NoData)?;
                    written.insert(name, Some(Sha256Digest::empty()));
                    no_data.push(entry);
                }
                Opened::Data(entry, reader) => {
                    let (hashing, slot) = HashingReader::new(reader);
                    added_slots.push((name, slot));
                    pending.push(Pending {
                        entry,
                        reader: Box::new(hashing),
                    });
                }
            },
        }
    }

    if !pending.is_empty() {
        writer.set_content_methods(crypto.content_methods());
        let (entries, readers): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .map(|Pending { entry, reader }| (entry, SourceReader::new(reader)))
            .unzip();
        writer.push_archive_entries(entries, readers).map_err(encode)?;
        let block = expected.push_new_block();
        for (name, size, sha256) in reencoded {
            expect(
                &mut expected,
                &name,
                EntryKind::File,
                size,
                ExpectedContent::Encoded { sha256, block },
            )?;
        }
        for (name, slot) in added_slots {
            let hashed = slot
                .get()
                .ok_or_else(|| mismatch(InventoryMismatch::NotEncoded(name.clone())))?;
            let content = ExpectedContent::Encoded {
                sha256: hashed.sha256,
                block,
            };
            expect(&mut expected, &name, EntryKind::File, hashed.size, content)?;
            written.insert(name, Some(hashed.sha256));
        }
    }

    for entry in no_data {
        writer.push_archive_entry::<&[u8]>(entry, None).map_err(encode)?;
    }

    // A fresh IV for the header, which is encrypted because the content methods hold AES.
    writer.set_content_methods(crypto.content_methods());
    let file = writer
        .finish()
        .map_err(|e| EngineError::io("cannot finish temp archive", temp, e))?
        .into_inner()
        .map_err(|e| EngineError::io("cannot flush temp archive", temp, e.into_error()))?;
    file.sync_all()
        .map_err(|e| EngineError::io("cannot fsync temp archive", temp, e))?;
    drop(file);

    WriteHooks::run(&hooks.after_temp_written, temp)
        .map_err(|e| EngineError::io("after-write hook failed for", temp, e))?;
    let verify_blocks_decoded = inventory::verify(temp, key, &expected, existing)?;

    Ok(WriteReport {
        publish: Publish::Published,
        written,
        source_blocks_decoded: source_decodes.count(),
        raw_copied_blocks: expected.raw_block_count(),
        dropped_blocks,
        verify_blocks_decoded,
    })
}

/// What a write does with each existing block. A block holding no removed entry is raw-copied. A
/// block holding a removed entry beside a survivor is decoded and its survivors re-encoded. A
/// block whose every entry is removed is dropped: neither decoded nor copied, and the blocks
/// after it move down one index.
#[derive(Debug, Default, PartialEq, Eq)]
struct BlockPlan {
    /// Blocks holding at least one removed entry: every block not raw-copied.
    touched: BTreeSet<usize>,
    /// Touched blocks with a survivor.
    decoded: BTreeSet<usize>,
    /// Touched blocks without a survivor.
    dropped: BTreeSet<usize>,
}

impl BlockPlan {
    fn of(inventory: &[EntryInfo], remove: &BTreeSet<String>) -> Self {
        let mut touched = BTreeSet::new();
        let mut with_survivor = BTreeSet::new();
        for entry in inventory {
            let Some(block) = entry.block else { continue };
            if remove.contains(&entry.name) {
                touched.insert(block);
            } else {
                with_survivor.insert(block);
            }
        }
        let (decoded, dropped) = touched.iter().partition(|block| with_survivor.contains(*block));
        Self {
            touched,
            decoded,
            dropped,
        }
    }
}

enum Opened {
    Empty(ArchiveEntry),
    Data(ArchiveEntry, Box<dyn Read>),
}

/// Open an added file's source. Emptiness is decided by reading, not by a stat that could race:
/// a source that yields no bytes is an empty-file entry with no stream.
fn open_source(name: &str, source: EntrySource) -> Result<Opened, EngineError> {
    match source {
        EntrySource::Bytes(bytes) => {
            if bytes.is_empty() {
                return Ok(Opened::Empty(empty_file_entry(ArchiveEntry::new_file(name))));
            }
            Ok(Opened::Data(ArchiveEntry::new_file(name), Box::new(Cursor::new(bytes))))
        }
        EntrySource::Path(path) => open_file(&path, |metadata| file_entry(name, metadata)),
        EntrySource::Staged { path, meta } => open_file(&path, |_| meta.file_entry(name)),
    }
}

/// Open a file source with `O_NOFOLLOW`; `entry_for` builds its entry from the open file's
/// metadata.
fn open_file(path: &Path, entry_for: impl FnOnce(&Metadata) -> ArchiveEntry) -> Result<Opened, EngineError> {
    let mut file = regular_file::open(path).map_err(|e| EngineError::io("cannot open source", path, e))?;
    let metadata = file
        .metadata()
        .map_err(|e| EngineError::io("cannot stat source", path, e))?;
    let prefix = read_prefix(&mut file).map_err(|e| EngineError::io("cannot read source", path, e))?;
    let mut entry = entry_for(&metadata);
    if prefix.is_empty() {
        return Ok(Opened::Empty(empty_file_entry(entry)));
    }
    entry.has_stream = true;
    Ok(Opened::Data(entry, Box::new(Cursor::new(prefix).chain(file))))
}

/// Size of the first read of a source, which decides emptiness.
const SOURCE_PREFIX_BYTES: usize = 64 * 1024;

/// The first read of up to [`SOURCE_PREFIX_BYTES`], in a buffer shrunk to the bytes read. A batch
/// holds every source's prefix until the encode, so a full-capacity buffer per small file would
/// cost 64 KiB each.
fn read_prefix(file: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut prefix = vec![0u8; SOURCE_PREFIX_BYTES];
    let n = loop {
        match file.read(&mut prefix) {
            Ok(n) => break n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    };
    prefix.truncate(n);
    prefix.shrink_to_fit();
    Ok(prefix)
}

/// A file entry with the times and Unix mode of the opened source, taken from the open file
/// (`fstat`), never from a second lookup of the path, which could name a different file. The
/// attribute layout is sevenz's `ArchiveEntry::from_path`: st_mode in the high 16 bits, flagged by
/// 0x8000, next to the DOS archive bit, plus the DOS read-only bit for a mode without write bits.
fn file_entry(name: &str, metadata: &Metadata) -> ArchiveEntry {
    let mut entry = ArchiveEntry::new_file(name);
    if let Some(date) = metadata.modified().ok().and_then(|t| NtTime::try_from(t).ok()) {
        entry.last_modified_date = date;
        entry.has_last_modified_date = u64::from(date) > 0;
    }
    if let Some(date) = metadata.created().ok().and_then(|t| NtTime::try_from(t).ok()) {
        entry.creation_date = date;
        entry.has_creation_date = u64::from(date) > 0;
    }
    if let Some(date) = metadata.accessed().ok().and_then(|t| NtTime::try_from(t).ok()) {
        entry.access_date = date;
        entry.has_access_date = u64::from(date) > 0;
    }
    let mode = metadata.permissions().mode();
    let mut attributes = 0x20;
    if mode & 0o222 == 0 {
        attributes |= 0x1;
    }
    entry.has_windows_attributes = true;
    entry.windows_attributes = attributes | 0x8000 | ((mode & 0xFFFF) << 16);
    entry
}

fn empty_file_entry(mut entry: ArchiveEntry) -> ArchiveEntry {
    entry.has_stream = false;
    entry.is_directory = false;
    entry
}

/// The temp archive is written through this buffer. The encoder writes in pieces of about 125
/// bytes; unbuffered, each piece is a syscall and an inotify modify event. A watch whose archive
/// sits in its own watched dir queued every one of those events while its thread ran the add:
/// 538,266 events and about 290 MiB of daemon memory for one 64 MiB batch (the stress suite).
pub(super) const TEMP_WRITE_BUFFER: usize = 1024 * 1024;

/// Create the temp archive exclusively. A leftover temp of this pid is stale (the caller holds the
/// archive lock), so it is removed first.
pub(super) fn create_temp(temp: &Path, mode: u32) -> Result<File, EngineError> {
    match fs::remove_file(temp) {
        Ok(()) => log::warn!("write: removed stale temp archive {}", temp.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(EngineError::io("cannot remove stale temp archive", temp, e)),
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(temp)
        .map_err(|e| EngineError::io("cannot create temp archive", temp, e))?;
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|e| EngineError::io("cannot set mode of temp archive", temp, e))?;
    Ok(file)
}

pub(super) fn discard_temp(temp: &Path) {
    match fs::remove_file(temp) {
        Ok(()) => log::debug!("write: removed temp archive {}", temp.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("write: cannot remove temp archive {}: {e}", temp.display()),
    }
}

fn sync_parent_dir(archive: &Path) -> io::Result<()> {
    let parent = archive.parent().unwrap_or(Path::new("/"));
    File::open(parent)?.sync_all()
}

/// The durability check of a write that found nothing to write (every input already held). An
/// earlier write may have renamed this archive into place and then failed its directory fsync
/// (`PublishedUncertain`); a caller that deletes sources on the strength of the archive needs the
/// archive and its directory fsynced first. Then the archive must still be the one `existing`
/// opened: otherwise [`EngineError::ArchiveChanged`], and the caller deletes nothing. `Ok(None)`
/// when both fsyncs succeed; `Ok(Some(PublishedUncertain))` when one fails, and callers keep every
/// source.
pub(crate) fn confirm_unchanged(
    archive: &Path,
    existing: Option<&OpenArchive>,
    hooks: &WriteHooks,
) -> Result<Option<Publish>, EngineError> {
    let synced = WriteHooks::run(&hooks.before_unchanged_sync, archive)
        .and_then(|()| File::open(archive)?.sync_all())
        .and_then(|()| sync_parent_dir(archive));
    if let Some(open) = existing {
        stamp::ensure_unchanged(archive, &open.stamp())?;
    }
    match synced {
        Ok(()) => {
            log::debug!("write: {} unchanged, archive and directory fsynced", archive.display());
            Ok(None)
        }
        Err(e) => {
            log::error!("write: {} unchanged, durability not confirmed: {e}", archive.display());
            Ok(Some(Publish::PublishedUncertain {
                error: io::Error::new(e.kind(), format!("cannot fsync the unchanged archive: {e}")),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn read_prefix_shrinks_the_buffer_to_the_bytes_read() {
        let prefix = read_prefix(&mut Cursor::new(b"ten bytes!".to_vec())).unwrap();
        assert_eq!(prefix, b"ten bytes!");
        assert!(
            prefix.capacity() < SOURCE_PREFIX_BYTES,
            "a 10-byte source keeps a {}-byte buffer",
            prefix.capacity()
        );
    }

    #[test]
    fn read_prefix_stops_at_the_prefix_size_and_reads_empty_as_empty() {
        let big = vec![7u8; SOURCE_PREFIX_BYTES + 5];
        assert_eq!(read_prefix(&mut Cursor::new(big)).unwrap().len(), SOURCE_PREFIX_BYTES);
        assert!(read_prefix(&mut io::empty()).unwrap().is_empty());
    }

    #[test]
    fn block_plan_sorts_blocks_into_raw_decoded_and_dropped() {
        let entry = |name: &str, block: Option<usize>| EntryInfo {
            name: name.to_string(),
            kind: if block.is_some() {
                EntryKind::File
            } else {
                EntryKind::EmptyFile
            },
            size: 1,
            crc32: None,
            block,
            anti: false,
        };
        let inventory = [
            entry("drop1", Some(0)),
            entry("drop2", Some(0)),
            entry("raw", Some(1)),
            entry("gone", Some(2)),
            entry("kept", Some(2)),
            entry("empty", None),
        ];
        let plan = BlockPlan::of(
            &inventory,
            &["drop1", "drop2", "gone", "empty"].map(String::from).into(),
        );
        assert_eq!(plan.touched, [0, 2].into());
        assert_eq!(plan.decoded, [2].into());
        assert_eq!(plan.dropped, [0].into());
    }
}
