//! Key custody over the KeyStore: `Unlock` (check a password, cache it) and key resolution for an
//! archive op (cached key, else probe the cached keys, else `NeedPassword`). Blocking: the KDF runs
//! here, so callers run these on a worker, never on the accept loop. The KeyStore mutex is never
//! held across a KDF.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use eyre::{Context, Result, bail, eyre};
use lokr_core::display::shown;
use lokr_core::engine::{self, ArchiveKey, EngineError, Protection};
use lokr_core::identity::archive_identity;

use crate::keystore::KeyStore;

/// What an archive op gets from [`resolve_key`].
#[derive(Debug)]
pub enum KeyResolution {
    /// A cached key, or a cached key that a probe proved opens this archive (now cached for it).
    Ready(ArchiveKey),
    /// No key: ask the client. `create` when the archive does not exist yet.
    NeedPassword { create: bool },
}

pub(crate) fn lock_keys(keys: &Mutex<KeyStore>) -> Result<MutexGuard<'_, KeyStore>> {
    keys.lock().map_err(|_| eyre!("key store lock poisoned"))
}

/// The archive identity of a path sent by a client.
pub fn identity_of(archive: &str) -> Result<PathBuf> {
    let path = Path::new(archive);
    if !path.is_absolute() {
        bail!("archive path must be absolute, got {archive}");
    }
    archive_identity(path).with_context(|| format!("cannot resolve archive {archive}"))
}

/// Check `password` against the archive and cache it. An unchecked password is never cached:
///
/// - an encrypted header must open with it;
/// - a plaintext header over AES blocks (a merge source written by `7z a -p` without `-mhe`)
///   parses under any password, so one of its blocks must decode with it, CRC32 verified;
/// - an archive with nothing encrypted needs no password, and is refused.
///
/// A missing archive caches the password as the key it will be created with. A wrong password,
/// or a password whose pages cannot be locked, caches nothing.
pub fn unlock(keys: &Mutex<KeyStore>, identity: &Path, password: &str) -> Result<()> {
    log::debug!("unlock: {}", identity.display());
    let key = ArchiveKey::new(password)?;
    match fs::symlink_metadata(identity) {
        Ok(_) => match engine::protection(identity)? {
            Protection::HeaderEncrypted => {
                engine::open(identity, &key)?;
            }
            Protection::BlocksEncrypted => engine::check_block_password(identity, &key)?,
            Protection::Plaintext => bail!("{} is not encrypted: it needs no password", shown(identity)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::debug!("unlock: {} does not exist yet; caching its new key", identity.display());
        }
        Err(e) => return Err(e).with_context(|| format!("cannot stat {}", identity.display())),
    }
    lock_keys(keys)?.insert(identity.to_path_buf(), password)?;
    log::info!("unlock: {} unlocked", identity.display());
    Ok(())
}

/// Find a key for the archive identity `identity`: the cached one, or a cached key of another
/// archive that opens it. Probing runs only on an accepted archive (encrypted header, AES-19
/// blocks): a plaintext header parses under any key, so a probe there proves nothing.
pub fn resolve_key(keys: &Mutex<KeyStore>, identity: &Path) -> Result<KeyResolution> {
    if let Some(key) = lock_keys(keys)?.key(identity)? {
        log::debug!("resolve_key: cached key for {}", identity.display());
        return Ok(KeyResolution::Ready(key));
    }
    match fs::symlink_metadata(identity) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::debug!("resolve_key: {} does not exist", identity.display());
            return Ok(KeyResolution::NeedPassword { create: true });
        }
        Err(e) => return Err(e).with_context(|| format!("cannot stat {}", identity.display())),
    }
    if !engine::header_is_encrypted(identity)? {
        log::debug!("resolve_key: {} has a plaintext header; no probing", identity.display());
        return Ok(KeyResolution::NeedPassword { create: false });
    }
    let candidates = lock_keys(keys)?.distinct_passwords()?;
    log::debug!(
        "resolve_key: probing {} with {} cached keys",
        identity.display(),
        candidates.len()
    );
    for password in candidates {
        let key = ArchiveKey::new(&password)?;
        match engine::open_accepted(identity, &key) {
            Ok(_) => {
                lock_keys(keys)?.insert(identity.to_path_buf(), &password)?;
                log::info!("resolve_key: a cached key opens {}", identity.display());
                return Ok(KeyResolution::Ready(key));
            }
            Err(EngineError::WrongPassword { .. }) => {}
            Err(e) => {
                log::debug!("resolve_key: {} is not probed further: {e}", identity.display());
                break;
            }
        }
    }
    Ok(KeyResolution::NeedPassword { create: false })
}

/// What a merge source gets from [`resolve_source_key`].
#[derive(Debug)]
pub enum SourceKey {
    /// Read it with this key.
    Ready(ArchiveKey),
    /// Nothing in it is encrypted: read it without a key.
    NotNeeded,
    /// Ask the client for its password.
    NeedPassword,
}

/// Find the key for a merge source, which may be any readable 7z. An encrypted header resolves
/// like any archive ([`resolve_key`], probing included: the probe itself runs only when the
/// archive is accepted). A plaintext header over AES blocks uses only a key cached for it by
/// [`unlock`], which checked it on a block; no cached key is probed against it, because a
/// plaintext header parses under any key. A plaintext archive needs no key.
pub fn resolve_source_key(keys: &Mutex<KeyStore>, identity: &Path) -> Result<SourceKey> {
    match engine::protection(identity)? {
        Protection::HeaderEncrypted => Ok(match resolve_key(keys, identity)? {
            KeyResolution::Ready(key) => SourceKey::Ready(key),
            KeyResolution::NeedPassword { .. } => SourceKey::NeedPassword,
        }),
        Protection::BlocksEncrypted => Ok(match lock_keys(keys)?.key(identity)? {
            Some(key) => {
                log::debug!("resolve_source_key: cached key for {}", identity.display());
                SourceKey::Ready(key)
            }
            None => SourceKey::NeedPassword,
        }),
        Protection::Plaintext => {
            log::debug!("resolve_source_key: {} needs no key", identity.display());
            Ok(SourceKey::NotNeeded)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use lokr_core::engine::{ClashRule, EntrySource, NewEntry, WriteHooks};
    use sevenz_rust2::encoder_options::AesEncoderOptions;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password, SourceReader};

    use super::*;

    const PW: &str = "shared-password-one";

    fn make_archive(dir: &Path, name: &str, password: &str) -> PathBuf {
        let path = dir.join(name);
        let entry = NewEntry::File {
            name: "a.txt".to_string(),
            source: EntrySource::Bytes(b"alpha".to_vec()),
        };
        engine::add(
            &path,
            &ArchiveKey::new(password).unwrap(),
            vec![entry],
            ClashRule::Replace,
            &engine::LockDir::new(dir),
            &WriteHooks::none(),
        )
        .unwrap();
        path
    }

    fn make_plaintext_archive(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let mut writer = ArchiveWriter::create(&path).unwrap();
        writer
            .push_archive_entry(ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
            .unwrap();
        writer.finish().unwrap();
        path
    }

    /// `7z a -p` without `-mhe`: a plaintext header over an AES-19 block.
    fn make_plain_header_aes_archive(dir: &Path, name: &str, password: &str) -> PathBuf {
        let path = dir.join(name);
        let mut aes = AesEncoderOptions::new(Password::from(password));
        aes.num_cycles_power = 19;
        let mut writer = ArchiveWriter::create(&path).unwrap();
        writer.set_content_methods(vec![
            EncoderConfiguration::from(aes),
            EncoderConfiguration::new(EncoderMethod::LZMA2),
        ]);
        writer.set_encrypt_header(false);
        writer
            .push_archive_entries(
                vec![ArchiveEntry::new_file("a.txt")],
                vec![SourceReader::new(&b"alpha"[..])],
            )
            .unwrap();
        writer.finish().unwrap();
        path
    }

    fn base() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        (dir, real)
    }

    #[test]
    fn cached_key_unlocks_second_archive() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let second = make_archive(&real, "two.7z", PW);
        let keys = Mutex::new(KeyStore::default());
        unlock(&keys, &first, PW).unwrap();

        let resolved = resolve_key(&keys, &second).unwrap();
        assert!(matches!(resolved, KeyResolution::Ready(_)), "{resolved:?}");
        assert_eq!(lock_keys(&keys).unwrap().unlocked(), vec![first, second]);
        drop(dir);
    }

    #[test]
    fn different_password_archive_needs_password() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let other = make_archive(&real, "two.7z", "a-different-password");
        let keys = Mutex::new(KeyStore::default());
        unlock(&keys, &first, PW).unwrap();

        let resolved = resolve_key(&keys, &other).unwrap();
        assert!(
            matches!(resolved, KeyResolution::NeedPassword { create: false }),
            "{resolved:?}"
        );
        assert_eq!(lock_keys(&keys).unwrap().unlocked(), vec![first]);
        drop(dir);
    }

    #[test]
    fn plaintext_header_archive_is_never_probed() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let plain = make_plaintext_archive(&real, "plain.7z");
        let keys = Mutex::new(KeyStore::default());
        unlock(&keys, &first, PW).unwrap();

        let resolved = resolve_key(&keys, &plain).unwrap();
        assert!(
            matches!(resolved, KeyResolution::NeedPassword { create: false }),
            "{resolved:?}"
        );
        assert_eq!(lock_keys(&keys).unwrap().unlocked(), vec![first]);
        drop(dir);
    }

    #[test]
    fn missing_archive_needs_password_with_create() {
        let (dir, real) = base();
        let keys = Mutex::new(KeyStore::default());
        let resolved = resolve_key(&keys, &real.join("new.7z")).unwrap();
        assert!(
            matches!(resolved, KeyResolution::NeedPassword { create: true }),
            "{resolved:?}"
        );
        drop(dir);
    }

    #[test]
    fn unlock_wrong_password_caches_nothing() {
        let (dir, real) = base();
        let archive = make_archive(&real, "one.7z", PW);
        let keys = Mutex::new(KeyStore::default());
        let err = unlock(&keys, &archive, "not-the-password").unwrap_err();
        assert!(err.to_string().contains("wrong password"), "{err}");
        assert!(lock_keys(&keys).unwrap().unlocked().is_empty());
        drop(dir);
    }

    #[test]
    fn unlock_missing_archive_caches_its_new_key() {
        let (dir, real) = base();
        let keys = Mutex::new(KeyStore::default());
        let archive = real.join("new.7z");
        unlock(&keys, &archive, PW).unwrap();
        assert!(matches!(resolve_key(&keys, &archive).unwrap(), KeyResolution::Ready(_)));
        drop(dir);
    }

    /// Phase 3 refused every plaintext-header archive (`unlock_plaintext_header_archive_is_refused`).
    /// Phase 6 checks a password on a block instead; an archive with nothing encrypted is still
    /// refused, because there is nothing to check a password against.
    #[test]
    fn unlock_unencrypted_archive_is_refused_as_needing_no_password() {
        let (dir, real) = base();
        let plain = make_plaintext_archive(&real, "plain.7z");
        let keys = Mutex::new(KeyStore::default());
        let err = unlock(&keys, &plain, PW).unwrap_err();
        assert!(err.to_string().contains("it needs no password"), "{err}");
        assert!(lock_keys(&keys).unwrap().unlocked().is_empty());
        drop(dir);
    }

    #[test]
    fn unlock_plaintext_header_checks_the_password_on_a_block() {
        let (dir, real) = base();
        let blocks = make_plain_header_aes_archive(&real, "blocks.7z", PW);
        let keys = Mutex::new(KeyStore::default());

        let err = unlock(&keys, &blocks, "not-the-password").unwrap_err();
        assert!(err.to_string().contains("wrong password"), "{err}");
        assert!(
            lock_keys(&keys).unwrap().unlocked().is_empty(),
            "an unchecked password is never cached"
        );

        unlock(&keys, &blocks, PW).unwrap();
        assert_eq!(lock_keys(&keys).unwrap().unlocked(), vec![blocks]);
        drop(dir);
    }

    #[test]
    fn source_key_resolution_by_protection() {
        let (dir, real) = base();
        let lokr = make_archive(&real, "lokr.7z", PW);
        let blocks = make_plain_header_aes_archive(&real, "blocks.7z", PW);
        let plain = make_plaintext_archive(&real, "plain.7z");
        let keys = Mutex::new(KeyStore::default());

        assert!(matches!(
            resolve_source_key(&keys, &plain).unwrap(),
            SourceKey::NotNeeded
        ));
        assert!(matches!(
            resolve_source_key(&keys, &lokr).unwrap(),
            SourceKey::NeedPassword
        ));
        unlock(&keys, &lokr, PW).unwrap();
        // The same password is cached for `lokr.7z`, but never probed against a plaintext header.
        assert!(matches!(
            resolve_source_key(&keys, &blocks).unwrap(),
            SourceKey::NeedPassword
        ));
        unlock(&keys, &blocks, PW).unwrap();
        assert!(matches!(
            resolve_source_key(&keys, &blocks).unwrap(),
            SourceKey::Ready(_)
        ));
        assert!(matches!(resolve_source_key(&keys, &lokr).unwrap(), SourceKey::Ready(_)));

        // An encrypted header is probed with the cached keys, as for any archive.
        let second = make_archive(&real, "second.7z", PW);
        assert!(matches!(
            resolve_source_key(&keys, &second).unwrap(),
            SourceKey::Ready(_)
        ));
        assert!(resolve_source_key(&keys, &real.join("missing.7z")).is_err());
        drop(dir);
    }

    #[test]
    fn unlock_lock_failure_returns_error_and_caches_nothing() {
        let (dir, real) = base();
        let archive = make_archive(&real, "one.7z", PW);
        let keys = Mutex::new(KeyStore::with_page_lock(|_| Err(io::Error::other("mlock failed"))));
        let err = unlock(&keys, &archive, PW).unwrap_err();
        assert!(format!("{err:#}").contains("nothing cached"), "{err:#}");
        assert!(lock_keys(&keys).unwrap().unlocked().is_empty());
        drop(dir);
    }

    #[test]
    fn identity_of_requires_absolute_path() {
        assert!(identity_of("relative.7z").is_err());
    }
}
