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
//! - Never a candidate: the watch's own archive, anything [`is_lokr_internal`] matches (the
//!   archive's temp, lock and delete staging names), and anything under lokr's runtime dir (the
//!   checkouts and merge staging). A watch path or a watch archive under lokr's runtime dir is
//!   refused outright.
//! - No key for the archive: the batch stays where it is, a warning is logged once per batch, and
//!   the next `Unlock` of that archive flushes it.
//! - A watch path that cannot be watched (missing, not a directory, a bad pattern) is logged as
//!   an error and skipped; the other watchers run, and `lokr status` shows it inactive.
//!
//! Only the watch directory's own entries are watched, not its subdirectories.

mod ready;
mod worker;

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
use lokr_core::identity::archive_identity;
use lokr_core::names::is_lokr_internal;
use lokr_ipc::WatcherInfo;
use notify::{EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

pub use ready::{Pending, Snapshot};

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
    pub patterns: GlobSet,
    pub debounce: Duration,
    /// lokr's runtime dir, canonicalized; nothing under it is a candidate.
    pub runtime_dir: PathBuf,
}

impl WatchSpec {
    /// Resolve a config entry: `~` expanded, the path an existing directory outside lokr's runtime
    /// dir, at least one valid pattern, a non-zero debounce, the archive created in the path.
    pub fn resolve(config: &WatchConfig, runtime_dir: &Path) -> Result<Self> {
        log::debug!("WatchSpec::resolve: {}", config.path.display());
        let path = expand_home(&config.path)?;
        if !path.is_absolute() {
            bail!("watch path {} is not absolute", config.path.display());
        }
        let dir = match path.canonicalize() {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                bail!("watch path {} does not exist", path.display())
            }
            Err(e) => return Err(e).with_context(|| format!("cannot resolve watch path {}", path.display())),
        };
        if !dir.is_dir() {
            bail!("watch path {} is not a directory", path.display());
        }
        if dir.starts_with(runtime_dir) {
            bail!(
                "watch path {} is under lokr's runtime dir {}",
                path.display(),
                runtime_dir.display()
            );
        }
        if config.patterns.is_empty() {
            bail!("watch path {} has no patterns", path.display());
        }
        let mut patterns = GlobSetBuilder::new();
        for pattern in &config.patterns {
            patterns.add(Glob::new(pattern).with_context(|| format!("bad watch pattern {pattern:?}"))?);
        }
        let patterns = patterns.build().context("cannot build the watch patterns")?;
        if config.debounce.is_zero() {
            bail!("watch path {} has a zero debounce", path.display());
        }
        let archive = archive_identity(&dir.join(&config.archive))
            .with_context(|| format!("bad watch archive {:?}", config.archive))?;
        check_archive_destination(&archive, runtime_dir)?;
        Ok(Self {
            dir,
            archive,
            patterns,
            debounce: config.debounce,
            runtime_dir: runtime_dir.to_path_buf(),
        })
    }

    /// The archive itself, a lokr temp, lock or delete staging name, or anything under lokr's
    /// runtime dir.
    pub fn is_excluded(&self, path: &Path) -> bool {
        path == self.archive || is_lokr_internal(path) || path.starts_with(&self.runtime_dir)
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
    tx: Sender<Msg>,
    thread: JoinHandle<()>,
}

/// Every configured watcher, active or not.
#[derive(Default)]
pub struct Watchers {
    infos: Vec<WatcherInfo>,
    running: Mutex<Vec<Running>>,
}

impl Watchers {
    pub fn none() -> Self {
        Self::default()
    }

    /// Start one watcher per entry. Each one's notify watch is registered and its startup scan
    /// done before this returns, so nothing written afterwards can fall between the two. An entry
    /// that cannot start is logged and kept as inactive.
    pub fn start(entries: &[WatchConfig], context: &WatchContext) -> Self {
        log::debug!("Watchers::start: {} entries", entries.len());
        let mut watchers = Self::none();
        let mut running = Vec::new();
        for (index, config) in entries.iter().enumerate() {
            match start_one(index, config, context) {
                Ok((spec, started)) => {
                    log::info!(
                        "watch {}: watching for {:?} into {}",
                        spec.dir.display(),
                        config.patterns,
                        spec.archive.display()
                    );
                    watchers.infos.push(WatcherInfo {
                        path: spec.dir.display().to_string(),
                        archive: spec.archive.display().to_string(),
                        active: true,
                    });
                    running.push(started);
                }
                Err(e) => {
                    log::error!("watch {}: {e:#}; this watcher is inactive", config.path.display());
                    watchers.infos.push(WatcherInfo {
                        path: config.path.display().to_string(),
                        archive: config.path.join(&config.archive).display().to_string(),
                        active: false,
                    });
                }
            }
        }
        watchers.running = Mutex::new(running);
        watchers
    }

    pub fn status(&self) -> Vec<WatcherInfo> {
        self.infos.clone()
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

fn start_one(index: usize, config: &WatchConfig, context: &WatchContext) -> Result<(WatchSpec, Running)> {
    let spec = WatchSpec::resolve(config, &context.runtime_dir)?;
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
    Ok((spec, Running { archive, tx, thread }))
}

#[cfg(test)]
mod tests;
