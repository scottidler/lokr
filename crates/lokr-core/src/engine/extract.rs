//! `extract`: decode every entry of an accepted archive into a fresh destination directory, and
//! return the SHA-256 of each file as written. Files are created `0600` with `O_EXCL`, directories
//! `0700`. Every entry name is validated before the first byte is written, so a `..` or absolute
//! name can never land outside the destination. On an error the caller removes the destination:
//! this function does not, because it did not create it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use super::crypto::ArchiveKey;
use super::error::EngineError;
use super::hooks::ExtractHooks;
use super::source::{BlockDecodes, EntryKind, open_accepted};
use super::stamp::ArchiveStamp;
use crate::digest::{HashingReader, Sha256Digest};
use crate::entry::validate_entry_name;

const FILE_MODE: u32 = 0o600;
const DIR_MODE: u32 = 0o700;

/// What [`extract`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// Every file (empty files included) by entry name, with the SHA-256 of the bytes written.
    pub files: BTreeMap<String, Sha256Digest>,
    /// Directory entries created.
    pub dirs: usize,
    /// The archive's stamp when it was opened for this extract.
    pub stamp: ArchiveStamp,
}

/// Extract the archive at `archive` into `dest`, an existing, empty directory.
pub fn extract(archive: &Path, key: &ArchiveKey, dest: &Path, hooks: &ExtractHooks) -> Result<Extracted, EngineError> {
    log::debug!("extract: {} into {}", archive.display(), dest.display());
    let mut open = open_accepted(archive, key)?;
    let stamp = open.stamp();
    let entries = open.entries();
    let mut seen = BTreeSet::new();
    for entry in &entries {
        validate_entry_name(&entry.name)?;
        if !seen.insert(entry.name.as_str()) {
            return Err(EngineError::DuplicateEntry {
                archive: archive.to_path_buf(),
                name: entry.name.clone(),
            });
        }
    }

    let mut files = BTreeMap::new();
    let mut dirs = 0;
    for entry in &entries {
        let target = dest.join(&entry.name);
        match entry.kind {
            EntryKind::Dir => {
                make_dirs(&target)?;
                dirs += 1;
            }
            EntryKind::EmptyFile => {
                create_file(dest, &entry.name)?;
                run_hook(hooks, &target)?;
                files.insert(entry.name.clone(), Sha256Digest::empty());
            }
            EntryKind::File => {}
        }
    }

    let blocks: BTreeSet<usize> = entries.iter().filter_map(|entry| entry.block).collect();
    let mut decodes = BlockDecodes::default();
    let (source_archive, source_file, password) = open.parts_mut();
    // The decoder's callback can only fail with an io::Error; the first real cause is kept here.
    let mut failure: Option<EngineError> = None;
    for block in blocks {
        let decoded = decodes.decode(
            archive,
            source_archive,
            source_file,
            password,
            block,
            |entry, reader| {
                let written = create_file(dest, entry.name()).and_then(|mut file| {
                    let (mut hashing, slot) = HashingReader::new(reader);
                    io::copy(&mut hashing, &mut file)
                        .map_err(|e| EngineError::io("cannot write", dest.join(entry.name()), e))?;
                    let hashed = slot.get().ok_or_else(|| {
                        EngineError::io(
                            "short read of",
                            dest.join(entry.name()),
                            io::ErrorKind::UnexpectedEof.into(),
                        )
                    })?;
                    run_hook(hooks, &dest.join(entry.name()))?;
                    Ok(hashed.sha256)
                });
                match written {
                    Ok(sha256) => {
                        files.insert(entry.name().to_string(), sha256);
                        Ok(())
                    }
                    Err(e) => {
                        let message = e.to_string();
                        failure.get_or_insert(e);
                        Err(io::Error::other(message))
                    }
                }
            },
        );
        if let Err(e) = decoded {
            return Err(failure.take().unwrap_or(e));
        }
    }
    let expected_files = entries.iter().filter(|entry| entry.kind != EntryKind::Dir).count();
    if files.len() != expected_files {
        return Err(EngineError::io(
            "not every file entry was decoded from",
            archive,
            io::ErrorKind::UnexpectedEof.into(),
        ));
    }
    log::debug!(
        "extract: {} files, {} dirs, {} blocks decoded",
        files.len(),
        dirs,
        decodes.count()
    );
    Ok(Extracted { files, dirs, stamp })
}

fn make_dirs(path: &Path) -> Result<(), EngineError> {
    DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(path)
        .map_err(|e| EngineError::io("cannot create directory", path, e))
}

/// Create `dest/name` exclusively, making its parent directories first.
fn create_file(dest: &Path, name: &str) -> Result<File, EngineError> {
    let path = dest.join(name);
    if let Some(parent) = path.parent() {
        make_dirs(parent)?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| EngineError::io("cannot create", &path, e))
}

fn run_hook(hooks: &ExtractHooks, path: &Path) -> Result<(), EngineError> {
    match &hooks.after_entry {
        Some(hook) => hook(path).map_err(|e| EngineError::io("cannot extract", path, e)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use crate::engine::LockDir;
    use std::path::PathBuf;

    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    use super::*;
    use crate::engine::crypto::WriteCrypto;
    use crate::engine::{ClashRule, EntrySource, NewEntry, WriteHooks, add};

    const PW: &str = "extract-test-password";

    fn key() -> ArchiveKey {
        ArchiveKey::new(PW).unwrap()
    }

    fn file(name: &str, bytes: &[u8]) -> NewEntry {
        NewEntry::File {
            name: name.to_string(),
            source: EntrySource::Bytes(bytes.to_vec()),
        }
    }

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        fs::create_dir(real.join("out")).unwrap();
        (dir, real)
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn extract_writes_every_entry_with_its_digest() {
        let (dir, real) = scratch();
        let archive = real.join("box.7z");
        add(
            &archive,
            &key(),
            vec![file("a.txt", b"alpha"), file("d/b.txt", b"bravo"), file("d/empty", b"")],
            ClashRule::Replace,
            &LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
        add(
            &archive,
            &key(),
            vec![NewEntry::Dir { name: "hollow".into() }, file("c.txt", b"charlie")],
            ClashRule::Replace,
            &LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
        let out = real.join("out");

        let extracted = extract(&archive, &key(), &out, &ExtractHooks::none()).unwrap();

        let expected: BTreeMap<String, Sha256Digest> = [
            ("a.txt", &b"alpha"[..]),
            ("c.txt", b"charlie"),
            ("d/b.txt", b"bravo"),
            ("d/empty", b""),
        ]
        .into_iter()
        .map(|(name, bytes)| (name.to_string(), Sha256Digest::of(bytes)))
        .collect();
        assert_eq!(extracted.files, expected);
        assert_eq!(extracted.dirs, 1);
        assert_eq!(
            extracted.stamp,
            ArchiveStamp::of(&fs::metadata(&archive).unwrap()),
            "the stamp of the archive extracted"
        );
        assert_eq!(fs::read(out.join("d/b.txt")).unwrap(), b"bravo");
        assert_eq!(fs::read(out.join("d/empty")).unwrap(), b"");
        assert!(out.join("hollow").is_dir());
        assert_eq!(mode(&out.join("a.txt")), 0o600);
        assert_eq!(mode(&out.join("d")), 0o700);
        drop(dir);
    }

    #[test]
    fn extract_refuses_a_dotdot_name_before_writing_anything() {
        let (dir, real) = scratch();
        let archive = real.join("evil.7z");
        let crypto = WriteCrypto::new(&key());
        let mut writer = ArchiveWriter::create(&archive).unwrap();
        writer.set_content_methods(crypto.content_methods());
        writer
            .push_archive_entries(
                vec![
                    ArchiveEntry::new_file("fine.txt"),
                    ArchiveEntry::new_file("../escaped.txt"),
                ],
                vec![
                    sevenz_rust2::SourceReader::new(&b"fine"[..]),
                    sevenz_rust2::SourceReader::new(&b"evil"[..]),
                ],
            )
            .unwrap();
        writer.set_content_methods(crypto.content_methods());
        writer.finish().unwrap();
        let out = real.join("out");

        let err = extract(&archive, &key(), &out, &ExtractHooks::none()).unwrap_err();
        assert!(matches!(err, EngineError::EntryName(_)), "{err}");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "nothing written");
        assert!(!real.join("escaped.txt").exists());
        drop(dir);
    }

    #[test]
    fn extract_hook_failure_fails_the_extract_with_its_cause() {
        let (dir, real) = scratch();
        let archive = real.join("box.7z");
        add(
            &archive,
            &key(),
            vec![file("a.txt", b"alpha"), file("b.txt", b"bravo")],
            ClashRule::Replace,
            &LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
        let hooks = ExtractHooks {
            after_entry: Some(Box::new(|_| Err(io::Error::other("No space left on device")))),
        };
        let err = extract(&archive, &key(), &real.join("out"), &hooks).unwrap_err();
        assert!(err.to_string().contains("No space left on device"), "{err}");
        drop(dir);
    }

    #[test]
    fn extract_with_wrong_password_is_typed() {
        let (dir, real) = scratch();
        let archive = real.join("box.7z");
        add(
            &archive,
            &key(),
            vec![file("a.txt", b"alpha")],
            ClashRule::Replace,
            &LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
        let err = extract(
            &archive,
            &ArchiveKey::new("nope").unwrap(),
            &real.join("out"),
            &ExtractHooks::none(),
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::WrongPassword { .. }), "{err}");
        drop(dir);
    }
}
