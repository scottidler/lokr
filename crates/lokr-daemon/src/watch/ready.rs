//! Readiness: which watch candidates may be archived now. Pure over the times and file states it
//! is given, so the rule is tested without a filesystem or a clock.
//!
//! A candidate is ready when its [`Snapshot`] (inode, size, mtime) has not changed for the whole
//! debounce quiet period. A batch is taken only when the watch entry itself has been quiet that
//! long (no new candidate offered), so a burst of files becomes one batch, and one `add`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// What a file looked like when it was last checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub mtime: SystemTime,
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    snapshot: Snapshot,
    stable_since: Instant,
}

/// The candidates of one watch entry.
#[derive(Debug)]
pub struct Pending {
    debounce: Duration,
    candidates: BTreeMap<PathBuf, Candidate>,
    last_offer: Option<Instant>,
}

impl Pending {
    pub fn new(debounce: Duration) -> Self {
        Self {
            debounce,
            candidates: BTreeMap::new(),
            last_offer: None,
        }
    }

    /// A file closed after a write or moved in: a candidate whose quiet period starts now, even if
    /// it was already pending.
    pub fn offer(&mut self, path: PathBuf, snapshot: Snapshot, now: Instant) {
        log::trace!("offer: {}", path.display());
        self.candidates.insert(
            path,
            Candidate {
                snapshot,
                stable_since: now,
            },
        );
        self.last_offer = Some(now);
    }

    /// A file found by a scan. One already pending keeps its quiet period; a new one starts its
    /// own now. Returns whether it was new.
    pub fn offer_scanned(&mut self, path: PathBuf, snapshot: Snapshot, now: Instant) -> bool {
        if self.candidates.contains_key(&path) {
            return false;
        }
        self.offer(path, snapshot, now);
        true
    }

    pub fn forget(&mut self, path: &Path) {
        if self.candidates.remove(path).is_some() {
            log::trace!("forget: {}", path.display());
        }
    }

    /// Re-check every candidate. `stat` returns `None` for a file that is gone or no longer
    /// eligible; it is dropped. A changed snapshot restarts that file's quiet period.
    pub fn refresh(&mut self, now: Instant, mut stat: impl FnMut(&Path) -> Option<Snapshot>) {
        self.candidates.retain(|path, candidate| match stat(path) {
            None => false,
            Some(current) => {
                if current != candidate.snapshot {
                    log::trace!("refresh: {} changed; its quiet period restarts", path.display());
                    candidate.snapshot = current;
                    candidate.stable_since = now;
                }
                true
            }
        });
    }

    /// The batch to archive now: empty until the entry has had no new candidate for the quiet
    /// period, then every candidate unchanged for the quiet period. Candidates still changing stay
    /// pending for a later batch.
    pub fn ready(&self, now: Instant) -> BTreeSet<PathBuf> {
        let quiet = |since: Instant| now.saturating_duration_since(since) >= self.debounce;
        if !self.last_offer.is_some_and(quiet) {
            return BTreeSet::new();
        }
        self.candidates
            .iter()
            .filter(|(_, candidate)| quiet(candidate.stable_since))
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.candidates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEBOUNCE: Duration = Duration::from_millis(100);

    fn snap(len: u64, mtime_secs: u64) -> Snapshot {
        Snapshot {
            dev: 1,
            ino: 7,
            len,
            mtime: SystemTime::UNIX_EPOCH + Duration::from_secs(mtime_secs),
        }
    }

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn set(paths: &[&str]) -> BTreeSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn nothing_is_ready_before_the_quiet_period() {
        let t0 = Instant::now();
        let mut pending = Pending::new(DEBOUNCE);
        assert!(pending.ready(t0).is_empty());
        pending.offer("a".into(), snap(1, 1), t0);
        assert!(pending.ready(at(t0, 99)).is_empty());
        assert_eq!(pending.ready(at(t0, 100)), set(&["a"]));
    }

    #[test]
    fn a_burst_is_one_batch() {
        let t0 = Instant::now();
        let mut pending = Pending::new(DEBOUNCE);
        for (i, name) in ["a", "b", "c"].into_iter().enumerate() {
            pending.offer(name.into(), snap(1, 1), at(t0, 60 * i as u64));
        }
        // `a` has been stable for 100ms, but `c` arrived 40ms ago: the entry is not quiet.
        assert!(pending.ready(at(t0, 160)).is_empty());
        assert_eq!(pending.ready(at(t0, 220)), set(&["a", "b", "c"]));
    }

    #[test]
    fn a_changing_file_waits_and_the_others_go() {
        let t0 = Instant::now();
        let mut pending = Pending::new(DEBOUNCE);
        pending.offer("grow".into(), snap(1, 1), t0);
        pending.offer("done".into(), snap(5, 1), t0);
        let mut len = 1;
        let mut stat = |path: &Path| {
            Some(if path == Path::new("grow") {
                len += 1;
                snap(len, 1)
            } else {
                snap(5, 1)
            })
        };
        pending.refresh(at(t0, 90), &mut stat);
        assert_eq!(pending.ready(at(t0, 150)), set(&["done"]));
        pending.forget(Path::new("done"));
        assert!(pending.ready(at(t0, 189)).is_empty(), "grow changed at 90ms");
        assert_eq!(pending.ready(at(t0, 190)), set(&["grow"]));
    }

    #[test]
    fn a_vanished_file_is_dropped_on_refresh() {
        let t0 = Instant::now();
        let mut pending = Pending::new(DEBOUNCE);
        pending.offer("a".into(), snap(1, 1), t0);
        pending.refresh(at(t0, 10), |_| None);
        assert!(pending.is_empty());
        assert!(pending.ready(at(t0, 500)).is_empty());
    }

    #[test]
    fn a_new_mtime_or_inode_restarts_the_quiet_period() {
        let t0 = Instant::now();
        let mut pending = Pending::new(DEBOUNCE);
        pending.offer("a".into(), snap(1, 1), t0);
        pending.refresh(at(t0, 50), |_| Some(snap(1, 2)));
        assert!(pending.ready(at(t0, 120)).is_empty());
        pending.refresh(at(t0, 120), |_| Some(Snapshot { ino: 8, ..snap(1, 2) }));
        assert!(pending.ready(at(t0, 200)).is_empty());
        assert_eq!(pending.ready(at(t0, 220)), set(&["a"]));
    }

    #[test]
    fn a_rescan_keeps_a_pending_files_quiet_period() {
        let t0 = Instant::now();
        let mut pending = Pending::new(DEBOUNCE);
        pending.offer("a".into(), snap(1, 1), t0);
        assert!(!pending.offer_scanned("a".into(), snap(1, 1), at(t0, 90)));
        assert!(pending.offer_scanned("b".into(), snap(1, 1), at(t0, 90)));
        assert_eq!(pending.len(), 2);
        assert!(
            pending.ready(at(t0, 150)).is_empty(),
            "b's arrival keeps the entry busy"
        );
        assert_eq!(pending.ready(at(t0, 190)), set(&["a", "b"]));
    }
}
