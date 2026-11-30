//! One watcher's thread: turn notify events into candidates, check readiness on a short tick, and
//! hand each ready batch to `add`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eyre::{Result, eyre};
use lokr_core::engine::{ArchiveKey, ClashRule};
use lokr_ipc::{AddPath, WatchState};
use notify::event::{AccessKind, AccessMode, Flag, ModifyKind, RenameMode};
use notify::{Event, EventKind};

use super::{Pending, WatchSpec};
use crate::add::{self, AddOutcome};
use crate::custody::{self, KeyResolution};
use crate::instance::prepare_lock_dir;
use crate::keystore::KeyStore;
use crate::operation::Operation;
use crate::seams::{AddSeams, WatchSeams};

pub(super) enum Msg {
    Event(notify::Result<Event>),
    /// The watch's archive was unlocked: retry the batch held for its key.
    Flush,
    Stop,
}

pub(super) struct Worker {
    spec: WatchSpec,
    pub(super) pending: Pending,
    /// The batch last held for want of a key, or whose `add` failed. Its files stay pending, so
    /// `lokr status` counts them. It is not retried, nor warned about again, until a new file
    /// joins it, the archive is unlocked, or the archive's key changes (`passwd` caching the new
    /// key after the batch failed with the old one), so a failing batch never retries in a loop.
    pub(super) held: BTreeSet<PathBuf>,
    /// The archive's key version ([`KeyStore::key_version`]) when [`Worker::held`] was held;
    /// `None` when it could not be read.
    held_version: Option<u64>,
    /// Why the last key resolution failed, when it failed for a reason other than a missing key.
    /// Cleared by the next resolution that gets a key or finds none, and by an unlock.
    pub(super) key_error: Option<String>,
    /// What `lokr status` shows for this watcher; written by [`Worker::publish`].
    state: Arc<Mutex<WatchState>>,
    keys: Arc<Mutex<KeyStore>>,
    add_seams: Arc<AddSeams>,
    seams: WatchSeams,
    tick: Duration,
    last_tick: Option<Instant>,
}

impl Worker {
    pub(super) fn new(
        spec: WatchSpec,
        keys: Arc<Mutex<KeyStore>>,
        add_seams: Arc<AddSeams>,
        seams: WatchSeams,
        state: Arc<Mutex<WatchState>>,
    ) -> Self {
        Self {
            pending: Pending::new(spec.debounce),
            tick: spec.tick(),
            spec,
            held: BTreeSet::new(),
            held_version: None,
            key_error: None,
            state,
            keys,
            add_seams,
            seams,
            last_tick: None,
        }
    }

    fn dir(&self) -> std::path::Display<'_> {
        self.spec.dir.display()
    }

    /// Offer every candidate already in the directory.
    pub(super) fn startup_scan(&mut self) -> Result<()> {
        let found = self.rescan(Instant::now())?;
        log::info!("watch {}: startup scan found {found} files", self.dir());
        self.publish();
        Ok(())
    }

    /// Where this watcher stands now: a key error from the last resolution wins; otherwise
    /// whether a key is cached for the archive. Reads the key cache, never key material, and
    /// never probes.
    pub(super) fn current_state(&self) -> WatchState {
        let pending = u64::try_from(self.pending.len()).unwrap_or(u64::MAX);
        if let Some(message) = &self.key_error {
            return WatchState::KeyError {
                pending,
                message: message.clone(),
            };
        }
        match custody::lock_keys(&self.keys) {
            Ok(keys) if keys.has_key(&self.spec.archive) => WatchState::Watching { pending },
            Ok(_) => WatchState::WaitingForKey { pending },
            Err(e) => WatchState::KeyError {
                pending,
                message: format!("{e:#}"),
            },
        }
    }

    /// Write [`Worker::current_state`] where `lokr status` reads it.
    pub(super) fn publish(&self) {
        let state = self.current_state();
        log::trace!("watch {}: state {state:?}", self.dir());
        match self.state.lock() {
            Ok(mut shared) => *shared = state,
            Err(poisoned) => *poisoned.into_inner() = state,
        }
    }

    pub(super) fn run(mut self, rx: &Receiver<Msg>) {
        log::debug!("watch {}: worker running, tick {:?}", self.dir(), self.tick);
        loop {
            match rx.recv_timeout(self.tick) {
                Ok(Msg::Event(event)) => self.on_event(event),
                Ok(Msg::Flush) => self.flush(),
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.poll_rescan_seam();
            self.tick(Instant::now());
            self.publish();
        }
        log::debug!(
            "watch {}: worker stopped with {} pending",
            self.dir(),
            self.pending.len()
        );
    }

    /// The archive was unlocked: the held batch is retried on the next tick.
    pub(super) fn flush(&mut self) {
        log::info!(
            "watch {}: {} unlocked; retrying",
            self.dir(),
            self.spec.archive.display()
        );
        self.held.clear();
        self.key_error = None;
        self.last_tick = None;
    }

    pub(super) fn on_event(&mut self, event: notify::Result<Event>) {
        let now = Instant::now();
        let event = match event {
            Ok(event) => event,
            Err(e) => {
                log::error!("watch {}: watcher error: {e}", self.dir());
                return;
            }
        };
        log::trace!("watch {}: event {:?} {:?}", self.dir(), event.kind, event.paths);
        if event.need_rescan() {
            log::warn!("watch {}: events were lost; rescanning", self.dir());
            match self.rescan(now) {
                Ok(found) => log::info!("watch {}: rescan found {found} new files", self.dir()),
                Err(e) => log::error!("watch {}: rescan failed: {e:#}", self.dir()),
            }
            return;
        }
        match event.kind {
            EventKind::Access(AccessKind::Close(AccessMode::Write))
            | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                for path in event.paths {
                    self.offer(path, now);
                }
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                if let [from, to] = event.paths.as_slice() {
                    self.pending.forget(from);
                    self.offer(to.clone(), now);
                }
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::From)) | EventKind::Remove(_) => {
                for path in &event.paths {
                    self.pending.forget(path);
                }
            }
            _ => {}
        }
    }

    fn offer(&mut self, path: PathBuf, now: Instant) {
        match self.spec.snapshot(&path) {
            Some(snapshot) => self.pending.offer(path, snapshot, now),
            None => self.pending.forget(&path),
        }
    }

    /// Offer every candidate in the directory that is not pending yet. Returns how many.
    fn rescan(&mut self, now: Instant) -> Result<usize> {
        let mut found = 0;
        for (path, snapshot) in self.spec.scan()? {
            if self.pending.offer_scanned(path, snapshot, now) {
                found += 1;
            }
        }
        Ok(found)
    }

    /// The test seam: a trigger file stands in for notify's `Rescan` flag.
    fn poll_rescan_seam(&mut self) {
        let Some(trigger) = &self.seams.rescan else {
            return;
        };
        if std::fs::remove_file(trigger).is_ok() {
            log::warn!("watch {}: seam: injecting a Rescan event", self.dir());
            self.on_event(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        }
    }

    pub(super) fn tick(&mut self, now: Instant) {
        if self
            .last_tick
            .is_some_and(|last| now.saturating_duration_since(last) < self.tick)
        {
            return;
        }
        self.last_tick = Some(now);
        let spec = &self.spec;
        self.pending.refresh(now, |path| spec.snapshot(path));
        let ready = self.pending.ready(now);
        if ready.is_empty() {
            return;
        }
        if ready.is_subset(&self.held) {
            if self.key_version() == self.held_version {
                return;
            }
            log::info!(
                "watch {}: the key of {} changed; retrying the held batch",
                self.dir(),
                self.spec.archive.display()
            );
        }
        self.archive_batch(ready);
    }

    /// The archive's key version, or `None` when the key store cannot be read.
    fn key_version(&self) -> Option<u64> {
        custody::lock_keys(&self.keys)
            .ok()
            .map(|keys| keys.key_version(&self.spec.archive))
    }

    /// Hold `batch` against the key version read after its key resolution.
    fn hold(&mut self, batch: BTreeSet<PathBuf>, version: Option<u64>) {
        self.held = batch;
        self.held_version = version;
    }

    /// Archive one ready batch with one `add`, or hold it until the archive is unlocked.
    pub(super) fn archive_batch(&mut self, batch: BTreeSet<PathBuf>) {
        let label = format!("watch batch {}", self.spec.archive.display());
        Operation::run(label, || self.archive_batch_in_operation(batch));
    }

    fn archive_batch_in_operation(&mut self, batch: BTreeSet<PathBuf>) {
        let archive = self.spec.archive.clone();
        let resolved = custody::resolve_key(&self.keys, &archive);
        let version = self.key_version();
        let key = match resolved {
            Ok(KeyResolution::Ready(key)) => {
                self.key_error = None;
                key
            }
            Ok(KeyResolution::NeedPassword { .. }) => {
                self.key_error = None;
                log::warn!(
                    "watch {}: no key for {}; leaving {} files in place until `lokr unlock {}`",
                    self.dir(),
                    archive.display(),
                    batch.len(),
                    archive.display()
                );
                self.hold(batch, version);
                return;
            }
            Err(e) => {
                log::error!(
                    "watch {}: cannot get a key for {}: {e:#}; leaving {} files in place",
                    self.dir(),
                    archive.display(),
                    batch.len()
                );
                self.key_error = Some(format!("{e:#}"));
                self.hold(batch, version);
                return;
            }
        };
        self.held.clear();
        let names: Vec<String> = batch.iter().map(|p| file_name(p)).collect();
        log::info!(
            "watch {}: batch of {} into {}: {}",
            self.dir(),
            batch.len(),
            archive.display(),
            names.join(", ")
        );
        match self.add(&batch, &key) {
            Ok(outcome) => {
                for path in &batch {
                    self.pending.forget(path);
                }
                log::info!(
                    "watch {}: batch into {} done: added {}, replaced {}, unchanged {}, kept {}",
                    self.dir(),
                    archive.display(),
                    outcome.added,
                    outcome.replaced,
                    outcome.unchanged,
                    outcome.kept.len()
                );
                for named in &outcome.named {
                    if let Some(original) = &named.kept_both_of {
                        log::warn!(
                            "watch {}: {original} already held different bytes in {}; kept both, the new one as {}",
                            self.dir(),
                            archive.display(),
                            named.stored
                        );
                    }
                }
                for kept in outcome.kept {
                    log::warn!(
                        "watch {}: kept {} at {}: {}",
                        self.dir(),
                        kept.path.display(),
                        kept.left_at.display(),
                        kept.reason
                    );
                }
            }
            Err(e) => {
                log::error!(
                    "watch {}: batch into {} failed: {e:#}; its {} files stay where they are, pending, until a new file, an unlock or a key change",
                    self.dir(),
                    archive.display(),
                    batch.len()
                );
                self.hold(batch, version);
            }
        }
    }

    /// The same plan and write as `lokr add <archive> <file>...` run from the watch dir: each
    /// file is named by its file name. The watch never replaces: a file whose name the archive
    /// holds with other bytes is kept both ways.
    fn add(&self, batch: &BTreeSet<PathBuf>, key: &ArchiveKey) -> Result<AddOutcome> {
        let paths = batch
            .iter()
            .map(|path| {
                let absolute = path
                    .to_str()
                    .ok_or_else(|| eyre!("{} is not valid UTF-8", path.display()))?;
                Ok(AddPath {
                    path: absolute.to_string(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let cwd = self
            .spec
            .dir
            .to_str()
            .ok_or_else(|| eyre!("{} is not valid UTF-8", self.dir()))?;
        let plan = add::plan(&self.spec.archive, &paths, cwd, &self.spec.runtime_dir)?;
        let locks = prepare_lock_dir(&self.spec.runtime_dir, nix::unistd::getuid().as_raw())?;
        add::run(
            &self.spec.archive,
            key,
            plan,
            ClashRule::KeepBoth,
            &locks,
            &self.add_seams,
        )
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}
