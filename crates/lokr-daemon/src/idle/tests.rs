#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lokr_core::engine::{ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks, add};

use super::*;
use crate::checkout::clock::Clock;
use crate::checkout::clock::tests::ManualClock;

const PW: &str = "idle-test-password";
const HOUR: Duration = Duration::from_secs(3600);

struct Fixture {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            clock: Arc::new(ManualClock::new()),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    fn keys(&self) -> Mutex<KeyStore> {
        Mutex::new(KeyStore::default().with_clock(self.clock()))
    }

    fn checkouts(&self) -> Checkouts {
        Checkouts::new(
            self.root().join("checkouts"),
            self.root(),
            nix::unistd::getuid().as_raw(),
            self.clock(),
            HOUR,
        )
    }

    fn archive(&self, name: &str) -> PathBuf {
        let archive = self.root().join(name);
        let locks = crate::instance::prepare_lock_dir(&self.root(), nix::unistd::getuid().as_raw()).unwrap();
        let file = NewEntry::File {
            name: "a.txt".to_string(),
            source: EntrySource::Bytes(b"alpha".to_vec()),
        };
        add(
            &archive,
            &ArchiveKey::new(PW).unwrap(),
            vec![file],
            ClashRule::Replace,
            &locks,
            &WriteHooks::none(),
        )
        .unwrap();
        archive
    }
}

fn unlocked(keys: &Mutex<KeyStore>) -> Vec<PathBuf> {
    keys.lock().unwrap().unlocked()
}

#[test]
fn a_key_unused_for_the_timeout_is_dropped_and_a_use_restarts_its_clock() {
    let fx = Fixture::new();
    let keys = fx.keys();
    let checkouts = fx.checkouts();
    let (a, b) = (Path::new("/a.7z"), Path::new("/b.7z"));
    keys.lock().unwrap().insert(a.to_path_buf(), PW).unwrap();
    keys.lock().unwrap().insert(b.to_path_buf(), PW).unwrap();

    fx.clock.advance(HOUR - Duration::from_secs(1));
    assert!(expire_once(&keys, &checkouts, HOUR).unwrap().is_empty(), "not idle yet");
    assert!(keys.lock().unwrap().key(b).unwrap().is_some(), "b is used");

    fx.clock.advance(Duration::from_secs(1));
    assert_eq!(expire_once(&keys, &checkouts, HOUR).unwrap(), vec![a.to_path_buf()]);
    assert_eq!(unlocked(&keys), vec![b.to_path_buf()], "the use kept b");
    assert!(!keys.lock().unwrap().is_locked(a), "idle expiry sets no lock mark");

    fx.clock.advance(HOUR);
    assert_eq!(expire_once(&keys, &checkouts, HOUR).unwrap(), vec![b.to_path_buf()]);
    assert!(unlocked(&keys).is_empty());
}

#[test]
fn a_live_checkout_keeps_its_archive_key_past_the_timeout() {
    let fx = Fixture::new();
    let keys = fx.keys();
    let checkouts = fx.checkouts();
    let (held, free) = (fx.archive("held.7z"), fx.archive("free.7z"));
    keys.lock().unwrap().insert(held.clone(), PW).unwrap();
    keys.lock().unwrap().insert(free.clone(), PW).unwrap();
    let manifest = checkouts
        .checkout(&held, &ArchiveKey::new(PW).unwrap(), 3 * HOUR)
        .unwrap();

    fx.clock.advance(2 * HOUR);
    assert_eq!(expire_once(&keys, &checkouts, HOUR).unwrap(), vec![free.clone()]);
    assert_eq!(unlocked(&keys), vec![held.clone()], "the checkout keeps its key");

    checkouts.discard(&manifest.id).unwrap();
    assert_eq!(expire_once(&keys, &checkouts, HOUR).unwrap(), vec![held]);
}

#[test]
fn a_watched_archive_keeps_its_key_past_the_timeout() {
    let fx = Fixture::new();
    let keys = fx.keys();
    let checkouts = fx.checkouts();
    let (watched, free) = (PathBuf::from("/inbox/inbox.7z"), PathBuf::from("/free.7z"));
    keys.lock().unwrap().insert(watched.clone(), PW).unwrap();
    keys.lock().unwrap().insert(free.clone(), PW).unwrap();
    keys.lock().unwrap().keep_past_idle(watched.clone());

    fx.clock.advance(2 * HOUR);
    assert_eq!(expire_once(&keys, &checkouts, HOUR).unwrap(), vec![free]);
    assert_eq!(unlocked(&keys), vec![watched], "the watch keeps its key");
}

#[test]
fn a_clock_that_went_back_counts_no_idle_time() {
    let fx = Fixture::new();
    let earlier: Arc<dyn Clock> = Arc::new(ManualClock::new());
    fx.clock.advance(HOUR);
    let mut store = KeyStore::default().with_clock(fx.clock());
    store.insert(PathBuf::from("/a.7z"), PW).unwrap();
    let mut store = store.with_clock(earlier);
    assert!(store.expire_idle(Duration::from_secs(1), &BTreeSet::new()).is_empty());
}

#[test]
fn a_checkout_still_extracting_keeps_its_archive_key_past_the_timeout() {
    use crate::checkout::CheckoutSeams;
    use std::sync::mpsc;
    let fx = Fixture::new();
    let keys = fx.keys();
    let archive = fx.archive("slow.7z");
    keys.lock().unwrap().insert(archive.clone(), PW).unwrap();
    let (paused_tx, paused_rx) = mpsc::channel::<()>();
    let (resume_tx, resume_rx) = mpsc::channel::<()>();
    let resume_rx = Mutex::new(resume_rx);
    let checkouts = Arc::new(fx.checkouts().with_seams(CheckoutSeams {
        before_track: Some(Box::new(move |_| {
            paused_tx.send(()).unwrap();
            resume_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(std::io::Error::other)
        })),
        ..CheckoutSeams::none()
    }));
    let creator = {
        let (checkouts, archive) = (Arc::clone(&checkouts), archive.clone());
        std::thread::spawn(move || {
            checkouts
                .checkout(&archive, &ArchiveKey::new(PW).unwrap(), 3 * HOUR)
                .unwrap()
        })
    };
    paused_rx.recv_timeout(Duration::from_secs(10)).unwrap();

    fx.clock.advance(2 * HOUR);
    assert!(
        expire_once(&keys, &checkouts, HOUR).unwrap().is_empty(),
        "the key of an archive still extracting was dropped"
    );
    resume_tx.send(()).unwrap();
    let manifest = creator.join().unwrap();
    assert!(expire_once(&keys, &checkouts, HOUR).unwrap().is_empty(), "now live");
    checkouts.discard(&manifest.id).unwrap();
    assert_eq!(expire_once(&keys, &checkouts, HOUR).unwrap(), vec![archive]);
}

#[test]
fn a_checkout_started_during_the_sweep_keeps_its_key() {
    let fx = Fixture::new();
    let keys = fx.keys();
    let checkouts = fx.checkouts();
    let archive = fx.archive("racing.7z");
    keys.lock().unwrap().insert(archive.clone(), PW).unwrap();
    fx.clock.advance(2 * HOUR);

    let register = || {
        checkouts
            .checkout(&archive, &ArchiveKey::new(PW).unwrap(), 3 * HOUR)
            .unwrap();
    };
    let dropped = expire_once_with(&keys, &checkouts, HOUR, &register).unwrap();
    assert!(
        dropped.is_empty(),
        "a checkout registered before the key lock lost its key"
    );
    assert_eq!(unlocked(&keys), vec![archive]);
}
