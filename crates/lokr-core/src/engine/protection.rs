//! How an archive is protected, and checking a password against an archive whose header is
//! plaintext. A merge source may be any readable 7z: one written by `7z a -p` without `-mhe` has
//! a plaintext header over AES blocks, and one written without `-p` needs no password at all.
//!
//! A plaintext header parses under any password, so it proves nothing about one. For such an
//! archive a password is accepted only after one AES block decodes with it and every entry in that
//! block matches its header CRC32.

use std::io;
use std::path::Path;

use sevenz_rust2::Password;

use super::crypto::ArchiveKey;
use super::error::EngineError;
use super::source::{BlockDecodes, aes_coder, header_inventory, header_is_encrypted, open, open_with};

/// What a password is needed for in an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// The header is encrypted: opening it checks a password.
    HeaderEncrypted,
    /// The header is plaintext and at least one block is AES-encrypted: only a block decode checks
    /// a password ([`check_block_password`]).
    BlocksEncrypted,
    /// Nothing is encrypted: no password is needed to read it.
    Plaintext,
}

/// Classify the archive at `path` without a password.
pub fn protection(path: &Path) -> Result<Protection, EngineError> {
    if header_is_encrypted(path)? {
        log::debug!("protection: {} has an encrypted header", path.display());
        return Ok(Protection::HeaderEncrypted);
    }
    let open = open_with(path, Password::empty())?;
    let protection = if open
        .archive()
        .blocks
        .iter()
        .any(|block| aes_coder(&block.coders).is_some())
    {
        Protection::BlocksEncrypted
    } else {
        Protection::Plaintext
    };
    log::debug!("protection: {} is {protection:?}", path.display());
    Ok(protection)
}

/// Check `key` against an archive with a plaintext header by decoding its smallest AES block whose
/// every entry carries a CRC32: the decode must succeed and each entry must match its CRC.
/// A wrong password is [`EngineError::WrongPassword`]. An archive with no such block cannot have a
/// password checked against it: [`EngineError::PasswordUncheckable`].
pub fn check_block_password(path: &Path, key: &ArchiveKey) -> Result<(), EngineError> {
    log::debug!("check_block_password: {}", path.display());
    let mut opened = open(path, key)?;
    let inventory = header_inventory(opened.archive());
    let block = opened
        .archive()
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| aes_coder(&block.coders).is_some())
        .filter(|(index, _)| {
            let mut entries = inventory.iter().filter(|entry| entry.block == Some(*index)).peekable();
            entries.peek().is_some() && entries.all(|entry| entry.crc32.is_some())
        })
        .min_by_key(|(_, block)| block.get_unpack_size())
        .map(|(index, _)| index)
        .ok_or_else(|| EngineError::PasswordUncheckable {
            archive: path.to_path_buf(),
            reason: "no AES block whose entries all carry a CRC32",
        })?;
    let (archive, file, password) = opened.parts_mut();
    // Reading each entry to its end runs the decoder's CRC32 check on it.
    BlockDecodes::default().decode(path, archive, file, password, block, |_, reader| {
        io::copy(reader, &mut io::sink()).map(|_| ())
    })?;
    log::debug!("check_block_password: block {block} of {} decoded", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::path::PathBuf;

    use crate::engine::LockDir;

    use sevenz_rust2::encoder_options::AesEncoderOptions;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, SourceReader};

    use super::*;
    use crate::engine::{ClashRule, EntrySource, NewEntry, WriteHooks, add};

    const PW: &str = "protection-test-password";

    /// A 7z like `7z a [-p]` without `-mhe`: plaintext header, blocks AES-19 when `password` is set.
    fn plain_header_archive(path: &Path, password: Option<&str>, files: &[(&str, &[u8])]) {
        let mut writer = ArchiveWriter::create(path).unwrap();
        let mut methods = Vec::new();
        if let Some(password) = password {
            let mut aes = AesEncoderOptions::new(Password::from(password));
            aes.num_cycles_power = 19;
            methods.push(EncoderConfiguration::from(aes));
        }
        methods.push(EncoderConfiguration::new(EncoderMethod::LZMA2));
        writer.set_content_methods(methods);
        writer.set_encrypt_header(false);
        let entries = files.iter().map(|(name, _)| ArchiveEntry::new_file(name)).collect();
        let readers = files.iter().map(|(_, bytes)| SourceReader::new(*bytes)).collect();
        writer.push_archive_entries(entries, readers).unwrap();
        writer.finish().unwrap();
    }

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        (dir, real)
    }

    #[test]
    fn protection_classifies_all_three_kinds() {
        let (dir, real) = scratch();
        let lokr = real.join("lokr.7z");
        let entry = NewEntry::File {
            name: "a.txt".into(),
            source: EntrySource::Bytes(b"alpha".to_vec()),
        };
        add(
            &lokr,
            &ArchiveKey::new(PW).unwrap(),
            vec![entry],
            ClashRule::Replace,
            &LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
        let blocks = real.join("blocks.7z");
        plain_header_archive(&blocks, Some(PW), &[("a.txt", b"alpha")]);
        let plain = real.join("plain.7z");
        plain_header_archive(&plain, None, &[("a.txt", b"alpha")]);

        assert_eq!(protection(&lokr).unwrap(), Protection::HeaderEncrypted);
        assert_eq!(protection(&blocks).unwrap(), Protection::BlocksEncrypted);
        assert_eq!(protection(&plain).unwrap(), Protection::Plaintext);
        assert!(protection(&real.join("missing.7z")).is_err());
        drop(dir);
    }

    #[test]
    fn block_password_is_accepted_only_when_a_block_decodes() {
        let (dir, real) = scratch();
        let blocks = real.join("blocks.7z");
        plain_header_archive(&blocks, Some(PW), &[("a.txt", b"alpha"), ("b.txt", b"bravo")]);

        check_block_password(&blocks, &ArchiveKey::new(PW).unwrap()).unwrap();
        let err = check_block_password(&blocks, &ArchiveKey::new("not-the-password").unwrap()).unwrap_err();
        assert!(matches!(err, EngineError::WrongPassword { .. }), "{err}");
        drop(dir);
    }

    #[test]
    fn plaintext_archive_has_no_block_to_check_a_password_against() {
        let (dir, real) = scratch();
        let plain = real.join("plain.7z");
        plain_header_archive(&plain, None, &[("a.txt", b"alpha")]);
        let err = check_block_password(&plain, &ArchiveKey::new(PW).unwrap()).unwrap_err();
        assert!(matches!(err, EngineError::PasswordUncheckable { .. }), "{err}");
        drop(dir);
    }
}
