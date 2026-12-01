//! Watch: one watcher per config `watch:` entry. Each archives the matching files that appear in
//! its directory, through the same `add` as `lokr add` (same rejections, dedupe and replace,
//! verified delete).
//!
//! - Events: notify with `EventKindMask::CORE | ACCESS_CLOSE`. A file closed after a write, or
//!   renamed into the directory, becomes a candidate. A create or a write alone does not: a file
//!   still open for writing is never offered by an event.
//! - Readiness ([`ready`]): a candidate is archived only when its inode, size and mtime are
//!   unchanged across the debounce quiet period, and the entry has had no new candidate for that
//!   long. The ready candidates are one batch, and one `add`.
//! - A startup scan, and a full rescan on notify's `Rescan` flag (an inotify queue overflow),
//!   offer files that had no event. They go through the same readiness rule.
//! - Never a candidate: any configured watch's archive (two watches on one folder never archive
//!   each other's archive), anything [`is_lokr_internal`] matches (the
//!   archive's temp and delete staging names), and anything under lokr's
//!   runtime dir (the checkouts, merge staging and locks). A watch path or a watch archive under lokr's runtime dir is
//!   refused outright.
//! - No key for the archive: the batch stays where it is, a warning is logged once per batch, and
//!   the next `Unlock` of that archive flushes it.
//! - A watch path that cannot be watched (missing, not a directory, a bad pattern, an archive
//!   whose parent is not the watch path) is logged as an error and skipped; the other watchers
//!   run, and `lokr status` shows it inactive with the reason.
//! - State: each running watcher's worker writes a [`WatchState`] into a shared slot after every
//!   loop turn (watching, waiting for a key, or a key error, each with its pending count), and
//!   `lokr status` reads that slot, never a startup snapshot.
//!
//! Only the watch directory's own entries are watched, not its subdirectories.

mod ready;
mod worker;

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use eyre::{Context, Result, bail, eyre};
use globset::{Glob, GlobSet, GlobSetBuilder};
use lokr_core::config::{WatchConfig, expand_home};
use lokr_core::display::shown;
use lokr_core::identity::archive_identity;
use lokr_core::names::is_lokr_internal;
use lokr_ipc::{WatchState, WatcherInfo};
use notify::{EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

pub use ready::{Pending, Snapshot};

use crate::custody;
use crate::destination::check_archive_destination;
use crate::keystore::KeyStore;
use crate::seams::{AddSeams, WatchSeams};
use worker::{Msg, Worker};

/// The shortest and the longest pause between readiness checks; in between it is a quarter of
/// the debounce.
const MIN_TICK: Duration = Duration::from_millis(10);
const MAX_TICK: Duration = Duration::from_millis(250);

/// One config entry, resolved and checked.
#[derive(Debug, Clone)]
pub struct WatchSpec {
    /// The watched directory, canonicalized: notify reports event paths under it.
    pub dir: PathBuf,
    /// The archive's identity.
    pub archive: PathBuf,
    /// Every configured watch's archive identity, this one's included: none is ever a candidate.
    pub watch_archives: BTreeSet<PathBuf>,
    pub patterns: GlobSet,
    pub debounce: Duration,
    /// lokr's runtime dir, canonicalized; nothing under it is a candidate.
    pub runtime_dir: PathBuf,
}

impl WatchSpec {
    /// Resolve a config entry: `~` expanded, the path an existing directory outside lokr's runtime
    /// dir, at least one valid pattern, a non-zero debounce, the archive created in the path (its
    /// parent is the watch dir) and outside the runtime dir. `watch_archives` holds only this
    /// entry's archive; [`Watchers::start`] widens it to every configured archive.
    pub fn resolve(config: &WatchConfig, runtime_dir: &Path) -> Result<Self> {
        log::debug!("WatchSpec::resolve: {}", config.path.display());
        let path = expand_home(&config.path)?;
        if !path.is_absolute() {
            bail!("watch path {} is not absolute", shown(&config.path));
        }
        let dir = match path.canonicalize() {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                bail!("watch path {} does not exist", shown(&path))
            }
            Err(e) => return Err(e).with_context(|| format!("cannot resolve watch path {}", shown(&path))),
        };
        if !dir.is_dir() {
            bail!("watch path {} is not a directory", shown(&path));
        }
        if dir.starts_with(runtime_dir) {
            bail!(
                "watch path {} is under lokr's runtime dir {}",
                shown(&path),
                shown(runtime_dir)
            );
        }
        if config.patterns.is_empty() {
            bail!("watch path {} has no patterns", shown(&path));
        }
        let mut patterns = GlobSetBuilder::new();
        for pattern in &config.patterns {
            patterns.add(Glob::new(pattern).with_context(|| format!("bad watch pattern {pattern:?}"))?);
        }
        let patterns = patterns.build().context("cannot build the watch patterns")?;
        if config.debounce.is_zero() {
            bail!("watch path {} has a zero debounce", shown(&path));
        }
        let archive = archive_identity(&dir.join(&config.archive))
            .with_context(|| format!("bad watch archive {:?}", config.archive))?;
        check_archive_destination(&archive, runtime_dir)?;
        if archive.parent() != Some(dir.as_path()) {
            bail!(
                "watch archive {:?} resolves to {}, which is not in the watch path {}",
                config.archive,
                shown(&archive),
                shown(&dir)
            );
        }
        Ok(Self {
            dir,
            watch_archives: BTreeSet::from([archive.clone()]),
            archive,
            patterns,
            debounce: config.debounce,
            runtime_dir: runtime_dir.to_path_buf(),
        })
    }

    /// Any configured watch's archive, a lokr temp or delete staging name, or anything
    /// under lokr's runtime dir.
    pub fn is_excluded(&self, path: &Path) -> bool {
        path == self.archive
            || self.watch_archives.contains(path)
            || is_lokr_internal(path)
            || path.starts_with(&self.runtime_dir)
    }

    /// The file's current state when it is a candidate: directly in the watch dir, its name
    /// matching a pattern, not excluded, and a regular file (not a symlink). `None` otherwise.
    pub fn snapshot(&self, path: &Path) -> Option<Snapshot> {
        let name = path.file_name()?;
        if path.parent() != Some(self.dir.as_path()) || !self.patterns.is_match(name) || self.is_excluded(path) {
            return None;
        }
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        Some(Snapshot {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime: meta.modified().ok()?,
        })
    }

    /// Every candidate in the watch dir now, sorted.
    pub fn scan(&self) -> Result<Vec<(PathBuf, Snapshot)>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.dir).with_context(|| format!("cannot scan {}", self.dir.display()))? {
            let path = entry
                .with_context(|| format!("cannot scan {}", self.dir.display()))?
                .path();
            if let Some(snapshot) = self.snapshot(&path) {
                found.push((path, snapshot));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found)
    }

    fn tick(&self) -> Duration {
        (self.debounce / 4).clamp(MIN_TICK, MAX_TICK)
    }
}

/// What every watcher shares with the daemon.
pub struct WatchContext {
    pub keys: Arc<Mutex<KeyStore>>,
    /// lokr's runtime dir, canonicalized.
    pub runtime_dir: PathBuf,
    pub add_seams: Arc<AddSeams>,
    pub seams: WatchSeams,
}

struct Running {
    archive: PathBuf,
    /// What the worker was started with.
    spec: WatchSpec,
    tx: Sender<Msg>,
    thread: JoinHandle<()>,
}

/// One configured watcher as `lokr status` shows it. A running watcher's worker writes `state`;
/// an inactive one's is fixed at start.
struct Entry {
    path: String,
    archive: String,
    state: Arc<Mutex<WatchState>>,
}

/// Every configured watcher, active or not.
#[derive(Default)]
pub struct Watchers {
    entries: Vec<Entry>,
    running: Mutex<Vec<Running>>,
}

impl Watchers {
    pub fn none() -> Self {
        Self::default()
    }

    /// Start one watcher per entry. Every entry is resolved first, so each watcher excludes every
    /// configured archive. Each one's notify watch is registered and its startup scan done before
    /// this returns, so nothing written afterwards can fall between the two. An entry that cannot
    /// start is logged and kept as inactive.
    pub fn start(entries: &[WatchConfig], context: &WatchContext) -> Self {
        log::debug!("Watchers::start: {} entries", entries.len());
        let resolved: Vec<Result<WatchSpec>> = entries
            .iter()
            .map(|config| WatchSpec::resolve(config, &context.runtime_dir))
            .collect();
        let watch_archives: BTreeSet<PathBuf> = entries
            .iter()
            .zip(&resolved)
            .filter_map(|(config, spec)| match spec {
                Ok(spec) => Some(spec.archive.clone()),
                // An inactive entry's archive is still never offered to another watcher.
                Err(_) => configured_archive(config),
            })
            .collect();
        let mut watchers = Self::none();
        let mut running = Vec::new();
        for (index, (config, spec)) in entries.iter().zip(resolved).enumerate() {
            let state = Arc::new(Mutex::new(WatchState::Watching { pending: 0 }));
            let started = spec.and_then(|mut spec| {
                spec.watch_archives = watch_archives.clone();
                start_one(index, spec, context, Arc::clone(&state))
            });
            match started {
                Ok((spec, started)) => {
                    keep_past_idle(&context.keys, &spec.archive);
                    log::info!(
                        "watch {}: watching for {:?} into {}",
                        spec.dir.display(),
                        config.patterns,
                        spec.archive.display()
                    );
                    watchers.entries.push(Entry {
                        path: spec.dir.display().to_string(),
                        archive: spec.archive.display().to_string(),
                        state,
                    });
                    running.push(started);
                }
                Err(e) => {
                    log::error!("watch {}: {e:#}; this watcher is inactive", config.path.display());
                    watchers.entries.push(Entry {
                        path: shown_path(config).display().to_string(),
                        archive: shown_archive(config).display().to_string(),
                        state: Arc::new(Mutex::new(WatchState::Inactive {
                            reason: format!("{e:#}"),
                        })),
                    });
                }
            }
        }
        watchers.running = Mutex::new(running);
        watchers
    }

    /// Each watcher with the state its worker last wrote.
    pub fn status(&self) -> Vec<WatcherInfo> {
        self.entries
            .iter()
            .map(|entry| WatcherInfo {
                path: entry.path.clone(),
                archive: entry.archive.clone(),
                state: match entry.state.lock() {
                    Ok(state) => state.clone(),
                    Err(poisoned) => poisoned.into_inner().clone(),
                },
            })
            .collect()
    }

    /// The spec each running watcher was started with.
    pub fn specs(&self) -> Vec<WatchSpec> {
        match self.running.lock() {
            Ok(running) => running.iter().map(|w| w.spec.clone()).collect(),
            Err(poisoned) => poisoned.into_inner().iter().map(|w| w.spec.clone()).collect(),
        }
    }

    /// An `Unlock` of `archive`: each watcher of that archive retries the batch it holds.
    pub fn flush(&self, archive: &Path) -> Result<()> {
        let running = self.running.lock().map_err(|_| eyre!("the watcher list is poisoned"))?;
        for watcher in running.iter().filter(|w| w.archive == archive) {
            log::debug!("Watchers::flush: {}", archive.display());
            // A watcher whose thread ended has nothing to flush.
            let _ = watcher.tx.send(Msg::Flush);
        }
        Ok(())
    }

    /// Stop every watcher and wait for it, so a batch in progress finishes.
    pub fn shutdown(&self) {
        let running = match self.running.lock() {
            Ok(mut running) => std::mem::take(&mut *running),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        for watcher in &running {
            let _ = watcher.tx.send(Msg::Stop);
        }
        for watcher in running {
            if watcher.thread.join().is_err() {
                log::error!("watch {}: the watcher thread panicked", watcher.archive.display());
            }
        }
    }
}

/// The archive `lokr status` shows for an entry that did not resolve: its identity when its
/// directory resolves, else the configured path with `~` expanded (a missing directory has no
/// canonical form).
fn shown_archive(config: &WatchConfig) -> PathBuf {
    configured_archive(config).unwrap_or_else(|| shown_path(config).join(&config.archive))
}

/// The configured watch path with `~` expanded; the path as written when it cannot expand.
fn shown_path(config: &WatchConfig) -> PathBuf {
    expand_home(&config.path).unwrap_or_else(|_| config.path.clone())
}

/// Best effort: the identity a config entry's archive would have, for an entry that did not
/// resolve.
fn configured_archive(config: &WatchConfig) -> Option<PathBuf> {
    let path = expand_home(&config.path).ok()?;
    archive_identity(&path.join(&config.archive)).ok()
}

/// A started watcher's key outlives the idle timeout. A poisoned key store is logged: the watcher
/// still runs, and its key idles out as before.
fn keep_past_idle(keys: &Mutex<KeyStore>, archive: &Path) {
    match custody::lock_keys(keys) {
        Ok(mut store) => store.keep_past_idle(archive.to_path_buf()),
        Err(e) => log::error!("watch {}: {e:#}; its key can idle out", archive.display()),
    }
}

fn start_one(
    index: usize,
    spec: WatchSpec,
    context: &WatchContext,
    state: Arc<Mutex<WatchState>>,
) -> Result<(WatchSpec, Running)> {
    let (tx, rx) = mpsc::channel();
    let events = tx.clone();
    let mute = context.seams.mute.clone();
    // The event mask is fixed when the watcher is created; it cannot be changed afterwards.
    let notify_config = notify::Config::default().with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE);
    let mut watcher = RecommendedWatcher::new(
        move |event| {
            if mute.as_deref().is_some_and(Path::exists) {
                return;
            }
            // The worker is gone only at shutdown.
            let _ = events.send(Msg::Event(event));
        },
        notify_config,
    )
    .with_context(|| format!("cannot create a watcher for {}", spec.dir.display()))?;
    watcher
        .watch(&spec.dir, RecursiveMode::NonRecursive)
        .with_context(|| format!("cannot watch {}", spec.dir.display()))?;
    let mut worker = Worker::new(
        spec.clone(),
        Arc::clone(&context.keys),
        Arc::clone(&context.add_seams),
        context.seams.clone(),
        state,
    );
    worker.startup_scan()?;
    let thread = std::thread::Builder::new()
        .name(format!("lokr-watch-{index}"))
        .spawn(move || {
            worker.run(&rx);
            drop(watcher);
        })
        .context("cannot start the watcher thread")?;
    let archive = spec.archive.clone();
    let running = Running {
        archive,
        spec: spec.clone(),
        tx,
        thread,
    };
    Ok((spec, running))
}

#[cfg(test)]
mod tests;
