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
/// or a password whose pages cannot be locked, caches nothing. A cached key clears the identity's
/// `lokr lock` mark: unlock is the only thing that does.
///
/// The password is cached only if the identity's key version (see [`KeyStore`]) is the one read
/// before the check. A `passwd` that published in between moved it: the password is checked
/// again, against the archive now on disk, so the old password is refused rather than cached
/// over the new key.
pub fn unlock(keys: &Mutex<KeyStore>, identity: &Path, password: &str) -> Result<()> {
    unlock_with(keys, identity, password, &|| {})
}

/// [`unlock`], with `before_insert` run after the password was checked and before it is cached:
/// the point a test holds an unlock at while a `passwd` runs.
pub(crate) fn unlock_with(
    keys: &Mutex<KeyStore>,
    identity: &Path,
    password: &str,
    before_insert: &dyn Fn(),
) -> Result<()> {
    log::debug!("unlock: {}", identity.display());
    let key = ArchiveKey::new(password)?;
    for attempt in 1..=CHECK_ATTEMPTS {
        let (version, generation) = {
            let store = lock_keys(keys)?;
            store.refuse_if_frozen(identity)?;
            (store.key_version(identity), store.generation())
        };
        check_password(identity, &key)?;
        before_insert();
        let mut store = lock_keys(keys)?;
        if store.generation() != generation {
            bail!(
                "a lock ran while {} was being unlocked, so its password was not cached; run lokr unlock {} again",
                shown(identity),
                shown(identity)
            );
        }
        if store.key_version(identity) != version {
            log::info!(
                "unlock: the key of {} changed during the check (attempt {attempt}); checking again",
                identity.display()
            );
            continue;
        }
        store.insert(identity.to_path_buf(), password)?;
        store.clear_lock_mark(identity);
        log::info!("unlock: {} unlocked", identity.display());
        return Ok(());
    }
    bail!(
        "the key of {} kept changing while it was checked; run lokr unlock {} again",
        shown(identity),
        shown(identity)
    )
}

/// How many times an unlock whose check a key change overtook checks again before it fails.
const CHECK_ATTEMPTS: usize = 3;

/// [`unlock`]'s check of `key` against the archive at `identity` as it is on disk now.
fn check_password(identity: &Path, key: &ArchiveKey) -> Result<()> {
    match fs::symlink_metadata(identity) {
        Ok(_) => match engine::protection(identity)? {
            Protection::HeaderEncrypted => {
                engine::open(identity, key)?;
            }
            Protection::BlocksEncrypted => engine::check_block_password(identity, key)?,
            Protection::Plaintext => bail!("{} is not encrypted: it needs no password", shown(identity)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::debug!("unlock: {} does not exist yet; caching its new key", identity.display());
        }
        Err(e) => return Err(e).with_context(|| format!("cannot stat {}", identity.display())),
    }
    Ok(())
}

/// How many times a probe that a `lock` overtook is retried before the archive is reported as
/// needing a password.
const PROBE_ATTEMPTS: usize = 3;

/// Find a key for the archive identity `identity`: the cached one, or a cached key of another
/// archive that opens it. Probing runs only on an accepted archive (encrypted header, AES-19
/// blocks): a plaintext header parses under any key, so a probe there proves nothing. An identity
/// `lokr lock` marked is never probed.
pub fn resolve_key(keys: &Mutex<KeyStore>, identity: &Path) -> Result<KeyResolution> {
    resolve_key_with(keys, identity, &|| {})
}

/// [`resolve_key`], with `before_insert` run after a probe opened the archive and before its key
/// is inserted: the point a test holds a probe at while a `lock` or a `passwd` runs. The probe
/// runs without the mutex; its key is inserted only if, under the mutex, the identity is unmarked
/// and both the lock generation and the identity's key version are the ones read before probing.
/// A change with no mark is retried from the top: a lock may have dropped the key the probe used,
/// and a `passwd` may have replaced the archive it opened (its new key is then cached, and the
/// retry returns it).
pub(crate) fn resolve_key_with(
    keys: &Mutex<KeyStore>,
    identity: &Path,
    before_insert: &dyn Fn(),
) -> Result<KeyResolution> {
    'attempt: for attempt in 1..=PROBE_ATTEMPTS {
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
        let (candidates, generation, version) = {
            let store = lock_keys(keys)?;
            if store.is_locked(identity) {
                log::debug!("resolve_key: {} is locked; no probing", identity.display());
                return Ok(KeyResolution::NeedPassword { create: false });
            }
            (
                store.distinct_passwords()?,
                store.generation(),
                store.key_version(identity),
            )
        };
        log::debug!(
            "resolve_key: probing {} with {} cached keys (attempt {attempt}, generation {generation})",
            identity.display(),
            candidates.len()
        );
        for password in candidates {
            let key = ArchiveKey::new(&password)?;
            match engine::open_accepted(identity, &key) {
                Ok(_) => {
                    before_insert();
                    let mut store = lock_keys(keys)?;
                    if store.is_locked(identity) {
                        log::info!(
                            "resolve_key: {} was locked during the probe; its key is not cached",
                            identity.display()
                        );
                        return Ok(KeyResolution::NeedPassword { create: false });
                    }
                    if store.generation() != generation || store.key_version(identity) != version {
                        log::debug!(
                            "resolve_key: a lock or a key change ran during the probe of {}; probing again",
                            identity.display()
                        );
                        continue 'attempt;
                    }
                    store.insert(identity.to_path_buf(), &password)?;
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
        return Ok(KeyResolution::NeedPassword { create: false });
    }
    log::warn!(
        "resolve_key: locks kept overtaking the probe of {}; asking for its password",
        identity.display()
    );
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

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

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

    /// An unlock on a frozen store is refused before the password is checked, so no KDF runs
    /// and no derived key exists after the freeze: a wrong password gets the sleep refusal, not
    /// the wrong-password error the check would give.
    #[test]
    fn unlock_on_a_frozen_store_is_refused_before_the_password_check() {
        let (dir, real) = base();
        let archive = make_archive(&real, "one.7z", PW);
        let keys = Mutex::new(KeyStore::default());
        lock_keys(&keys).unwrap().freeze();
        let err = unlock(&keys, &archive, "not-the-password").unwrap_err();
        assert!(format!("{err:#}").contains("the machine is going to sleep"), "{err:#}");
        assert!(lock_keys(&keys).unwrap().unlocked().is_empty());
        drop(dir);
    }

    #[test]
    fn locked_identity_is_never_probed_until_unlock() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let second = make_archive(&real, "two.7z", PW);
        let keys = Mutex::new(KeyStore::default());
        unlock(&keys, &first, PW).unwrap();
        assert!(!lock_keys(&keys).unwrap().lock(&second), "two.7z had no key");

        let resolved = resolve_key(&keys, &second).unwrap();
        assert!(
            matches!(resolved, KeyResolution::NeedPassword { create: false }),
            "{resolved:?}"
        );
        assert_eq!(lock_keys(&keys).unwrap().unlocked(), vec![first.clone()]);

        unlock(&keys, &second, PW).unwrap();
        assert!(!lock_keys(&keys).unwrap().is_locked(&second), "unlock clears the mark");
        lock_keys(&keys).unwrap().remove(&second);
        assert!(matches!(resolve_key(&keys, &second).unwrap(), KeyResolution::Ready(_)));
        drop(dir);
    }

    /// Run `resolve_key_with` for `target` on a thread, hold its first probe after it opened the
    /// archive, run `lock` meanwhile, then let the probe finish.
    fn probe_across(keys: &Arc<Mutex<KeyStore>>, target: &Path, lock: impl FnOnce(&mut KeyStore)) -> KeyResolution {
        let (probed_tx, probed_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let held = AtomicBool::new(false);
        let probe = {
            let keys = Arc::clone(keys);
            let target = target.to_path_buf();
            std::thread::spawn(move || {
                let hook = || {
                    if !held.swap(true, Ordering::SeqCst) {
                        probed_tx.send(()).unwrap();
                        go_rx.recv().unwrap();
                    }
                };
                resolve_key_with(&keys, &target, &hook).unwrap()
            })
        };
        probed_rx.recv().unwrap();
        lock(&mut lock_keys(keys).unwrap());
        go_tx.send(()).unwrap();
        probe.join().unwrap()
    }

    #[test]
    fn lock_during_a_probe_wins_and_caches_nothing() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let second = make_archive(&real, "two.7z", PW);
        let keys = Arc::new(Mutex::new(KeyStore::default()));
        unlock(&keys, &first, PW).unwrap();

        let resolved = probe_across(&keys, &second, |store| {
            store.lock(&second);
        });
        assert!(
            matches!(resolved, KeyResolution::NeedPassword { create: false }),
            "{resolved:?}"
        );
        let store = lock_keys(&keys).unwrap();
        assert!(!store.has_key(&second), "the probe re-inserted a key after lock");
        assert_eq!(store.unlocked(), vec![first]);
        drop(store);
        drop(dir);
    }

    #[test]
    fn lock_all_during_a_probe_caches_nothing() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let second = make_archive(&real, "two.7z", PW);
        let keys = Arc::new(Mutex::new(KeyStore::default()));
        unlock(&keys, &first, PW).unwrap();

        let resolved = probe_across(&keys, &second, |store| {
            store.lock_all();
        });
        assert!(
            matches!(resolved, KeyResolution::NeedPassword { create: false }),
            "{resolved:?}"
        );
        assert!(lock_keys(&keys).unwrap().unlocked().is_empty());
        drop(dir);
    }

    #[test]
    fn lock_of_another_archive_during_a_probe_retries_and_resolves() {
        let (dir, real) = base();
        let first = make_archive(&real, "one.7z", PW);
        let second = make_archive(&real, "two.7z", PW);
        let keys = Arc::new(Mutex::new(KeyStore::default()));
        unlock(&keys, &first, PW).unwrap();
        let unrelated = real.join("three.7z");

        let resolved = probe_across(&keys, &second, |store| {
            store.lock(&unrelated);
        });
        assert!(matches!(resolved, KeyResolution::Ready(_)), "{resolved:?}");
        assert_eq!(lock_keys(&keys).unwrap().unlocked(), vec![first, second]);
        drop(dir);
    }

    #[test]
    fn identity_of_requires_absolute_path() {
        assert!(identity_of("relative.7z").is_err());
    }
}
