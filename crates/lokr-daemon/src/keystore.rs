//! The KeyStore: archive identity -> password, each in a `secrecy::SecretBox<[u8]>` (zeroed on
//! drop) whose pages are locked with `region::lock` so the password copy cannot be swapped out.
//! A password whose pages cannot be locked is never cached.
//!
//! Locked pages are never unlocked. `munlock` is not reference-counted: two small secrets can share
//! a page, and unlocking one would unlock the other. Replacing a key zeroes the old copy and leaves
//! its page locked; the locked total is bounded by the number of keys ever unlocked.
//!
//! `lokr lock` marks an identity locked: key resolution never probes a marked identity with a
//! sibling's key, and only an unlock clears the mark. Every lock also bumps a generation counter,
//! so a probe that ran across a lock can tell, under the mutex, that its result is stale. Marks and
//! generation live in memory, like the keys: a restart clears all three.
//!
//! Each identity also has a key version, bumped by every change to its key (an insert, a removal,
//! a lock) and by `passwd`'s rekey of the archive ([`KeyStore::rekeyed`]), whether or not a key
//! was cached. An unlock or a probe that checked a password against the archive reads it first
//! and caches the password only if it is unchanged, so a password checked against the archive
//! `passwd` replaced is never cached over the new key. A watcher holding a failed batch retries
//! it once the version moves.
//!
//! Each key also carries the time of its last use: the unlock that cached it, or a [`KeyStore::key`]
//! read by an operation. [`KeyStore::expire_idle`] drops every key unused for the idle timeout,
//! except the keys of archives a live checkout still needs for its write-back, and the keys of
//! archives a running watcher writes ([`KeyStore::keep_past_idle`]): the watch archives files with
//! no one at the keyboard, and a dropped key would hold every batch until the next `lokr unlock`.
//!
//! [`KeyStore::freeze`] runs before the machine sleeps: it drops every key like `lock --all` and
//! keeps the store frozen until [`KeyStore::thaw`] at wake. While frozen, an insert fails, a key
//! read finds nothing and a probe has no candidates, so nothing already running (an unlock past its
//! checks, a save resolving its next key) can cache or use a key across the sleep.
//!
//! A drop does not touch sevenz-rust2's cached derived key: any operation still running would
//! store it again. The [`crate::operation::Operation`] guard overwrites it when the last
//! operation ends.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use eyre::{Context, Result, bail, eyre};
use lokr_core::engine::ArchiveKey;
use secrecy::{ExposeSecret, SecretBox};
use zeroize::Zeroizing;

use crate::checkout::clock::{Clock, SystemClock};

/// Lock the pages under `bytes` into RAM.
pub type PageLock = fn(&[u8]) -> io::Result<()>;

/// Production [`PageLock`]: `mlock` through `region`, guard deliberately kept forever (see the
/// module docs).
pub fn region_page_lock(bytes: &[u8]) -> io::Result<()> {
    let guard = region::lock(bytes.as_ptr(), bytes.len()).map_err(io::Error::other)?;
    std::mem::forget(guard);
    Ok(())
}

/// One cached password and when it was last used.
struct Cached {
    secret: SecretBox<[u8]>,
    last_used: SystemTime,
}

pub struct KeyStore {
    keys: BTreeMap<PathBuf, Cached>,
    /// Identities `lock` marked: never probed, cleared only by an unlock.
    locked: BTreeSet<PathBuf>,
    /// Bumped by every `lock`.
    generation: u64,
    /// Per identity, bumped by every change to its key and by a rekey of its archive. An identity
    /// never changed reads 0.
    versions: BTreeMap<PathBuf, u64>,
    page_lock: PageLock,
    clock: Arc<dyn Clock>,
    /// Set by `freeze` before a sleep, cleared by `thaw` at wake.
    frozen: bool,
    /// Archives of started watchers: their keys never idle out. Holds no key material.
    watched: BTreeSet<PathBuf>,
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
            .field("locked", &self.locked)
            .field("generation", &self.generation)
            .field("versions", &self.versions)
            .field("frozen", &self.frozen)
            .field("watched", &self.watched)
            .field("keys", &format_args!("<redacted>"))
            .finish()
    }
}

impl KeyStore {
    pub fn with_page_lock(page_lock: PageLock) -> Self {
        Self {
            keys: BTreeMap::new(),
            locked: BTreeSet::new(),
            generation: 0,
            versions: BTreeMap::new(),
            page_lock,
            clock: Arc::new(SystemClock),
            frozen: false,
            watched: BTreeSet::new(),
        }
    }

    /// The clock last-use times and idle expiry read.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Cache `password` for the archive identity `archive`, replacing any previous key. If the
    /// pages cannot be locked, the copy is zeroed and nothing is cached. A frozen store caches
    /// nothing.
    pub fn insert(&mut self, archive: PathBuf, password: &str) -> Result<()> {
        if password.is_empty() {
            bail!("an archive password must not be empty");
        }
        self.refuse_if_frozen(&archive)?;
        let secret: SecretBox<[u8]> = SecretBox::new(Box::from(password.as_bytes()));
        (self.page_lock)(secret.expose_secret()).with_context(|| {
            format!(
                "cannot lock the key for {} in memory; nothing cached",
                archive.display()
            )
        })?;
        log::debug!("keystore: cached a key for {}", archive.display());
        self.bump_version(&archive);
        let last_used = self.clock.now();
        self.keys.insert(archive, Cached { secret, last_used });
        Ok(())
    }

    /// The key version of `archive`: see the module docs.
    pub fn key_version(&self, archive: &Path) -> u64 {
        self.versions.get(archive).copied().unwrap_or(0)
    }

    /// `passwd` published a rekey of `archive`: a password checked against the archive before it
    /// is stale, so bump the key version whether or not a key is cached.
    pub fn rekeyed(&mut self, archive: &Path) {
        self.bump_version(archive);
        log::debug!(
            "keystore: {} was rekeyed, key version {}",
            archive.display(),
            self.key_version(archive)
        );
    }

    fn bump_version(&mut self, archive: &Path) {
        let version = self.versions.entry(archive.to_path_buf()).or_insert(0);
        *version = version.wrapping_add(1);
    }

    /// The engine key for `archive`, if one is cached. A read is a use: it restarts the key's idle
    /// clock. A frozen store holds no key, so the read finds none.
    pub fn key(&mut self, archive: &Path) -> Result<Option<ArchiveKey>> {
        if self.frozen {
            return Ok(None);
        }
        let now = self.clock.now();
        let Some(cached) = self.keys.get_mut(archive) else {
            return Ok(None);
        };
        cached.last_used = now;
        secret_to_key(&cached.secret).map(Some)
    }

    /// Exempt `archive`'s key from [`KeyStore::expire_idle`] for the life of the daemon: its
    /// watcher runs until shutdown. A lock, a sleep or a screen lock still drops the key.
    pub fn keep_past_idle(&mut self, archive: PathBuf) {
        log::debug!("keystore: {} is watched; its key never idles out", archive.display());
        self.watched.insert(archive);
    }

    /// Drop every key unused for `idle_timeout`, except those of the archives in `pinned` (the
    /// archives of live checkouts) and of watched archives. A clock that went backwards counts as no idle time. Returns
    /// the dropped identities, sorted. No lock mark is set: a sibling with the same password may
    /// open the archive again by probing.
    pub fn expire_idle(&mut self, idle_timeout: Duration, pinned: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        let now = self.clock.now();
        let idle: Vec<PathBuf> = self
            .keys
            .iter()
            .filter(|(archive, cached)| {
                !pinned.contains(*archive)
                    && !self.watched.contains(*archive)
                    && now.duration_since(cached.last_used).unwrap_or(Duration::ZERO) >= idle_timeout
            })
            .map(|(archive, _)| archive.clone())
            .collect();
        for archive in &idle {
            self.keys.remove(archive);
            self.bump_version(archive);
        }
        if !idle.is_empty() {
            log::debug!("keystore: {} keys idle for {idle_timeout:?} dropped", idle.len());
        }
        idle
    }

    /// Whether a key is cached for `archive`. Reads no key material.
    pub fn has_key(&self, archive: &Path) -> bool {
        self.keys.contains_key(archive)
    }

    /// Cached archive identities, sorted. Names only, never key material.
    pub fn unlocked(&self) -> Vec<PathBuf> {
        self.keys.keys().cloned().collect()
    }

    /// Drop the key cached for `archive`, zeroing it. Returns whether one was cached.
    pub fn remove(&mut self, archive: &Path) -> bool {
        let removed = self.keys.remove(archive).is_some();
        if removed {
            self.bump_version(archive);
        }
        log::debug!("keystore: remove {}: removed={removed}", archive.display());
        removed
    }

    /// `lokr lock <archive>`: drop its key, if any, mark the identity locked and bump the
    /// generation. The mark holds whether or not a key was cached, so no sibling's key can re-open
    /// it by probing. Returns whether a key was dropped.
    pub fn lock(&mut self, archive: &Path) -> bool {
        let dropped = self.remove(archive);
        if !dropped {
            self.bump_version(archive);
        }
        self.locked.insert(archive.to_path_buf());
        self.generation += 1;
        log::debug!(
            "keystore: locked {} (dropped a key: {dropped}), generation {}",
            archive.display(),
            self.generation
        );
        dropped
    }

    /// `lokr lock --all`: drop every key, mark every identity dropped, bump the generation.
    /// Returns the dropped identities, sorted.
    pub fn lock_all(&mut self) -> Vec<PathBuf> {
        let dropped: Vec<PathBuf> = std::mem::take(&mut self.keys).into_keys().collect();
        for archive in &dropped {
            self.bump_version(archive);
        }
        self.locked.extend(dropped.iter().cloned());
        self.generation += 1;
        log::debug!(
            "keystore: locked all: dropped {} keys, generation {}",
            dropped.len(),
            self.generation
        );
        dropped
    }

    /// Before a sleep: [`KeyStore::lock_all`], then refuse every insert and key read until
    /// [`KeyStore::thaw`]. Returns the dropped identities, sorted.
    pub fn freeze(&mut self) -> Vec<PathBuf> {
        let dropped = self.lock_all();
        self.frozen = true;
        log::info!("keystore: frozen, {} keys dropped", dropped.len());
        dropped
    }

    /// At wake: accept keys again. A key dropped by the freeze comes back only through a password.
    pub fn thaw(&mut self) {
        if self.frozen {
            self.frozen = false;
            log::info!("keystore: thawed");
        }
    }

    /// Whether [`KeyStore::freeze`] ran and no [`KeyStore::thaw`] since.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// The error a frozen store gives anything that would cache a key for `archive`.
    pub fn refuse_if_frozen(&self, archive: &Path) -> Result<()> {
        if self.frozen {
            bail!(
                "the machine is going to sleep, so no key for {} is cached; run lokr unlock after it wakes",
                lokr_core::display::shown(archive)
            );
        }
        Ok(())
    }

    /// Whether `lock` marked `archive` and no unlock has cleared it since.
    pub fn is_locked(&self, archive: &Path) -> bool {
        self.locked.contains(archive)
    }

    /// Clear `archive`'s lock mark: only an unlock calls this.
    pub fn clear_lock_mark(&mut self, archive: &Path) {
        if self.locked.remove(archive) {
            log::debug!("keystore: cleared the lock mark on {}", archive.display());
        }
    }

    /// How many locks have run. A probe reads it before probing and inserts only if it is unchanged.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// One copy of each distinct cached password, for probing an archive with no key. A frozen
    /// store has none.
    pub fn distinct_passwords(&self) -> Result<Vec<Zeroizing<String>>> {
        if self.frozen {
            return Ok(Vec::new());
        }
        let mut distinct: Vec<&[u8]> = Vec::new();
        for cached in self.keys.values() {
            let bytes = cached.secret.expose_secret();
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

    /// Staff-engineer audit (Phase 8): every change to an identity's key, and a rekey of its
    /// archive, moves its key version; another identity's never does, and a failed insert does
    /// not.
    #[test]
    fn key_version_moves_with_every_key_change_and_rekey() {
        let (a, b) = (Path::new("/a.7z"), Path::new("/b.7z"));
        let mut keys = KeyStore::default();
        assert_eq!(keys.key_version(a), 0);
        let mut last = 0;
        let mut moved = |keys: &KeyStore, what: &str| {
            let now = keys.key_version(a);
            assert!(now != last, "{what} left the version at {now}");
            last = now;
        };
        keys.insert(a.to_path_buf(), "pw-one").unwrap();
        moved(&keys, "insert");
        keys.rekeyed(a);
        moved(&keys, "rekeyed");
        assert!(keys.remove(a));
        moved(&keys, "remove");
        keys.lock(a);
        moved(&keys, "lock with no key");
        keys.insert(a.to_path_buf(), "pw-one").unwrap();
        moved(&keys, "insert");
        keys.lock_all();
        moved(&keys, "lock_all");
        assert!(!keys.remove(a));
        assert_eq!(keys.key_version(a), last, "a remove of nothing");
        assert_eq!(keys.key_version(b), 0, "another identity's version");

        let mut failing = KeyStore::with_page_lock(failing_lock);
        assert!(failing.insert(a.to_path_buf(), "pw-one").is_err());
        assert_eq!(failing.key_version(a), 0, "a failed insert");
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
    fn remove_drops_only_that_key() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/a.7z"), "same").unwrap();
        keys.insert(PathBuf::from("/b.7z"), "same").unwrap();
        assert!(keys.remove(Path::new("/a.7z")));
        assert!(!keys.remove(Path::new("/a.7z")), "a second remove finds nothing");
        assert_eq!(keys.unlocked(), vec![PathBuf::from("/b.7z")]);
        assert!(!keys.is_locked(Path::new("/a.7z")), "remove alone never marks");
    }

    #[test]
    fn lock_marks_even_without_a_key_and_bumps_the_generation() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/b.7z"), "same").unwrap();
        let before = keys.generation();
        assert!(!keys.lock(Path::new("/a.7z")), "nothing cached for a.7z");
        assert!(keys.is_locked(Path::new("/a.7z")));
        assert_eq!(keys.generation(), before + 1);
        assert_eq!(
            keys.unlocked(),
            vec![PathBuf::from("/b.7z")],
            "the sibling keeps its key"
        );
        assert!(!keys.is_locked(Path::new("/b.7z")));

        keys.insert(PathBuf::from("/a.7z"), "same").unwrap();
        assert!(keys.is_locked(Path::new("/a.7z")), "insert alone never clears the mark");
        assert!(keys.lock(Path::new("/a.7z")));
        assert_eq!(keys.generation(), before + 2);
        keys.clear_lock_mark(Path::new("/a.7z"));
        assert!(!keys.is_locked(Path::new("/a.7z")));
    }

    #[test]
    fn lock_all_drops_and_marks_every_key() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/a.7z"), "one").unwrap();
        keys.insert(PathBuf::from("/b.7z"), "two").unwrap();
        let dropped = keys.lock_all();
        assert_eq!(dropped, vec![PathBuf::from("/a.7z"), PathBuf::from("/b.7z")]);
        assert!(keys.unlocked().is_empty());
        assert!(keys.distinct_passwords().unwrap().is_empty());
        assert!(keys.is_locked(Path::new("/a.7z")) && keys.is_locked(Path::new("/b.7z")));
        assert!(
            !keys.is_locked(Path::new("/c.7z")),
            "only dropped identities are marked"
        );
        assert_eq!(keys.generation(), 1);
        assert!(keys.lock_all().is_empty(), "nothing left to lock");
        assert_eq!(keys.generation(), 2);
    }

    #[test]
    fn freeze_drops_every_key_and_refuses_inserts_until_thaw() {
        let mut keys = KeyStore::default();
        keys.insert(PathBuf::from("/a.7z"), "one").unwrap();
        keys.insert(PathBuf::from("/b.7z"), "two").unwrap();
        let before = keys.generation();
        assert!(!keys.is_frozen());

        let dropped = keys.freeze();
        assert_eq!(dropped, vec![PathBuf::from("/a.7z"), PathBuf::from("/b.7z")]);
        assert!(keys.is_frozen());
        assert!(keys.unlocked().is_empty());
        assert_eq!(keys.generation(), before + 1, "a freeze is a lock");
        let err = keys.insert(PathBuf::from("/c.7z"), "three").unwrap_err();
        assert!(format!("{err:#}").contains("the machine is going to sleep"), "{err:#}");
        assert!(keys.unlocked().is_empty(), "a frozen insert caches nothing");
        assert_eq!(keys.key_version(Path::new("/c.7z")), 0, "nor moves the version");
        assert!(keys.key(Path::new("/a.7z")).unwrap().is_none());
        assert!(keys.distinct_passwords().unwrap().is_empty());

        keys.thaw();
        assert!(!keys.is_frozen());
        assert!(keys.unlocked().is_empty(), "thaw brings no key back");
        keys.insert(PathBuf::from("/c.7z"), "three").unwrap();
        assert!(keys.key(Path::new("/c.7z")).unwrap().is_some());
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
