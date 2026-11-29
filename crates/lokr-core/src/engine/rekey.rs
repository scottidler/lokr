//! `rekey`: re-encrypt an archive under a new password (`lokr passwd`), under the archive lock.
//!
//! - The archive is opened with the old key and must pass the same checks as `rm` (it exists, the
//!   policy accepts it, no duplicate or invalid name). Then the caller's guard runs, still under
//!   the lock (the daemon refuses a live checkout there).
//! - Every block is decoded once, each file staged on tmpfs under `staging_root` and hashed while
//!   it is decoded, never held whole in memory. The staging filesystem must have room for the
//!   archive's unpacked size first (`statvfs`), or nothing is staged.
//! - The new archive keeps the source's block boundaries: one block per source block, its entries
//!   in source order, each read back from its staging file. Empty files and directories are kept
//!   as they were.
//! - The inventory gate runs before the publish, against the SHA-256 taken while decoding, so a
//!   staging file that changed between decode and encode fails the rekey and the old archive
//!   stays. The publish checks the archive's stamp, as every write does.
//! - The caller's `published` step runs after the publish, still under the lock (the daemon
//!   replaces this archive's cached key there).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};

use super::crypto::{ArchiveKey, WriteCrypto};
use super::error::EngineError;
use super::hooks::{RekeyHooks, WriteHooks};
use super::inventory::{self, ExpectedContent, ExpectedEntry, ExpectedInventory, InventoryMismatch};
use super::lock::{LockDir, with_archive_lock};
use super::remove::open_for_selection;
use super::source::{self, EntryKind, OpenArchive};
use super::staging::{StagedFile, StagingDir, free_bytes, stage_source};
use super::write::{Publish, TEMP_WRITE_BUFFER, create_temp, discard_temp, publish_verified};
use crate::identity::archive_identity;
use crate::{names, regular_file};

/// The archive's current key and the key it is re-encrypted under.
#[derive(Debug, Clone, Copy)]
pub struct RekeyKeys<'a> {
    pub old: &'a ArchiveKey,
    pub new: &'a ArchiveKey,
}

#[derive(Debug)]
pub struct RekeyReport {
    /// `PublishedUncertain` when the archive was renamed into place but its directory fsync failed.
    pub publish: Publish,
    /// Entries with data, each decoded, staged and re-encoded.
    pub files: usize,
    /// Source blocks decoded; the new archive has one block for each.
    pub blocks: usize,
    /// Plaintext bytes staged.
    pub staged_bytes: u64,
    /// Blocks of the new archive decoded by the inventory gate.
    pub verify_blocks_decoded: usize,
}

/// Re-encrypt the archive at `archive` from `keys.old` to `keys.new`, staging plaintext only under
/// `staging_root`, an existing private directory. Under the archive lock in `locks`: the open,
/// then `guard`, then the free-space check, the staging, the encode, the gate and the publish,
/// then `published`. An error from `guard` is returned as is and nothing is staged or written.
pub fn rekey<E>(
    archive: &Path,
    keys: RekeyKeys<'_>,
    staging_root: &Path,
    locks: &LockDir,
    hooks: &RekeyHooks,
    guard: impl FnOnce() -> Result<(), E>,
    published: impl FnOnce(&Publish) -> Result<(), E>,
) -> Result<RekeyReport, E>
where
    E: From<EngineError>,
{
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    log::debug!("rekey: {}", archive.display());
    let outcome = with_archive_lock(locks, &archive, || {
        Ok(rekey_locked(&archive, keys, staging_root, hooks, guard, published))
    })?;
    let report = outcome?;
    log::debug!(
        "rekey: {} done, {} files in {} blocks, {} bytes staged, {:?}",
        archive.display(),
        report.files,
        report.blocks,
        report.staged_bytes,
        report.publish
    );
    Ok(report)
}

/// The locked body. Its error is the caller's `E`, so a guard refusal and an engine failure come
/// back through one channel.
fn rekey_locked<E>(
    archive: &Path,
    keys: RekeyKeys<'_>,
    staging_root: &Path,
    hooks: &RekeyHooks,
    guard: impl FnOnce() -> Result<(), E>,
    published: impl FnOnce(&Publish) -> Result<(), E>,
) -> Result<RekeyReport, E>
where
    E: From<EngineError>,
{
    let mut open = open_for_selection(archive, keys.old)?;
    guard()?;
    let entries = open.entries();
    let needed: u64 = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .map(|entry| entry.size)
        .sum();
    let free = match &hooks.free_space {
        Some(measure) => measure(staging_root),
        None => free_bytes(staging_root),
    }
    .map_err(|e| EngineError::io("cannot read the free space of", staging_root, e))?;
    log::debug!(
        "rekey: {} needs {needed} bytes of staging, {} has {free} free",
        archive.display(),
        staging_root.display()
    );
    if free < needed {
        return Err(EngineError::NoSpace {
            archive: archive.to_path_buf(),
            dir: staging_root.to_path_buf(),
            free,
            needed,
        }
        .into());
    }

    let staging = StagingDir::create(staging_root)?;
    let (staged, blocks) = stage_source(&mut open, &entries, staging.path())?;
    WriteHooks::run(&hooks.after_staged, staging.path())
        .map_err(|e| EngineError::io("after-staged hook failed for", staging.path(), e))?;

    let temp = names::temp_path(archive);
    let built = build_rekeyed(archive, &temp, keys.new, &open, &staged, &hooks.write);
    let (files, verify_blocks_decoded) = match built {
        Ok(built) => built,
        Err(cause) => {
            discard_temp(&temp);
            return Err(EngineError::NotPublished {
                archive: archive.to_path_buf(),
                cause: Box::new(cause),
            }
            .into());
        }
    };
    let publish = publish_verified(archive, &temp, Some(&open.stamp()), &hooks.write)?;
    drop(staging);
    published(&publish)?;
    Ok(RekeyReport {
        publish,
        files,
        blocks,
        staged_bytes: needed,
        verify_blocks_decoded,
    })
}

/// Write the temp archive under `key`, one block per source block, fsync it, and run the inventory
/// gate on it. Returns the entries with data written and the blocks the gate decoded.
fn build_rekeyed(
    archive: &Path,
    temp: &Path,
    key: &ArchiveKey,
    open: &OpenArchive,
    staged: &BTreeMap<String, StagedFile>,
    hooks: &WriteHooks,
) -> Result<(usize, usize), EngineError> {
    let encode = |source: sevenz_rust2::Error| EngineError::Encode {
        archive: archive.to_path_buf(),
        source,
    };
    let mismatch = |mismatch| EngineError::Inventory {
        archive: temp.to_path_buf(),
        mismatch,
    };
    let mode = fs::metadata(archive)
        .map_err(|e| EngineError::io("cannot stat archive", archive, e))?
        .permissions()
        .mode()
        & 0o7777;
    let file = BufWriter::with_capacity(TEMP_WRITE_BUFFER, create_temp(temp, mode)?);
    let crypto = WriteCrypto::new(key);
    let mut writer = ArchiveWriter::new(file).map_err(encode)?;
    writer.set_content_methods(crypto.content_methods());

    let source_archive = open.archive();
    let inventory = source::header_inventory(source_archive);
    let mut expected = ExpectedInventory::default();
    let mut files = 0;
    for block in 0..source_archive.blocks.len() {
        let mut entries: Vec<ArchiveEntry> = Vec::new();
        let mut readers = Vec::new();
        let mut members = Vec::new();
        for (entry, info) in source_archive.files.iter().zip(&inventory) {
            if info.block != Some(block) {
                continue;
            }
            let file = staged
                .get(&info.name)
                .ok_or_else(|| mismatch(InventoryMismatch::NotDecoded(info.name.clone())))?;
            entries.push(entry.clone());
            readers.push(SourceReader::new(StagedReader::new(file.path.clone())));
            members.push((info.name.as_str(), info.size, file.sha256));
        }
        if entries.is_empty() {
            log::warn!("rekey: block {block} of {} holds no entry", archive.display());
            continue;
        }
        writer.set_content_methods(crypto.content_methods());
        writer.push_archive_entries(entries, readers).map_err(encode)?;
        let new_block = expected.push_new_block();
        log::trace!(
            "rekey: source block {block} -> block {new_block}, {} entries",
            members.len()
        );
        for (name, size, sha256) in members {
            let content = ExpectedContent::Encoded {
                sha256,
                block: new_block,
            };
            expected
                .insert(
                    name,
                    ExpectedEntry {
                        kind: EntryKind::File,
                        size,
                        content,
                    },
                )
                .map_err(mismatch)?;
            files += 1;
        }
    }
    for (entry, info) in source_archive.files.iter().zip(&inventory) {
        if info.block.is_some() {
            continue;
        }
        writer
            .push_archive_entry::<&[u8]>(entry.clone(), None)
            .map_err(encode)?;
        let no_data = ExpectedEntry {
            kind: info.kind,
            size: 0,
            content: ExpectedContent::NoData,
        };
        expected.insert(&info.name, no_data).map_err(mismatch)?;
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
    let verify_blocks_decoded = inventory::verify(temp, key, &expected, None)?;
    Ok((files, verify_blocks_decoded))
}

/// A staging file read back for the encoder, opened (without following a symlink) on its first
/// read and closed at its end: a block of thousands of files holds one open file at a time.
struct StagedReader {
    path: PathBuf,
    file: Option<File>,
    done: bool,
}

impl StagedReader {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            done: false,
        }
    }
}

impl Read for StagedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(regular_file::open(&self.path)?),
        };
        let n = file.read(buf)?;
        if n == 0 && !buf.is_empty() {
            self.file = None;
            self.done = true;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests;
