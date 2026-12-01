//! Checkouts: an archive decrypted to `$XDG_RUNTIME_DIR/lokr/checkouts/<id>/` (tmpfs) with its
//! manifest `<id>.json` beside it, until it expires or is checked in.
//!
//! - Reuse: one checkout per archive. A checkout of an archive that already has a live one
//!   returns that one, its expiry extended to the later of the two; see [`Checkouts::checkout`].
//! - Create: extract into a fresh 0700 dir, then write the manifest. A failed extract (a full
//!   tmpfs, say) removes the partial dir; the id is handed out only once the manifest exists, so a
//!   half checkout never exists. The archive lock is held from before the extract until the
//!   checkout is registered, so `rm`'s live-checkout check (under the same lock) sees either a
//!   registered checkout or none that has started.
//! - Settle (expiry and `checkin`): edited and new files are written back under the checkout
//!   collision rule; files the archive holds are unlinked; then the dir and the manifest are
//!   removed. With no key nothing is unlinked: `checkin` asks for the password. Deleted files
//!   shrink the archive only under `checkin --prune` ([`SettleMode::FinishPruning`]), and only
//!   while the archive is unchanged since the checkout and lokr itself removed no file from it;
//!   otherwise they are reported, still in the archive.
//! - Discard (expiry that cannot settle): no plaintext outlives its expiry. An expiry with no key
//!   cached, or whose settle fails, deletes the dir and the manifest, edits included
//!   ([`Checkouts::discard`]).
//! - Save (SIGTERM): edited and new files are written back, and the checkout stays.
//!
//! Every settle of one checkout holds that checkout's op lock, so a checkin, an expiry and the
//! shutdown save never interleave.

pub mod clock;
pub mod expiry;
pub mod manifest;
pub mod tree;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, SystemTime};

use eyre::{Context, Result, bail, eyre};
use lokr_core::display::shown;
use lokr_core::engine::{
    self, ArchiveKey, ArchiveStamp, ExtractHooks, LockDir, PathHook, Prune, Publish, WriteBackAction, WriteBackFile,
    WriteHooks,
};
use lokr_ipc::{CheckoutInfo, SavedAs};
use tokio::sync::Notify;

use self::clock::Clock;
use self::manifest::{Manifest, deadline, format_time, manifest_path};
use crate::instance::{prepare_lock_dir, prepare_runtime_dir};
use lokr_ipc::{CHECKOUT_ID_LEN, is_checkout_id};

/// How many write-back rounds a settle runs while files keep changing under it before it gives
/// up and keeps the checkout.
const SETTLE_ROUNDS: usize = 3;

/// How many random ids a create tries before giving up.
const ID_ATTEMPTS: usize = 16;

/// How long an expiry whose discard failed waits before the scheduler runs it again.
pub const ERROR_RETRY: Duration = Duration::from_secs(30);

/// What a settle is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleMode {
    /// Expiry or `checkin`: write back, then remove the checkout. Deleted files stay in the
    /// archive.
    Finish,
    /// `checkin --prune`: as [`SettleMode::Finish`], and the entries whose files are gone from the
    /// checkout are removed in the same write. Expiry and SIGTERM never use it.
    FinishPruning,
    /// SIGTERM: write back, keep the checkout.
    SaveOnly,
}

/// What a settle did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Written back (`written` files) and removed. `deleted` is what the checkout lost (a gone
    /// directory stands for its subtree); `pruned` counts the archive entries
    /// [`SettleMode::FinishPruning`] removed for them, and is 0 otherwise. `deleted_unknown`: files
    /// were missing, but lokr had removed unchanged files from the checkout itself, so it cannot
    /// tell the user's deletions from its own; `deleted` is then empty rather than a guess.
    CheckedIn {
        written: u32,
        saved_as: Vec<SavedAs>,
        deleted: BTreeSet<String>,
        deleted_unknown: bool,
        pruned: usize,
    },
    /// No key and something to write back or prune (`unsaved` edited or new files): nothing was
    /// touched.
    NoKey { unsaved: usize },
    /// [`SettleMode::SaveOnly`]: written back, kept.
    Saved { written: u32 },
    /// Removed by another settle while this one waited.
    Gone,
}

/// How an expiry attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    /// Checked in, discarded, or nothing was left to do.
    Done,
    /// The discard failed: it runs again on the scheduler after [`ERROR_RETRY`].
    Failed,
}

/// Where a checkout id stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Live {
        archive: PathBuf,
    },
    /// Checked in or expired during this daemon's life.
    Finished {
        archive: PathBuf,
    },
    Unknown,
}

struct Tracked {
    manifest: Manifest,
    op: Arc<Mutex<()>>,
    /// An expiry is running on a worker.
    in_flight: bool,
    /// An expiry's discard failed; the scheduler runs it again at this time.
    retry_at: Option<SystemTime>,
}

#[derive(Default)]
struct State {
    live: BTreeMap<String, Tracked>,
    /// Checkouts finished during this daemon's life, with their archive.
    finished: BTreeMap<String, PathBuf>,
    /// Archives whose checkout resolved its key and has not registered yet (or failed), with how
    /// many: a long extract keeps its key past the idle timeout.
    starting: BTreeMap<PathBuf, usize>,
}

/// Holds an archive in [`State::starting`] while a checkout of it extracts.
struct Starting<'a> {
    checkouts: &'a Checkouts,
    archive: PathBuf,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        let mut state = self
            .checkouts
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = state.starting.get_mut(&self.archive) {
            *count -= 1;
            if *count == 0 {
                state.starting.remove(&self.archive);
            }
        }
    }
}

/// Test-only failure injection for checkouts. Production passes [`CheckoutSeams::none`].
#[derive(Default)]
pub struct CheckoutSeams {
    pub extract: ExtractHooks,
    /// Runs on the checkout dir after the extract, before the manifest is written and the
    /// checkout registered, with the archive lock held. A test pauses here; an error fails the
    /// create.
    pub before_track: Option<PathHook>,
    /// Runs on the archive in an expiry, after the checkout's lookup, before its key is resolved.
    /// A test pauses here; an error fails the expiry attempt, which retries.
    pub before_expiry_key: Option<PathHook>,
    /// The write-back's hooks: a test fails a publish's durability here.
    pub write: WriteHooks,
}

impl fmt::Debug for CheckoutSeams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckoutSeams")
            .field("extract", &self.extract)
            .field("before_track", &self.before_track.is_some())
            .field("before_expiry_key", &self.before_expiry_key.is_some())
            .field("write", &self.write)
            .finish()
    }
}

impl CheckoutSeams {
    pub fn none() -> Self {
        Self::default()
    }
}

pub struct Checkouts {
    root: PathBuf,
    /// lokr's runtime dir: the per-archive write locks live in its `locks` dir.
    runtime_dir: PathBuf,
    own_uid: u32,
    clock: Arc<dyn Clock>,
    default_duration: Duration,
    seams: CheckoutSeams,
    state: Mutex<State>,
    wake: Notify,
}

impl Checkouts {
    /// `root` is `$XDG_RUNTIME_DIR/lokr/checkouts` and `runtime_dir` is `$XDG_RUNTIME_DIR/lokr`;
    /// the checkouts dir and the lock dir are created on first use.
    pub fn new(
        root: PathBuf,
        runtime_dir: PathBuf,
        own_uid: u32,
        clock: Arc<dyn Clock>,
        default_duration: Duration,
    ) -> Self {
        Self {
            root,
            runtime_dir,
            own_uid,
            clock,
            default_duration,
            seams: CheckoutSeams::none(),
            state: Mutex::new(State::default()),
            wake: Notify::new(),
        }
    }

    pub fn with_seams(mut self, seams: CheckoutSeams) -> Self {
        self.seams = seams;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dir_of(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub fn now(&self) -> SystemTime {
        self.clock.now()
    }

    fn state(&self) -> Result<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| eyre!("checkout state lock poisoned"))
    }

    /// `--for`, else the configured default. Zero is refused.
    pub fn duration(&self, requested: Option<&str>) -> Result<Duration> {
        let duration = match requested {
            Some(text) => humantime::parse_duration(text)
                .map_err(|_| eyre!("bad duration {text:?}: use a number and a unit, like 30m, 2h or 1h 30m"))?,
            None => self.default_duration,
        };
        if duration.is_zero() {
            bail!("a checkout duration must be longer than zero");
        }
        Ok(duration)
    }

    fn ensure_root(&self) -> Result<()> {
        prepare_runtime_dir(&self.root, self.own_uid)
    }

    /// The per-archive write locks' dir, created when missing.
    pub fn locks(&self) -> Result<LockDir> {
        prepare_lock_dir(&self.runtime_dir, self.own_uid)
    }

    /// Hand out a checkout of `archive` (an archive identity) that lives at least `duration` from
    /// now. A live checkout of the archive (not expired, not being settled,
    /// its dir and manifest on disk: `is_reusable` and `on_disk`) is reused and its expiry extended
    /// to the later of its current one and now + `duration`; otherwise the archive is decrypted
    /// into a new checkout. The duration is checked first, so one out of range fails before any
    /// plaintext exists.
    ///
    /// One lock order, settlement's: the checkout's op lock, then the archive lock. Each round
    /// searches with no lock held:
    /// - A candidate: take its op lock (so no settle of it runs), then the archive lock, then
    ///   re-check and extend it. If it stopped being live meanwhile, the round ends and the search
    ///   runs again; a new checkout is never made on that path, so two requests that waited on
    ///   the same candidate end on one checkout.
    /// - No candidate: take the archive lock and search again under it. Nothing found: create.
    ///   A checkout registered meanwhile is reused only if its op lock is free at once
    ///   (`try_lock`, so the order is never inverted into a wait). If its op lock is held (a
    ///   settle, or another request waiting for this archive lock), the archive lock is released
    ///   and the round runs again, so that request gets the lock and the next round waits on the
    ///   op lock like any candidate.
    ///
    /// The archive lock is held from before an extract until the checkout is registered, and a
    /// deadline counts from when the lock is held, so time spent waiting behind another write is
    /// not taken from the checkout. The archive's key is pinned against idle expiry from entry
    /// until this returns ([`Checkouts::live_archives`]).
    pub fn checkout(&self, archive: &Path, key: &ArchiveKey, duration: Duration) -> Result<Manifest> {
        log::debug!("checkout: {} for {duration:?}", archive.display());
        deadline(self.clock.now(), duration)?;
        let starting = self.start(archive)?;
        let created = self.checkout_pinned(archive, key, duration);
        drop(starting);
        created
    }

    fn checkout_pinned(&self, archive: &Path, key: &ArchiveKey, duration: Duration) -> Result<Manifest> {
        self.ensure_root()?;
        let locks = self.locks()?;
        let mut round = 0u64;
        loop {
            round += 1;
            let handed = match self.reusable(archive)? {
                Some((id, op)) => {
                    let held = op.lock().map_err(|_| eyre!("checkout {id} op lock poisoned"))?;
                    let handed =
                        engine::with_archive_lock(&locks, archive, || Ok(self.extend_if_reusable(&id, duration)))?;
                    drop(held);
                    handed?
                }
                None => engine::with_archive_lock(&locks, archive, || {
                    Ok(self.reuse_unheld_or_create(archive, key, duration))
                })??,
            };
            match handed {
                Some(manifest) => return Ok(manifest),
                None => log::debug!("checkout: round {round} handed out nothing; searching again"),
            }
        }
    }

    /// Pin `archive`'s key against idle expiry until the returned guard drops.
    fn start(&self, archive: &Path) -> Result<Starting<'_>> {
        *self.state()?.starting.entry(archive.to_path_buf()).or_insert(0) += 1;
        Ok(Starting {
            checkouts: self,
            archive: archive.to_path_buf(),
        })
    }

    /// Under the archive lock with no op lock held: reuse a live checkout whose op lock is free at
    /// once, else create a new one when there is none. `None` when a live checkout exists but
    /// could not be reused here: the caller releases the archive lock and searches again.
    fn reuse_unheld_or_create(&self, archive: &Path, key: &ArchiveKey, duration: Duration) -> Result<Option<Manifest>> {
        let Some((id, op)) = self.reusable(archive)? else {
            return self.create_locked(archive, key, duration).map(Some);
        };
        match op.try_lock() {
            Ok(held) => {
                let extended = self.extend_if_reusable(&id, duration)?;
                drop(held);
                Ok(extended)
            }
            Err(TryLockError::WouldBlock) => {
                log::info!(
                    "checkout: checkout {id} of {} is held by another operation; releasing the archive lock to wait for it",
                    archive.display()
                );
                Ok(None)
            }
            Err(TryLockError::Poisoned(_)) => bail!("checkout {id} op lock poisoned"),
        }
    }

    /// The live checkout of `archive` that expires last, with its op lock, if any.
    fn reusable(&self, archive: &Path) -> Result<Option<(String, Arc<Mutex<()>>)>> {
        let now = self.clock.now();
        Ok(self
            .state()?
            .live
            .values()
            .filter(|t| t.manifest.archive == archive && is_reusable(t, now) && self.on_disk(&t.manifest.id))
            .max_by_key(|t| t.manifest.expires_at)
            .map(|t| (t.manifest.id.clone(), Arc::clone(&t.op))))
    }

    /// Whether checkout `id`'s dir and manifest are both on disk. One moved or deleted by hand is
    /// not live: handing it out would name a dir that is gone.
    fn on_disk(&self, id: &str) -> bool {
        let dir = self.dir_of(id);
        let manifest = manifest_path(&self.root, id);
        let present = dir.is_dir() && manifest.is_file();
        if !present {
            log::warn!(
                "checkout: checkout {id} is missing on disk (dir {} {}, manifest {} {}); not reusing it",
                dir.display(),
                if dir.is_dir() { "present" } else { "missing" },
                manifest.display(),
                if manifest.is_file() { "present" } else { "missing" }
            );
        }
        present
    }

    /// If checkout `id` is still live (its dir and manifest on disk included), extend its expiry to
    /// the later of its current one and now + `duration`, save the manifest, and return it. Runs
    /// with the state lock held throughout, so the scheduler cannot take it as due between the
    /// check and the extension. The caller holds the checkout's op lock, so no settle removes the
    /// dir between the disk check and the hand-out.
    fn extend_if_reusable(&self, id: &str, duration: Duration) -> Result<Option<Manifest>> {
        let now = self.clock.now();
        let asked = deadline(now, duration)?;
        let mut state = self.state()?;
        let Some(tracked) = state.live.get_mut(id) else {
            return Ok(None);
        };
        if !is_reusable(tracked, now) {
            log::info!("checkout: checkout {id} is no longer live; searching again");
            return Ok(None);
        }
        if !self.on_disk(id) {
            return Ok(None);
        }
        if asked > tracked.manifest.expires_at {
            let mut manifest = tracked.manifest.clone();
            manifest.expires_at = asked;
            manifest.save(&self.root)?;
            tracked.manifest = manifest;
        }
        log::info!(
            "checkout: reusing checkout {id} of {}, expires {}",
            tracked.manifest.archive.display(),
            format_time(tracked.manifest.expires_at)
        );
        Ok(Some(tracked.manifest.clone()))
    }

    /// Decrypt `archive` into a new checkout, while holding the archive lock.
    fn create_locked(&self, archive: &Path, key: &ArchiveKey, duration: Duration) -> Result<Manifest> {
        let expires_at = deadline(self.clock.now(), duration)?;
        let (id, dir) = self.make_dir()?;
        let made = (|| -> Result<Manifest> {
            let extracted = engine::extract(archive, key, &dir, &self.seams.extract)?;
            if let Some(hook) = &self.seams.before_track {
                hook(&dir).with_context(|| format!("checkout seam before-track on {}", dir.display()))?;
            }
            let manifest = Manifest {
                id: id.clone(),
                archive: archive.to_path_buf(),
                expires_at,
                entries: extracted.files,
                archive_stamp: Some(extracted.stamp),
                lokr_unlinked: false,
                publish_unconfirmed: false,
            };
            manifest.save(&self.root)?;
            Ok(manifest)
        })();
        let manifest = match made {
            Ok(manifest) => manifest,
            Err(e) => {
                let outcome = match fs::remove_dir_all(&dir) {
                    Ok(()) => {
                        log::warn!("create: checkout {id} failed; removed {}", dir.display());
                        "nothing was left behind".to_string()
                    }
                    Err(rm) => {
                        log::error!("create: checkout {id} failed and {} remains: {rm}", dir.display());
                        format!(
                            "its partial plaintext dir {} could not be removed ({rm}); remove it by hand",
                            shown(&dir)
                        )
                    }
                };
                return Err(e.wrap_err(format!("checkout of {} failed; {outcome}", shown(archive))));
            }
        };
        log::info!(
            "create: checkout {id} of {} expires {} ({} files)",
            archive.display(),
            format_time(manifest.expires_at),
            manifest.entries.len()
        );
        self.track(manifest.clone())?;
        Ok(manifest)
    }

    fn make_dir(&self) -> Result<(String, PathBuf)> {
        for _ in 0..ID_ATTEMPTS {
            let id = random_id()?;
            let dir = self.dir_of(&id);
            if manifest_path(&self.root, &id).exists() {
                continue;
            }
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok((id, dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).with_context(|| format!("cannot create {}", dir.display())),
            }
        }
        bail!("no free checkout id after {ID_ATTEMPTS} tries")
    }

    fn track(&self, manifest: Manifest) -> Result<()> {
        let id = manifest.id.clone();
        self.state()?.live.insert(
            id,
            Tracked {
                manifest,
                op: Arc::new(Mutex::new(())),
                in_flight: false,
                retry_at: None,
            },
        );
        self.wake.notify_one();
        Ok(())
    }

    /// Daemon start: pick up every manifest left by an earlier daemon. Its timer runs again; an
    /// overdue one expires on the scheduler's first tick. A dir with no manifest is an extract
    /// that never finished (its id was never handed out): removed. A manifest with no dir is a
    /// settle that removed the dir but not yet the manifest: removed. An unreadable manifest has
    /// no expiry to keep its plaintext until: removed with its dir. Returns how many checkouts were picked up.
    pub fn recover(&self) -> Result<usize> {
        match fs::symlink_metadata(&self.root) {
            Ok(_) => self.ensure_root()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).with_context(|| format!("cannot stat {}", self.root.display())),
        }
        let mut recovered = 0;
        // Sorted, so a checkout dir `<id>` comes before its manifest `<id>.json`: the dir is kept
        // while its manifest exists, and an unreadable manifest then removes both. In `read_dir`
        // order the manifest could go first, and the dir's turn would find it already removed.
        let mut paths = Vec::new();
        for entry in fs::read_dir(&self.root).with_context(|| format!("cannot list {}", self.root.display()))? {
            paths.push(
                entry
                    .with_context(|| format!("cannot list {}", self.root.display()))?
                    .path(),
            );
        }
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                log::warn!("recover: ignoring {}", path.display());
                continue;
            };
            if let Some(id) = manifest::id_of_manifest_name(name) {
                if !self.dir_of(id).is_dir() {
                    log::warn!("recover: checkout {id} has a manifest but no dir; removing the manifest");
                    fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
                    continue;
                }
                match Manifest::load(&path) {
                    Ok(manifest) => {
                        log::info!(
                            "recover: checkout {id} of {} expires {}",
                            manifest.archive.display(),
                            format_time(manifest.expires_at)
                        );
                        self.track(manifest)?;
                        recovered += 1;
                    }
                    Err(e) => {
                        log::error!(
                            "recover: checkout {id} has an unreadable manifest, so it can never be written back or expire; deleting it, edits included: {e:#}"
                        );
                        remove_tree(&self.dir_of(id))?;
                        fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
                    }
                }
            } else if is_checkout_id(name) {
                if !manifest_path(&self.root, name).exists() {
                    log::warn!(
                        "recover: checkout dir {name} has no manifest (an extract that never finished); removing it"
                    );
                    fs::remove_dir_all(&path).with_context(|| format!("cannot remove {}", path.display()))?;
                }
            } else if manifest::id_of_temp_name(name).is_some() {
                log::warn!("recover: removing stale manifest temp {}", path.display());
                fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
            } else {
                log::warn!("recover: ignoring {}", path.display());
            }
        }
        Ok(recovered)
    }

    pub fn lookup(&self, id: &str) -> Result<Lookup> {
        let state = self.state()?;
        Ok(match state.live.get(id) {
            Some(tracked) => Lookup::Live {
                archive: tracked.manifest.archive.clone(),
            },
            None => match state.finished.get(id) {
                Some(archive) => Lookup::Finished {
                    archive: archive.clone(),
                },
                None => Lookup::Unknown,
            },
        })
    }

    /// Whether checkout `id` holds edited or new files. An unreadable checkout counts as edited.
    pub fn has_unsaved(&self, id: &str) -> Result<bool> {
        let Some(saved) = self.state()?.live.get(id).map(|t| t.manifest.entries.clone()) else {
            return Ok(false);
        };
        Ok(match tree::scan(&self.dir_of(id), &saved) {
            Ok(files) => !tree::unsaved(&files, &saved).is_empty(),
            Err(e) => {
                log::warn!("has_unsaved: checkout {id}: {e:#}");
                true
            }
        })
    }

    /// Whether `checkin` of checkout `id` needs a key: it holds edited or new files, an earlier
    /// write-back's durability is not confirmed yet, or `prune` is set and it lost files. A prune that would be refused ([`check_prunable`]) is refused here,
    /// before any password is asked for. An unreadable checkout needs a key.
    pub fn needs_key(&self, id: &str, prune: bool) -> Result<bool> {
        let Some(manifest) = self.state()?.live.get(id).map(|t| t.manifest.clone()) else {
            return Ok(false);
        };
        let dir = self.dir_of(id);
        let files = match tree::scan(&dir, &manifest.entries) {
            Ok(files) => files,
            Err(e) => {
                log::warn!("needs_key: checkout {id}: {e:#}");
                return Ok(true);
            }
        };
        if prune && !tree::lost(&dir, &files, &manifest.entries)?.is_empty() {
            check_prunable(&manifest)?;
            return Ok(true);
        }
        Ok(manifest.publish_unconfirmed || !tree::unsaved(&files, &manifest.entries).is_empty())
    }

    /// Ids of the live checkouts of `archive` (an archive identity), sorted.
    pub fn live_of(&self, archive: &Path) -> Result<Vec<String>> {
        Ok(self
            .state()?
            .live
            .values()
            .filter(|t| t.manifest.archive == archive)
            .map(|t| t.manifest.id.clone())
            .collect())
    }

    /// Ids of the tracked checkouts of `archive` that `checkin <archive>` may name: every one whose
    /// dir and manifest are on disk, sorted. One that expired and is still being settled counts;
    /// one moved or deleted by hand does not, so it never makes a fresh checkout beside it ambiguous.
    pub fn checkin_candidates(&self, archive: &Path) -> Result<Vec<String>> {
        Ok(self
            .live_of(archive)?
            .into_iter()
            .filter(|id| self.on_disk(id))
            .collect())
    }

    /// One line per live checkout, for `lokr status`. Hashes the checkout files: run it on a
    /// worker.
    pub fn status(&self) -> Result<Vec<CheckoutInfo>> {
        let live: Vec<(String, PathBuf, SystemTime)> = self
            .state()?
            .live
            .values()
            .map(|t| (t.manifest.id.clone(), t.manifest.archive.clone(), t.manifest.expires_at))
            .collect();
        let mut infos = Vec::with_capacity(live.len());
        for (id, archive, expires_at) in live {
            infos.push(CheckoutInfo {
                unsaved_edits: self.has_unsaved(&id)?,
                id,
                archive: archive.display().to_string(),
                expires_at: format_time(expires_at),
                fix: None,
            });
        }
        Ok(infos)
    }

    /// Settle checkout `id`; see [`SettleMode`]. Blocking: run it on a worker.
    pub fn settle(&self, id: &str, key: Option<&ArchiveKey>, mode: SettleMode) -> Result<Settled> {
        let Some(op) = self.state()?.live.get(id).map(|t| Arc::clone(&t.op)) else {
            return Ok(Settled::Gone);
        };
        let held = op.lock().map_err(|_| eyre!("checkout {id} op lock poisoned"))?;
        let settled = self.settle_locked(id, key, mode);
        drop(held);
        settled
    }

    /// [`Checkouts::settle`] while holding the checkout's op lock.
    ///
    /// What the checkout lost is taken in the first round, before lokr itself unlinks anything.
    /// Under [`SettleMode::FinishPruning`] it is checked ([`check_prunable`]) and handed to the
    /// write-back, which removes it only while the archive carries the manifest's stamp.
    fn settle_locked(&self, id: &str, key: Option<&ArchiveKey>, mode: SettleMode) -> Result<Settled> {
        let Some(mut manifest) = self.state()?.live.get(id).map(|t| t.manifest.clone()) else {
            return Ok(Settled::Gone);
        };
        log::debug!("settle: checkout {id} {mode:?}, key {}", key.is_some());
        let dir = self.dir_of(id);
        let mut written = 0u32;
        let mut saved_as = Vec::new();
        let mut deleted = BTreeSet::new();
        let mut deleted_unknown = false;
        let mut pruned = 0usize;
        for round in 1..=SETTLE_ROUNDS {
            let files = tree::scan(&dir, &manifest.entries)?;
            let prune = if round == 1 {
                deleted = tree::lost(&dir, &files, &manifest.entries)?;
                let prune = match mode {
                    SettleMode::FinishPruning if !deleted.is_empty() => Some(Prune {
                        names: deleted.clone(),
                        at_checkout: check_prunable(&manifest)?,
                    }),
                    _ => None,
                };
                if manifest.lokr_unlinked && !deleted.is_empty() {
                    log::info!(
                        "settle: checkout {id} misses {} names, but lokr removed files from it itself; naming none",
                        deleted.len()
                    );
                    deleted.clear();
                    deleted_unknown = true;
                }
                prune
            } else {
                None
            };
            let unsaved: Vec<WriteBackFile> = tree::unsaved(&files, &manifest.entries)
                .into_iter()
                .map(|file| WriteBackFile {
                    name: file.name.clone(),
                    path: file.path.clone(),
                    at_checkout: manifest.entries.get(&file.name).copied(),
                    sha256: file.sha256,
                })
                .collect();
            if !unsaved.is_empty() || prune.is_some() || manifest.publish_unconfirmed {
                let Some(key) = key else {
                    return Ok(Settled::NoKey { unsaved: unsaved.len() });
                };
                let report = engine::write_back(
                    &manifest.archive,
                    key,
                    unsaved,
                    prune.as_ref(),
                    &self.locks()?,
                    &self.seams.write,
                )?;
                if report.stamp_before.is_some() && report.stamp_before == manifest.archive_stamp {
                    manifest.archive_stamp = report.stamp_after;
                }
                if let Some(prune) = &prune {
                    pruned += report.pruned.len();
                    manifest.entries.retain(|name, _| !prune.covers(name));
                }
                if let Some(Publish::PublishedUncertain { error }) = &report.publish {
                    manifest.publish_unconfirmed = true;
                    self.save_manifest(id, &manifest)?;
                    bail!("archive written, durability not confirmed: {error}; checkout {id} is kept");
                }
                manifest.publish_unconfirmed = false;
                for item in report.items {
                    match &item.action {
                        WriteBackAction::AlreadyThere { .. } => {}
                        WriteBackAction::KeptBoth { saved_as: as_name } => {
                            written += 1;
                            saved_as.push(SavedAs {
                                name: item.name.clone(),
                                saved_as: as_name.clone(),
                            });
                        }
                        WriteBackAction::Replaced | WriteBackAction::Inserted => written += 1,
                    }
                    manifest.entries.insert(item.name, item.archived);
                }
                self.save_manifest(id, &manifest)?;
            }
            if mode == SettleMode::SaveOnly {
                log::info!("settle: checkout {id} saved {written} files and is kept");
                return Ok(Settled::Saved { written });
            }
            self.mark_unlinked(id, &mut manifest)?;
            tree::unlink_saved(&dir, &manifest.entries)?;
            if tree::remove_if_settled(&dir)? {
                let path = manifest_path(&self.root, id);
                fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
                let mut state = self.state()?;
                state.live.remove(id);
                state.finished.insert(id.to_string(), manifest.archive.clone());
                log::info!(
                    "settle: checkout {id} checked in, {written} files written back, {} deleted, {pruned} entries pruned",
                    deleted.len()
                );
                return Ok(Settled::CheckedIn {
                    written,
                    saved_as,
                    deleted,
                    deleted_unknown,
                    pruned,
                });
            }
            log::warn!("settle: checkout {id} changed during round {round}; going again");
        }
        bail!("checkout {id} kept changing during checkin; it is kept")
    }

    /// Save checkout `id`'s manifest and track the saved one.
    fn save_manifest(&self, id: &str, manifest: &Manifest) -> Result<()> {
        manifest.save(&self.root)?;
        if let Some(tracked) = self.state()?.live.get_mut(id) {
            tracked.manifest = manifest.clone();
        }
        Ok(())
    }

    /// Record, durably and before lokr unlinks anything from checkout `id`'s dir, that lokr itself
    /// removed files from it: from then on a missing file may be lokr's doing, so prune refuses.
    fn mark_unlinked(&self, id: &str, manifest: &mut Manifest) -> Result<()> {
        if manifest.lokr_unlinked {
            return Ok(());
        }
        manifest.lokr_unlinked = true;
        self.save_manifest(id, manifest)?;
        log::debug!("mark_unlinked: checkout {id}");
        Ok(())
    }

    /// Ids due for expiry now, marked in flight, plus the next deadline after them. A checkout is
    /// due at its expiry, or at its retry time after a failed discard, whichever is later.
    pub fn take_due(&self) -> Result<(Vec<String>, Option<SystemTime>)> {
        let now = self.clock.now();
        let mut state = self.state()?;
        let mut due = Vec::new();
        let mut next: Option<SystemTime> = None;
        for (id, tracked) in state.live.iter_mut() {
            if tracked.in_flight {
                continue;
            }
            let due_at = tracked.retry_at.map_or(tracked.manifest.expires_at, |retry| {
                retry.max(tracked.manifest.expires_at)
            });
            if due_at <= now {
                tracked.in_flight = true;
                tracked.retry_at = None;
                due.push(id.clone());
            } else {
                next = Some(next.map_or(due_at, |n| n.min(due_at)));
            }
        }
        Ok((due, next))
    }

    /// An expiry attempt ended. [`Attempt::Failed`] runs again after [`ERROR_RETRY`].
    pub fn attempt_done(&self, id: &str, attempt: Attempt) -> Result<()> {
        let now = self.clock.now();
        let mut state = self.state()?;
        let Some(tracked) = state.live.get_mut(id) else {
            return Ok(());
        };
        tracked.in_flight = false;
        if attempt == Attempt::Failed {
            tracked.retry_at = Some(now + ERROR_RETRY);
            self.wake.notify_one();
        }
        Ok(())
    }

    /// Delete checkout `id`'s dir and manifest, edited and new files included, and forget it.
    /// Expiry's answer when it cannot settle: no key cached, or a settle that failed. Returns how
    /// many edited or new files were lost (a dir it cannot scan counts as 0). Blocking.
    pub fn discard(&self, id: &str) -> Result<usize> {
        let Some(op) = self.state()?.live.get(id).map(|t| Arc::clone(&t.op)) else {
            return Ok(0);
        };
        let held = op.lock().map_err(|_| eyre!("checkout {id} op lock poisoned"))?;
        let Some(manifest) = self.state()?.live.get(id).map(|t| t.manifest.clone()) else {
            return Ok(0);
        };
        let dir = self.dir_of(id);
        let lost = match tree::scan(&dir, &manifest.entries) {
            Ok(files) => tree::unsaved(&files, &manifest.entries).len(),
            Err(e) => {
                log::warn!("discard: checkout {id}: cannot count its edits: {e:#}");
                0
            }
        };
        remove_tree(&dir)?;
        remove_file_if_present(&manifest_path(&self.root, id))?;
        let mut state = self.state()?;
        state.live.remove(id);
        state.finished.insert(id.to_string(), manifest.archive.clone());
        drop(state);
        drop(held);
        log::info!(
            "discard: checkout {id} of {} deleted, {lost} edited or new files lost",
            manifest.archive.display()
        );
        Ok(lost)
    }

    /// The archive identities with a live or starting checkout: the keys idle expiry must keep
    /// for their write-back (live) or their extract (starting).
    pub fn live_archives(&self) -> Result<BTreeSet<PathBuf>> {
        let state = self.state()?;
        Ok(state
            .live
            .values()
            .map(|t| t.manifest.archive.clone())
            .chain(state.starting.keys().cloned())
            .collect())
    }

    /// Ids of every live checkout.
    pub fn live_ids(&self) -> Result<Vec<String>> {
        Ok(self.state()?.live.keys().cloned().collect())
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.state()?.live.is_empty())
    }

    pub(crate) fn woken(&self) -> &Notify {
        &self.wake
    }
}

/// Why `checkin --prune` of this checkout must prune nothing, as an error, or the stamp the
/// write-back must find the archive at.
pub fn check_prunable(manifest: &Manifest) -> Result<ArchiveStamp> {
    if manifest.lokr_unlinked {
        bail!("lokr removed files from this checkout itself; pruned nothing");
    }
    manifest.archive_stamp.ok_or_else(|| {
        eyre!(
            "checkout {} was made by an older lokr that kept no record of {} at checkout; pruned nothing",
            manifest.id,
            shown(&manifest.archive)
        )
    })
}

/// A checkout `checkout` may hand out again: not expired, and no expiry in flight or due for a
/// retry. A settle in progress is excluded by its op lock.
fn is_reusable(tracked: &Tracked, now: SystemTime) -> bool {
    tracked.manifest.expires_at > now && !tracked.in_flight && tracked.retry_at.is_none()
}

/// `remove_dir_all`, with a dir already gone counted as removed.
fn remove_tree(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("cannot remove {}", dir.display())),
    }
}

/// `remove_file`, with a file already gone counted as removed.
fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("cannot remove {}", path.display())),
    }
}

/// 8 hex digits from the kernel's CSPRNG.
fn random_id() -> Result<String> {
    let mut bytes = [0u8; CHECKOUT_ID_LEN / 2];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("cannot read /dev/urandom")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests;
