#![allow(clippy::unwrap_used)]
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::symlink;
use std::time::Instant;

use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey};
use lokr_core::names::{delete_staging_path, temp_path};
use notify::event::{AccessKind, AccessMode, CreateKind, Flag, ModifyKind, RenameMode};
use notify::{Event, EventKind};

use super::*;

const PW: &str = "watch-test-password";
const DEBOUNCE: Duration = Duration::from_millis(50);

struct Fixture {
    tmp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fx = Self {
            tmp: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(fx.dir()).unwrap();
        fs::create_dir_all(fx.runtime_dir()).unwrap();
        fx
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    fn dir(&self) -> PathBuf {
        self.root().join("inbox")
    }

    fn runtime_dir(&self) -> PathBuf {
        self.root().join("run").join("lokr")
    }

    fn config(&self, patterns: &[&str]) -> WatchConfig {
        WatchConfig {
            path: self.dir(),
            patterns: patterns.iter().map(|p| p.to_string()).collect(),
            archive: "box.7z".to_string(),
            debounce: DEBOUNCE,
        }
    }

    fn spec(&self, patterns: &[&str]) -> WatchSpec {
        WatchSpec::resolve(&self.config(patterns), &self.runtime_dir()).unwrap()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn worker(&self, patterns: &[&str], keys: &Arc<Mutex<KeyStore>>) -> Worker {
        Worker::new(
            self.spec(patterns),
            Arc::clone(keys),
            Arc::new(AddSeams::none()),
            WatchSeams::none(),
            Arc::new(Mutex::new(WatchState::Watching { pending: 0 })),
        )
    }

    fn archived(&self) -> BTreeMap<String, Sha256Digest> {
        let mut open = engine::open(&self.dir().join("box.7z"), &ArchiveKey::new(PW).unwrap()).unwrap();
        let names = open.entries().into_iter().map(|e| e.name).collect();
        open.hash_entries(&names).unwrap().digests
    }
}

fn unlocked_keys(archive: &Path) -> Arc<Mutex<KeyStore>> {
    let mut keys = KeyStore::default();
    keys.insert(archive.to_path_buf(), PW).unwrap();
    Arc::new(Mutex::new(keys))
}

fn closed(path: &Path) -> notify::Result<Event> {
    Ok(Event::new(EventKind::Access(AccessKind::Close(AccessMode::Write))).add_path(path.to_path_buf()))
}

fn later() -> Instant {
    Instant::now() + DEBOUNCE * 4
}

#[test]
fn resolve_refuses_what_cannot_be_watched() {
    let fx = Fixture::new();
    let runtime = fx.runtime_dir();
    let resolve = |config: WatchConfig| WatchSpec::resolve(&config, &runtime).unwrap_err().to_string();
    let missing = WatchConfig {
        path: fx.root().join("nope"),
        ..fx.config(&["*"])
    };
    assert!(resolve(missing).contains("does not exist"));
    let file = fx.write("plain.txt", b"x");
    assert!(
        resolve(WatchConfig {
            path: file,
            ..fx.config(&["*"])
        })
        .contains("not a directory")
    );
    assert!(
        resolve(WatchConfig {
            path: "relative/dir".into(),
            ..fx.config(&["*"])
        })
        .contains("not absolute")
    );
    let inside = fx.runtime_dir().join("checkouts");
    fs::create_dir_all(&inside).unwrap();
    assert!(
        resolve(WatchConfig {
            path: inside,
            ..fx.config(&["*"])
        })
        .contains("under lokr's runtime dir")
    );
    assert!(resolve(fx.config(&[])).contains("no patterns"));
    assert!(resolve(fx.config(&["a{"])).contains("bad watch pattern"));
    assert!(
        resolve(WatchConfig {
            debounce: Duration::ZERO,
            ..fx.config(&["*"])
        })
        .contains("zero debounce")
    );
}

/// Audit round 3 finding 5: a watch archive under lokr's runtime dir is refused.
#[test]
fn resolve_refuses_an_archive_under_the_runtime_dir() {
    let fx = Fixture::new();
    let archive = fx.runtime_dir().join("box.7z");
    let err = WatchSpec::resolve(
        &WatchConfig {
            archive: archive.display().to_string(),
            ..fx.config(&["*"])
        },
        &fx.runtime_dir(),
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains(&format!("archive {} is under lokr's runtime dir", archive.display())),
        "{err:#}"
    );
}

/// Audit round 3 finding 6: the archive is created in the watch path; an absolute archive or one
/// that climbs out (or down into a subdirectory) is refused.
#[test]
fn resolve_refuses_an_archive_outside_the_watch_dir() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.dir().join("sub")).unwrap();
    let outside = fx.root().join("elsewhere.7z");
    for archive in [
        "../outside.7z".to_string(),
        outside.display().to_string(),
        "sub/box.7z".to_string(),
    ] {
        let err = WatchSpec::resolve(
            &WatchConfig {
                archive: archive.clone(),
                ..fx.config(&["*"])
            },
            &fx.runtime_dir(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("which is not in the watch path"),
            "{archive}: {err:#}"
        );
    }
}

/// Audit round 3 finding 6: an entry whose archive is outside its watch path starts inactive.
#[test]
fn start_marks_an_archive_outside_the_watch_dir_inactive() {
    let fx = Fixture::new();
    let context = WatchContext {
        keys: Arc::new(Mutex::new(KeyStore::default())),
        runtime_dir: fx.runtime_dir(),
        add_seams: Arc::new(AddSeams::none()),
        seams: WatchSeams::none(),
    };
    let escaping = WatchConfig {
        archive: "../outside.7z".to_string(),
        ..fx.config(&["*.pdf"])
    };
    let watchers = Watchers::start(&[escaping], &context);
    let status = watchers.status();
    assert_eq!(status.len(), 1);
    assert!(
        matches!(&status[0].state, WatchState::Inactive { reason } if reason.contains("which is not in the watch path")),
        "{status:?}"
    );
    watchers.shutdown();
}

/// Audit round 3 finding 6: two watches on one folder with overlapping patterns never offer each
/// other's archive.
#[test]
fn every_configured_archive_is_excluded() {
    let fx = Fixture::new();
    let context = WatchContext {
        keys: Arc::new(Mutex::new(KeyStore::default())),
        runtime_dir: fx.runtime_dir(),
        add_seams: Arc::new(AddSeams::none()),
        seams: WatchSeams::none(),
    };
    let first = WatchConfig {
        archive: "first.7z".to_string(),
        ..fx.config(&["*"])
    };
    let second = WatchConfig {
        archive: "second.7z".to_string(),
        ..fx.config(&["*"])
    };
    let watchers = Watchers::start(&[first, second], &context);
    assert!(
        watchers
            .status()
            .iter()
            .all(|w| matches!(w.state, WatchState::WaitingForKey { .. })),
        "{:?}",
        watchers.status()
    );
    let specs = watchers.specs();
    assert_eq!(specs.len(), 2);
    for spec in &specs {
        for archive in ["first.7z", "second.7z"] {
            let path = fx.write(archive, b"an archive");
            assert!(spec.is_excluded(&path), "{} offers {archive}", spec.archive.display());
            assert!(spec.snapshot(&path).is_none());
        }
    }
    watchers.shutdown();
}

#[test]
fn resolve_puts_the_archive_in_the_watch_dir() {
    let fx = Fixture::new();
    let spec = fx.spec(&["*.pdf"]);
    assert_eq!(spec.dir, fx.dir());
    assert_eq!(spec.archive, fx.dir().join("box.7z"));
    assert_eq!(spec.tick(), MIN_TICK.max(DEBOUNCE / 4));
}

#[test]
fn only_matching_regular_files_in_the_dir_are_candidates() {
    let fx = Fixture::new();
    let spec = fx.spec(&["*.pdf", "*.7z"]);
    let pdf = fx.write("a.pdf", b"pdf");
    let txt = fx.write("a.txt", b"txt");
    fs::create_dir_all(fx.dir().join("sub.pdf")).unwrap();
    fs::write(fx.dir().join("sub.pdf").join("deep.pdf"), b"deep").unwrap();
    symlink(&pdf, fx.dir().join("link.pdf")).unwrap();
    let archive = fx.write("box.7z", b"not really");
    assert!(spec.snapshot(&pdf).is_some());
    assert!(spec.snapshot(&txt).is_none(), "pattern");
    assert!(spec.snapshot(&fx.dir().join("sub.pdf")).is_none(), "directory");
    assert!(
        spec.snapshot(&fx.dir().join("sub.pdf/deep.pdf")).is_none(),
        "subdirectory"
    );
    assert!(spec.snapshot(&fx.dir().join("link.pdf")).is_none(), "symlink");
    assert!(spec.snapshot(&fx.dir().join("gone.pdf")).is_none(), "missing");
    assert!(spec.snapshot(&archive).is_none(), "the archive itself");
    let found: Vec<PathBuf> = spec.scan().unwrap().into_iter().map(|(p, _)| p).collect();
    assert_eq!(found, vec![pdf]);
}

#[test]
fn lokr_internal_names_are_excluded() {
    let fx = Fixture::new();
    let spec = fx.spec(&["*"]);
    let archive = fx.dir().join("box.7z");
    for internal in [temp_path(&archive), delete_staging_path(&fx.dir().join("a.pdf"))] {
        fs::write(&internal, b"x").unwrap();
        assert!(spec.is_excluded(&internal), "{}", internal.display());
        assert!(spec.snapshot(&internal).is_none(), "{}", internal.display());
    }
    assert!(spec.is_excluded(&fx.runtime_dir().join("checkouts/abcd1234/a.pdf")));
    assert!(!spec.is_excluded(&fx.dir().join("a.pdf")));
}

#[test]
fn a_ready_batch_is_one_add_and_the_sources_go() {
    let fx = Fixture::new();
    let keys = unlocked_keys(&fx.dir().join("box.7z"));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let a = fx.write("a.pdf", b"alpha");
    let b = fx.write("b.pdf", b"bravo");
    let other = fx.write("c.txt", b"charlie");
    for path in [&a, &b, &other] {
        worker.on_event(closed(path));
    }
    worker.tick(Instant::now());
    assert!(a.exists() && b.exists(), "archived before the quiet period");
    worker.tick(later());
    assert!(!a.exists() && !b.exists());
    assert!(other.exists());
    assert_eq!(
        fx.archived(),
        BTreeMap::from([
            ("a.pdf".to_string(), Sha256Digest::of(b"alpha")),
            ("b.pdf".to_string(), Sha256Digest::of(b"bravo")),
        ])
    );
    assert!(worker.pending.is_empty());
}

#[test]
fn create_alone_is_not_a_candidate_but_moved_in_is() {
    let fx = Fixture::new();
    let keys = unlocked_keys(&fx.dir().join("box.7z"));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let open = fx.write("open.pdf", b"still writing");
    worker.on_event(Ok(
        Event::new(EventKind::Create(CreateKind::File)).add_path(open.clone())
    ));
    assert!(worker.pending.is_empty());
    let moved = fx.write("moved.pdf", b"moved in");
    worker.on_event(Ok(
        Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To))).add_path(moved.clone())
    ));
    let partial = fx.write("dl.part", b"download");
    let done = fx.dir().join("dl.pdf");
    fs::rename(&partial, &done).unwrap();
    worker.on_event(Ok(Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path(partial)
        .add_path(done.clone())));
    assert_eq!(worker.pending.len(), 2);
    worker.tick(later());
    assert!(open.exists() && !moved.exists() && !done.exists());
    assert_eq!(
        fx.archived().keys().cloned().collect::<Vec<_>>(),
        vec!["dl.pdf", "moved.pdf"]
    );
}

#[test]
fn removed_or_moved_out_files_are_forgotten() {
    let fx = Fixture::new();
    let keys = unlocked_keys(&fx.dir().join("box.7z"));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let a = fx.write("a.pdf", b"alpha");
    let b = fx.write("b.pdf", b"bravo");
    worker.on_event(closed(&a));
    worker.on_event(closed(&b));
    worker.on_event(Ok(
        Event::new(EventKind::Remove(notify::event::RemoveKind::File)).add_path(a)
    ));
    worker.on_event(Ok(
        Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From))).add_path(b)
    ));
    assert!(worker.pending.is_empty());
}

#[test]
fn rescan_offers_files_that_had_no_event() {
    let fx = Fixture::new();
    let keys = unlocked_keys(&fx.dir().join("box.7z"));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let missed = fx.write("missed.pdf", b"no event");
    worker.on_event(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    assert_eq!(worker.pending.len(), 1);
    worker.tick(later());
    assert!(!missed.exists());
    assert_eq!(fx.archived().len(), 1);
}

/// Inverted by the staff-engineer audit (was `no_key_holds_the_batch_until_a_flush`, which
/// asserted that a key cached without a flush left the batch held): a held batch now also retries
/// when the archive's key changes, so a key `passwd` caches releases it without an unlock. With
/// no change it stays held.
#[test]
fn no_key_holds_the_batch_until_the_key_changes() {
    let fx = Fixture::new();
    let keys = Arc::new(Mutex::new(KeyStore::default()));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let a = fx.write("a.pdf", b"alpha");
    worker.on_event(closed(&a));
    worker.tick(later());
    assert!(a.exists() && !fx.dir().join("box.7z").exists());
    assert_eq!(worker.held, BTreeSet::from([a.clone()]));
    assert_eq!(worker.pending.len(), 1, "the held batch stays pending");
    worker.tick(later() + DEBOUNCE);
    assert!(a.exists(), "no retry while nothing changed");
    keys.lock().unwrap().insert(fx.dir().join("box.7z"), PW).unwrap();
    worker.tick(later() + DEBOUNCE * 2);
    assert!(!a.exists());
    assert_eq!(fx.archived().len(), 1);
}

/// G4: the state a watcher publishes names a missing key and counts the files waiting, and turns
/// to watching once a key is cached; the count drops when the batch is archived.
#[test]
fn published_state_names_a_missing_key_and_counts_pending() {
    let fx = Fixture::new();
    let keys = Arc::new(Mutex::new(KeyStore::default()));
    let state = Arc::new(Mutex::new(WatchState::Watching { pending: 0 }));
    let mut worker = Worker::new(
        fx.spec(&["*.pdf"]),
        Arc::clone(&keys),
        Arc::new(AddSeams::none()),
        WatchSeams::none(),
        Arc::clone(&state),
    );
    let shown = || state.lock().unwrap().clone();
    worker.publish();
    assert_eq!(shown(), WatchState::WaitingForKey { pending: 0 });
    let a = fx.write("a.pdf", b"alpha");
    worker.on_event(closed(&a));
    worker.tick(later());
    worker.publish();
    assert_eq!(shown(), WatchState::WaitingForKey { pending: 1 });
    keys.lock().unwrap().insert(fx.dir().join("box.7z"), PW).unwrap();
    worker.publish();
    assert_eq!(shown(), WatchState::Watching { pending: 1 }, "held until a flush");
    worker.flush();
    worker.tick(later() + DEBOUNCE);
    worker.publish();
    assert!(!a.exists());
    assert_eq!(shown(), WatchState::Watching { pending: 0 });
}

/// G4: a key resolution that fails for another reason than a missing key is a key error with its
/// message, held until an unlock flushes the batch.
#[test]
fn a_failed_key_resolution_is_a_key_error_until_a_flush() {
    let fx = Fixture::new();
    let keys = Arc::new(Mutex::new(KeyStore::default()));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    fs::write(fx.dir().join("box.7z"), b"not a 7z archive").unwrap();
    let a = fx.write("a.pdf", b"alpha");
    worker.on_event(closed(&a));
    worker.tick(later());
    match worker.current_state() {
        WatchState::KeyError { pending, message } => {
            assert_eq!(pending, 1);
            assert!(!message.is_empty());
        }
        other => panic!("expected a key error, got {other:?}"),
    }
    assert!(a.exists(), "a key error leaves the file in place");
    worker.flush();
    assert_eq!(worker.current_state(), WatchState::WaitingForKey { pending: 1 });
}

/// Inverted by implementation audit round 1, W3 (was `a_rejected_batch_is_logged_and_dropped`): a
/// rejected batch stays pending and held, not dropped at once. A file that is no longer eligible
/// (here, a symlink) leaves on the next refresh.
#[test]
fn a_rejected_batch_stays_pending_until_its_file_is_no_longer_eligible() {
    let fx = Fixture::new();
    let keys = unlocked_keys(&fx.dir().join("box.7z"));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let a = fx.write("a.pdf", b"alpha");
    worker.on_event(closed(&a));
    assert_eq!(worker.pending.len(), 1);
    // A file that turns into something the plan refuses between readiness and the add.
    fs::remove_file(&a).unwrap();
    symlink(fx.root(), &a).unwrap();
    let batch = BTreeSet::from([a.clone()]);
    worker.archive_batch(batch.clone());
    assert_eq!(worker.pending.len(), 1, "the failed batch is still counted");
    assert_eq!(worker.held, batch);
    assert!(fs::symlink_metadata(&a).unwrap().file_type().is_symlink());
    assert!(!fx.dir().join("box.7z").exists());
    worker.tick(later());
    assert!(worker.pending.is_empty(), "the refresh drops an ineligible file");
}

/// Implementation audit round 1, W3: a batch whose `add` fails keeps its files counted in
/// `pending`, so `lokr status` does not say `pending: 0` with a source on disk. It is not retried
/// on every tick, only when a new file joins it.
#[test]
fn a_failed_batch_stays_counted_and_retries_only_with_a_new_file() {
    let fx = Fixture::new();
    let box_7z = fx.dir().join("box.7z");
    let keys = unlocked_keys(&box_7z);
    let mut worker = fx.worker(&["*.pdf"], &keys);
    fs::write(&box_7z, b"not a 7z archive").unwrap();
    let a = fx.write("a.pdf", b"alpha");
    worker.on_event(closed(&a));
    worker.tick(later());
    assert!(a.exists(), "a failed batch leaves its file in place");
    assert_eq!(worker.current_state(), WatchState::Watching { pending: 1 });

    // With the archive fixed, a retry would succeed; none runs on a plain tick.
    fs::remove_file(&box_7z).unwrap();
    worker.tick(later() + DEBOUNCE);
    assert!(a.exists(), "the failed batch retried without a new file");
    assert_eq!(worker.current_state(), WatchState::Watching { pending: 1 });

    let b = fx.write("b.pdf", b"bravo");
    worker.on_event(closed(&b));
    worker.tick(later() + DEBOUNCE * 6);
    assert!(
        !a.exists() && !b.exists(),
        "the new file's batch carries the failed one"
    );
    assert_eq!(fx.archived().len(), 2);
    assert_eq!(worker.current_state(), WatchState::Watching { pending: 0 });
}

#[test]
fn start_keeps_the_others_when_one_path_is_missing() {
    let fx = Fixture::new();
    let missing = WatchConfig {
        path: fx.root().join("nope"),
        ..fx.config(&["*.pdf"])
    };
    let context = WatchContext {
        keys: Arc::new(Mutex::new(KeyStore::default())),
        runtime_dir: fx.runtime_dir(),
        add_seams: Arc::new(AddSeams::none()),
        seams: WatchSeams::none(),
    };
    let watchers = Watchers::start(&[missing, fx.config(&["*.pdf"])], &context);
    let status = watchers.status();
    assert_eq!(status.len(), 2);
    assert!(
        status[0].path.ends_with("nope")
            && matches!(&status[0].state, WatchState::Inactive { reason } if reason.contains("does not exist")),
        "{status:?}"
    );
    assert!(
        status[1].archive.ends_with("inbox/box.7z") && matches!(status[1].state, WatchState::WaitingForKey { .. }),
        "{status:?}"
    );
    let (watched, inactive) = (fx.dir().join("box.7z"), fx.root().join("nope/box.7z"));
    let mut store = context.keys.lock().unwrap();
    store.insert(watched.clone(), "watch-pw").unwrap();
    store.insert(inactive.clone(), "watch-pw").unwrap();
    assert_eq!(
        store.expire_idle(Duration::ZERO, &BTreeSet::new()),
        vec![inactive],
        "only the running watcher's key outlives the idle timeout"
    );
    assert!(store.has_key(&watched));
    drop(store);
    watchers.flush(&fx.dir().join("box.7z")).unwrap();
    watchers.shutdown();
    watchers.shutdown();
}

/// Implementation audit round 1, W5: an inactive watcher shows its archive by identity, like a
/// running one, so a configured `..` never reaches `lokr status`.
#[test]
fn an_inactive_watcher_shows_its_archive_by_identity() {
    let fx = Fixture::new();
    let roundabout = WatchConfig {
        path: fx.root().join("inbox/../inbox"),
        ..fx.config(&[])
    };
    let context = WatchContext {
        keys: Arc::new(Mutex::new(KeyStore::default())),
        runtime_dir: fx.runtime_dir(),
        add_seams: Arc::new(AddSeams::none()),
        seams: WatchSeams::none(),
    };
    let watchers = Watchers::start(&[roundabout], &context);
    let status = watchers.status();
    assert!(
        matches!(&status[0].state, WatchState::Inactive { reason } if reason.contains("no patterns")),
        "{status:?}"
    );
    assert_eq!(status[0].archive, fx.dir().join("box.7z").display().to_string());
    watchers.shutdown();
}

/// C3: an inactive watcher's path shows `~` expanded, like its archive.
#[test]
fn an_inactive_watcher_shows_its_path_with_home_expanded() {
    let fx = Fixture::new();
    let tilde = WatchConfig {
        path: PathBuf::from("~/lokr-no-such-dir"),
        ..fx.config(&["*.pdf"])
    };
    let context = WatchContext {
        keys: Arc::new(Mutex::new(KeyStore::default())),
        runtime_dir: fx.runtime_dir(),
        add_seams: Arc::new(AddSeams::none()),
        seams: WatchSeams::none(),
    };
    let watchers = Watchers::start(&[tilde], &context);
    let status = watchers.status();
    assert!(matches!(status[0].state, WatchState::Inactive { .. }), "{status:?}");
    assert!(
        !status[0].path.starts_with('~') && status[0].path.ends_with("/lokr-no-such-dir"),
        "{status:?}"
    );
    assert!(!status[0].archive.starts_with('~'), "{status:?}");
    watchers.shutdown();
}

/// D1: the watch never replaces. A re-downloaded `statement.pdf` with new bytes is kept as
/// `statement.lokr-<8 hex>.pdf`; the first one stays, and both sources go.
#[test]
fn a_re_downloaded_file_with_new_bytes_is_kept_both() {
    let fx = Fixture::new();
    let keys = unlocked_keys(&fx.dir().join("box.7z"));
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let first = fx.write("statement.pdf", b"november");
    worker.archive_batch(BTreeSet::from([first.clone()]));
    assert!(!first.exists());
    let second = fx.write("statement.pdf", b"december");
    worker.archive_batch(BTreeSet::from([second.clone()]));
    assert!(!second.exists(), "the kept-both source is deleted too");
    let kept_as = lokr_core::collision::conflict_name(
        "statement.pdf",
        &Sha256Digest::of(b"december"),
        lokr_core::collision::SuffixForm::Short,
    );
    assert_eq!(
        fx.archived(),
        BTreeMap::from([
            ("statement.pdf".to_string(), Sha256Digest::of(b"november")),
            (kept_as, Sha256Digest::of(b"december")),
        ])
    );
}

/// Staff-engineer audit, P1 (Phase 8): a batch whose `add` failed because the cached key was
/// replaced under it (`passwd` rekeyed the archive after the batch resolved the old key) is held,
/// and the new key that `passwd` caches releases it: the next tick retries with the new key, with
/// no new file and no unlock.
#[test]
fn a_batch_that_failed_with_a_replaced_key_retries_when_the_key_changes() {
    const NEW_PW: &str = "watch-test-new-password";
    let fx = Fixture::new();
    let box_7z = fx.dir().join("box.7z");
    let new_key = ArchiveKey::new(NEW_PW).unwrap();
    engine::add(
        &box_7z,
        &new_key,
        vec![engine::NewEntry::File {
            name: "old.pdf".into(),
            source: engine::EntrySource::Bytes(b"from before".to_vec()),
        }],
        engine::ClashRule::Replace,
        &engine::LockDir::new(fx.root()),
        &engine::WriteHooks::none(),
    )
    .unwrap();
    // The cache still holds the old password: the archive was rekeyed under the watcher.
    let keys = unlocked_keys(&box_7z);
    let mut worker = fx.worker(&["*.pdf"], &keys);
    let a = fx.write("a.pdf", b"alpha");
    worker.on_event(closed(&a));
    worker.tick(later());
    assert!(a.exists(), "the add with the old key failed");
    assert_eq!(worker.held, BTreeSet::from([a.clone()]));
    worker.tick(later() + DEBOUNCE);
    assert!(a.exists(), "no retry while the key is the same");

    keys.lock().unwrap().insert(box_7z.clone(), NEW_PW).unwrap();
    worker.tick(later() + DEBOUNCE * 2);
    assert!(!a.exists(), "the held batch was not retried with the new key");
    let names: Vec<String> = engine::open(&box_7z, &new_key)
        .unwrap()
        .entries()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(worker.current_state(), WatchState::Watching { pending: 0 });
}
