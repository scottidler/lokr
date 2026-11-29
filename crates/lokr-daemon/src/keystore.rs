//! The KeyStore: archive identity -> password, each in a `secrecy::SecretBox<[u8]>` (zeroed on
//! drop) whose pages are locked with `region::lock` so the password copy cannot be swapped out.
//! A password whose pages cannot be locked is never cached.
//!
//! Locked pages are never unlocked. `munlock` is not reference-counted: two small secrets can share
//! a page, and unlocking one would unlock the other. Replacing a key zeroes the old copy and leaves
//! its page locked; the locked total is bounded by the number of keys ever unlocked.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use eyre::{Context, Result, bail, eyre};
use lokr_core::engine::ArchiveKey;
use secrecy::{ExposeSecret, SecretBox};
use zeroize::Zeroizing;

/// Lock the pages under `bytes` into RAM.
pub type PageLock = fn(&[u8]) -> io::Result<()>;

/// Production [`PageLock`]: `mlock` through `region`, guard deliberately kept forever (see the
/// module docs).
pub fn region_page_lock(bytes: &[u8]) -> io::Result<()> {
    let guard = region::lock(bytes.as_ptr(), bytes.len()).map_err(io::Error::other)?;
    std::mem::forget(guard);
    Ok(())
}

pub struct KeyStore {
    keys: BTreeMap<PathBuf, SecretBox<[u8]>>,
    page_lock: PageLock,
}

impl Default for KeyStore {
    fn default() -> Self {
        Self::with_page_lock(region_page_lock)
    }
}

impl fmt::Debug for KeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyStore")
            .field("unlocked", &self.keys.keys().collect::<Vec<_>>())
            .field("keys", &format_args!("<redacted>"))
            .finish()
    }
}

impl KeyStore {
    pub fn with_page_lock(page_lock: PageLock) -> Self {
        Self {
            keys: BTreeMap::new(),
            page_lock,
        }
    }

    /// Cache `password` for the archive identity `archive`, replacing any previous key. If the
    /// pages cannot be locked, the copy is zeroed and nothing is cached.
    pub fn insert(&mut self, archive: PathBuf, password: &str) -> Result<()> {
        if password.is_empty() {
            bail!("an archive password must not be empty");
        }
        let secret: SecretBox<[u8]> = SecretBox::new(Box::from(password.as_bytes()));
        (self.page_lock)(secret.expose_secret()).with_context(|| {
            format!(
                "cannot lock the key for {} in memory; nothing cached",
                archive.display()
            )
        })?;
        log::debug!("keystore: cached a key for {}", archive.display());
        self.keys.insert(archive, secret);
        Ok(())
    }

    /// The engine key for `archive`, if one is cached.
    pub fn key(&self, archive: &Path) -> Result<Option<ArchiveKey>> {
        self.keys.get(archive).map(secret_to_key).transpose()
    }

    /// Whether a key is cached for `archive`. Reads no key material.
    pub fn has_key(&self, archive: &Path) -> bool {
        self.keys.contains_key(archive)
    }

    /// Cached archive identities, sorted. Names only, never key material.
    pub fn unlocked(&self) -> Vec<PathBuf> {
        self.keys.keys().cloned().collect()
    }

    /// One copy of each distinct cached password, for probing an archive with no key.
    pub fn distinct_passwords(&self) -> Result<Vec<Zeroizing<String>>> {
        let mut distinct: Vec<&[u8]> = Vec::new();
        for secret in self.keys.values() {
            let bytes = secret.expose_secret();
            if !distinct.contains(&bytes) {
                distinct.push(bytes);
            }
        }
        distinct.into_iter().map(bytes_to_password).collect()
    }
}

fn bytes_to_password(bytes: &[u8]) -> Result<Zeroizing<String>> {
    let text = std::str::from_utf8(bytes).map_err(|_| eyre!("cached key is not UTF-8"))?;
    Ok(Zeroizing::new(text.to_string()))
}

fn secret_to_key(secret: &SecretBox<[u8]>) -> Result<ArchiveKey> {
    let text = std::str::from_utf8(secret.expose_secret()).map_err(|_| eyre!("cached key is not UTF-8"))?;
    Ok(ArchiveKey::new(text)?)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn failing_lock(_: &[u8]) -> io::Result<()> {
        Err(io::Error::other("mlock: resource temporarily unavailable"))
    }

    #[test]
    fn insert_caches_and_key_is_returned() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/a.7z"), "pw-one").unwrap();
        assert!(keys.key(Path::new("/a.7z")).unwrap().is_some());
        assert!(keys.key(Path::new("/b.7z")).unwrap().is_none());
        assert_eq!(keys.unlocked(), vec![PathBuf::from("/a.7z")]);
    }

    #[test]
    fn has_key_is_true_only_for_a_cached_archive() {
        let mut keys = KeyStore::default();
        assert!(!keys.has_key(Path::new("/a.7z")));
        keys.insert(PathBuf::from("/a.7z"), "pw-one").unwrap();
        assert!(keys.has_key(Path::new("/a.7z")));
        assert!(!keys.has_key(Path::new("/b.7z")));
    }

    #[test]
    fn lock_failure_caches_nothing() {
        let mut keys = KeyStore::with_page_lock(failing_lock);
        let err = keys.insert(PathBuf::from("/a.7z"), "pw-one").unwrap_err();
        assert!(format!("{err:#}").contains("nothing cached"), "{err:#}");
        assert!(keys.unlocked().is_empty());
        assert!(keys.key(Path::new("/a.7z")).unwrap().is_none());
    }

    #[test]
    fn empty_password_is_refused() {
        let mut keys = KeyStore::default();
        assert!(keys.insert(PathBuf::from("/a.7z"), "").is_err());
        assert!(keys.unlocked().is_empty());
    }

    #[test]
    fn distinct_passwords_dedupes() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/a.7z"), "same").unwrap();
        keys.insert(PathBuf::from("/b.7z"), "same").unwrap();
        keys.insert(PathBuf::from("/c.7z"), "other").unwrap();
        let mut found: Vec<String> = keys
            .distinct_passwords()
            .unwrap()
            .iter()
            .map(|p| p.as_str().to_string())
            .collect();
        found.sort();
        assert_eq!(found, vec!["other".to_string(), "same".to_string()]);
    }

    #[test]
    fn debug_shows_names_not_keys() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/a.7z"), "hunter2-secret").unwrap();
        let shown = format!("{keys:?}");
        assert!(!shown.contains("hunter2-secret"), "{shown}");
        assert!(shown.contains("/a.7z") && shown.contains("<redacted>"), "{shown}");
    }
}
