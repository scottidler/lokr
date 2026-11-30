#![allow(clippy::unwrap_used)]
use std::io;

use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{ClashRule, EntrySource, LockDir, NewEntry, add, open};

use super::clock::tests::ManualClock;
use super::*;
use crate::keystore::KeyStore;

const PW: &str = "checkout-test-password";

fn key() -> ArchiveKey {
    ArchiveKey::new(PW).unwrap()
}

struct Fixture {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
            clock: Arc::new(ManualClock::new()),
        };
        let file = |name: &str, bytes: &[u8]| NewEntry::File {
            name: name.to_string(),
            source: EntrySource::Bytes(bytes.to_vec()),
        };
        add(
            &fixture.archive(),
            &key(),
            vec![file("a.txt", b"alpha"), file("d/b.txt", b"bravo")],
            ClashRule::Replace,
            &fixture.locks(),
            &WriteHooks::none(),
        )
        .unwrap();
        fixture
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn archive(&self) -> PathBuf {
        self.root().join("box.7z")
    }

    /// The temp root plays lokr's runtime dir: the locks are in its `locks` dir, as the checkouts'.
    fn locks(&self) -> LockDir {
        crate::instance::prepare_lock_dir(&self.root(), nix::unistd::getuid().as_raw()).unwrap()
    }

    fn checkouts(&self) -> Checkouts {
        let clock: Arc<dyn Clock> = self.clock.clone();
        Checkouts::new(
            self.root().join("checkouts"),
            self.root(),
            nix::unistd::getuid().as_raw(),
            clock,
            Duration::from_secs(3600),
        )
    }

    fn contents(&self) -> BTreeMap<String, Sha256Digest> {
        let mut open = open(&self.archive(), &key()).unwrap();
        let names = open.entries().into_iter().map(|e| e.name).collect();
        open.hash_entries(&names).unwrap().digests
    }
}

fn sha(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::of(bytes)
}

#[test]
fn duration_is_for_else_default_and_never_zero() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    assert_eq!(checkouts.duration(None).unwrap(), Duration::from_secs(3600));
    assert_eq!(checkouts.duration(Some("5m")).unwrap(), Duration::from_secs(300));
    assert!(checkouts.duration(Some("0s")).is_err());
    assert!(checkouts.duration(Some("soon")).is_err());
    let err = format!("{:#}", checkouts.duration(Some("banana")).unwrap_err());
    assert_eq!(
        err,
        "bad duration \"banana\": use a number and a unit, like 30m, 2h or 1h 30m"
    );
}

#[test]
fn create_extracts_and_writes_the_manifest() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    assert_eq!(fs::read(dir.join("d/b.txt")).unwrap(), b"bravo");
    assert_eq!(manifest.entries["a.txt"], sha(b"alpha"));
    let on_disk = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert_eq!(on_disk, manifest);
    assert_eq!(
        checkouts.lookup(&manifest.id).unwrap(),
        Lookup::Live { archive: fx.archive() }
    );
}

#[test]
fn failed_extract_removes_the_partial_dir() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts().with_seams(CheckoutSeams {
        extract: ExtractHooks {
            after_entry: Some(Box::new(|_| Err(io::Error::other("No space left on device")))),
        },
        ..CheckoutSeams::none()
    });
    let err = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap_err();
    assert!(format!("{err:#}").contains("No space left on device"), "{err:#}");
    assert_eq!(fs::read_dir(checkouts.root()).unwrap().count(), 0);
    assert!(checkouts.is_empty().unwrap());
}

#[test]
fn live_of_lists_only_that_archives_checkouts() {
    let fx = Fixture::new();
    let other = fx.root().join("other.7z");
    add(
        &other,
        &key(),
        vec![NewEntry::File {
            name: "o.txt".to_string(),
            source: EntrySource::Bytes(b"oscar".to_vec()),
        }],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    let checkouts = fx.checkouts();
    assert!(checkouts.live_of(&fx.archive()).unwrap().is_empty());
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let elsewhere = checkouts.checkout(&other, &key(), Duration::from_secs(60)).unwrap();
    assert_eq!(
        checkouts.live_of(&fx.archive()).unwrap(),
        std::slice::from_ref(&first.id)
    );
    assert_eq!(checkouts.live_of(&other).unwrap(), [elsewhere.id]);
    assert_eq!(
        checkouts.settle(&first.id, Some(&key()), SettleMode::Finish).unwrap(),
        Settled::CheckedIn {
            written: 0,
            saved_as: Vec::new(),
            deleted: BTreeSet::new(),
            deleted_unknown: false,
            pruned: 0,
        }
    );
    assert!(
        checkouts.live_of(&fx.archive()).unwrap().is_empty(),
        "a checked-in checkout is not live"
    );
}

/// G5, inverting the old two-checkouts-two-ids rule: a second checkout of an archive returns the
/// live one, its edits intact, with the expiry extended to the later of the two deadlines and the
/// manifest saved with it. A shorter `--for` never shortens it.
#[test]
fn a_second_checkout_reuses_the_live_one_and_extends_to_the_later_deadline() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    fs::write(checkouts.dir_of(&first.id).join("a.txt"), b"edited").unwrap();
    fx.clock.advance(Duration::from_secs(10));

    let longer = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(600))
        .unwrap();
    assert_eq!(longer.id, first.id);
    assert_eq!(
        longer.expires_at,
        deadline(fx.clock.now(), Duration::from_secs(600)).unwrap()
    );
    assert_eq!(
        Manifest::load(&manifest_path(checkouts.root(), &first.id)).unwrap(),
        longer,
        "the extension is saved"
    );
    assert_eq!(fs::read(checkouts.dir_of(&first.id).join("a.txt")).unwrap(), b"edited");

    let shorter = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(5))
        .unwrap();
    assert_eq!(shorter.id, first.id);
    assert_eq!(shorter.expires_at, longer.expires_at, "never shortened");
    assert_eq!(checkouts.live_ids().unwrap(), [first.id]);
}

/// G5: an expired checkout, or one whose expiry is in flight, is not live: a checkout makes a
/// new one beside it.
#[test]
fn an_expired_or_expiring_checkout_is_not_reused() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let stale = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    fx.clock.advance(Duration::from_secs(61));
    let fresh = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    assert_ne!(fresh.id, stale.id, "an expired checkout is not reused");

    fx.clock.advance(Duration::from_secs(61));
    let due = checkouts.take_due().unwrap().0;
    assert_eq!(due.len(), 2);
    let newest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    assert!(
        !due.contains(&newest.id),
        "a checkout whose expiry is in flight is not reused"
    );
}

/// G5: `is_reusable` refuses a checkout whose expiry is in flight or due for a retry on its own,
/// not only through its expiry.
#[test]
fn an_expiring_checkout_is_never_reusable() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let mut state = checkouts.state().unwrap();
    let tracked = state.live.get_mut(&manifest.id).unwrap();
    assert!(is_reusable(tracked, fx.clock.now()));
    tracked.retry_at = Some(fx.clock.now());
    assert!(!is_reusable(tracked, fx.clock.now()));
    tracked.retry_at = None;
    tracked.in_flight = true;
    assert!(!is_reusable(tracked, fx.clock.now()));
}

/// G5: the candidate is re-checked once its op lock and the archive lock are held. One that
/// expired and was taken by the scheduler while the checkout waited is not extended; a new
/// checkout is made beside it.
#[test]
fn a_candidate_that_expires_while_the_checkout_waits_is_not_extended() {
    use std::sync::mpsc;
    let fx = Fixture::new();
    let checkouts = Arc::new(fx.checkouts());
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let op = Arc::clone(&checkouts.state().unwrap().live[&first.id].op);
    let held = op.lock().unwrap();
    let (done_tx, done_rx) = mpsc::channel::<Manifest>();
    let asker = {
        let (checkouts, archive) = (Arc::clone(&checkouts), fx.archive());
        std::thread::spawn(move || {
            done_tx
                .send(checkouts.checkout(&archive, &key(), Duration::from_secs(600)).unwrap())
                .unwrap();
        })
    };
    assert!(done_rx.recv_timeout(Duration::from_millis(300)).is_err());
    fx.clock.advance(Duration::from_secs(61));
    assert_eq!(checkouts.take_due().unwrap().0, std::slice::from_ref(&first.id));
    drop(held);
    let second = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    asker.join().unwrap();
    assert_ne!(second.id, first.id, "an expiring checkout was handed out");
    assert_eq!(
        checkouts.state().unwrap().live[&first.id].manifest.expires_at,
        first.expires_at,
        "the expiring checkout was not extended"
    );
}

/// G5 lock order: a checkout takes the candidate's op lock before the archive lock, so it waits
/// behind a settle of that checkout, then re-checks it. One checked in meanwhile is not handed
/// out; a new checkout is made instead.
#[test]
fn a_checkout_waits_behind_a_settle_and_does_not_reuse_what_it_removed() {
    use std::sync::mpsc;
    let fx = Fixture::new();
    let checkouts = Arc::new(fx.checkouts());
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let op = Arc::clone(&checkouts.state().unwrap().live[&first.id].op);
    let held = op.lock().unwrap();
    let (done_tx, done_rx) = mpsc::channel::<Manifest>();
    let asker = {
        let (checkouts, archive) = (Arc::clone(&checkouts), fx.archive());
        std::thread::spawn(move || {
            done_tx
                .send(checkouts.checkout(&archive, &key(), Duration::from_secs(60)).unwrap())
                .unwrap();
        })
    };
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the checkout did not wait for the op lock"
    );
    assert!(matches!(
        checkouts
            .settle_locked(&first.id, Some(&key()), SettleMode::Finish)
            .unwrap(),
        Settled::CheckedIn { .. }
    ));
    drop(held);
    let second = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    asker.join().unwrap();
    assert_ne!(second.id, first.id);
    assert!(checkouts.dir_of(&second.id).join("a.txt").exists());
    assert_eq!(checkouts.live_ids().unwrap(), [second.id]);
}

/// Implementation audit round 1, M1 (a): two checkouts that wait on the same candidate's op lock
/// while it settles end on one new checkout, not two. The second re-searches after its candidate
/// is gone and reuses what the first created.
#[test]
fn two_checkouts_waiting_behind_a_settle_end_on_one_new_checkout() {
    use std::sync::mpsc;
    let fx = Fixture::new();
    let checkouts = Arc::new(fx.checkouts());
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let op = Arc::clone(&checkouts.state().unwrap().live[&first.id].op);
    let held = op.lock().unwrap();
    let (done_tx, done_rx) = mpsc::channel::<Manifest>();
    let askers: Vec<_> = (0..2)
        .map(|_| {
            let (checkouts, archive, done_tx) = (Arc::clone(&checkouts), fx.archive(), done_tx.clone());
            std::thread::spawn(move || {
                done_tx
                    .send(checkouts.checkout(&archive, &key(), Duration::from_secs(60)).unwrap())
                    .unwrap();
            })
        })
        .collect();
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the checkouts did not wait for the op lock"
    );
    assert!(matches!(
        checkouts
            .settle_locked(&first.id, Some(&key()), SettleMode::Finish)
            .unwrap(),
        Settled::CheckedIn { .. }
    ));
    drop(held);
    let a = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let b = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    for asker in askers {
        asker.join().unwrap();
    }
    assert_ne!(a.id, first.id);
    assert_eq!(a.id, b.id, "two waiters made two checkouts of one archive");
    assert_eq!(checkouts.live_ids().unwrap(), [a.id]);
}

/// Implementation audit round 1, M1 (b): a checkout that finds a live checkout only under the
/// archive lock, with that checkout's op lock held elsewhere (another request that waits for this
/// archive lock), does not create a second one. It releases the archive lock, waits on the op
/// lock, and reuses the live one.
#[test]
fn a_checkout_finding_a_held_candidate_under_the_archive_lock_waits_and_reuses_it() {
    use std::sync::mpsc;
    let fx = Fixture::new();
    let checkouts = Arc::new(fx.checkouts());
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    // Hidden from the lock-free search, so the asker takes the no-candidate path.
    checkouts.state().unwrap().live.get_mut(&first.id).unwrap().in_flight = true;
    let (locked_tx, locked_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let holder = {
        let (archive, locks) = (fx.archive(), fx.locks());
        std::thread::spawn(move || {
            engine::with_archive_lock(&locks, &archive, || {
                locked_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(())
            })
            .unwrap();
        })
    };
    locked_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let (done_tx, done_rx) = mpsc::channel::<Manifest>();
    let asker = {
        let (checkouts, archive) = (Arc::clone(&checkouts), fx.archive());
        std::thread::spawn(move || {
            done_tx
                .send(checkouts.checkout(&archive, &key(), Duration::from_secs(60)).unwrap())
                .unwrap();
        })
    };
    // The asker searched, found nothing, and waits for the archive lock.
    std::thread::sleep(Duration::from_millis(300));
    let op = Arc::clone(&checkouts.state().unwrap().live[&first.id].op);
    let held = op.lock().unwrap();
    checkouts.state().unwrap().live.get_mut(&first.id).unwrap().in_flight = false;
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the checkout created beside a live checkout whose op lock was held"
    );
    drop(held);
    let second = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    asker.join().unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(checkouts.live_ids().unwrap(), [first.id]);
}

/// Implementation audit round 1, M2 (probe P-1): a checkout whose dir was moved away, or whose
/// manifest is gone, is not live. The next checkout makes a fresh dir instead of naming the
/// missing one.
#[test]
fn a_checkout_whose_dir_or_manifest_is_gone_is_not_reused() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(3600))
        .unwrap();
    let dir = checkouts.dir_of(&first.id);
    fs::rename(&dir, fx.root().join("saved")).unwrap();
    let second = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    assert_ne!(second.id, first.id, "a checkout whose dir is gone was handed out");
    assert_eq!(fs::read(checkouts.dir_of(&second.id).join("a.txt")).unwrap(), b"alpha");

    fs::remove_file(manifest_path(checkouts.root(), &second.id)).unwrap();
    let third = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    assert_ne!(third.id, second.id, "a checkout whose manifest is gone was handed out");
    assert!(checkouts.dir_of(&third.id).join("a.txt").is_file());
}

/// `rm`'s live-checkout check runs under the archive lock, so a checkout must hold that lock from
/// before its extract until it is registered: a second locker waits through the whole window.
#[test]
fn create_holds_the_archive_lock_until_the_checkout_is_registered() {
    use std::sync::mpsc;
    let fx = Fixture::new();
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
                .map_err(io::Error::other)
        })),
        ..CheckoutSeams::none()
    }));
    let creator = {
        let (checkouts, archive) = (Arc::clone(&checkouts), fx.archive());
        std::thread::spawn(move || checkouts.checkout(&archive, &key(), Duration::from_secs(60)).unwrap())
    };
    paused_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let (locked_tx, locked_rx) = mpsc::channel::<Vec<String>>();
    let locker = {
        let (checkouts, archive, locks) = (Arc::clone(&checkouts), fx.archive(), fx.locks());
        std::thread::spawn(move || {
            engine::with_archive_lock(&locks, &archive, || {
                locked_tx.send(checkouts.live_of(&archive).unwrap()).unwrap();
                Ok(())
            })
            .unwrap();
        })
    };
    assert!(
        locked_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the archive lock was free while a checkout was between extract and registration"
    );
    resume_tx.send(()).unwrap();
    let manifest = creator.join().unwrap();
    assert_eq!(
        locked_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        [manifest.id],
        "the waiting locker sees the checkout registered"
    );
    locker.join().unwrap();
}

/// Implementation audit round 3: a checkout queued behind a long write gets its full lifetime from
/// when it holds the lock, not from when it asked.
#[test]
fn a_checkout_waiting_for_the_lock_gets_its_full_duration() {
    use std::sync::mpsc;
    let fx = Fixture::new();
    let checkouts = Arc::new(fx.checkouts());
    let (locked_tx, locked_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let holder = {
        let (archive, locks) = (fx.archive(), fx.locks());
        std::thread::spawn(move || {
            engine::with_archive_lock(&locks, &archive, || {
                locked_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(())
            })
            .unwrap();
        })
    };
    locked_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let creator = {
        let (checkouts, archive) = (Arc::clone(&checkouts), fx.archive());
        std::thread::spawn(move || checkouts.checkout(&archive, &key(), Duration::from_secs(60)).unwrap())
    };
    std::thread::sleep(Duration::from_millis(300));
    fx.clock.advance(Duration::from_secs(600));
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    let manifest = creator.join().unwrap();
    assert_eq!(
        manifest.expires_at,
        deadline(fx.clock.now(), Duration::from_secs(60)).unwrap(),
        "the 600 s spent waiting for the lock is not taken from the 60 s checkout"
    );
}

#[test]
fn a_failing_before_track_seam_leaves_no_checkout() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts().with_seams(CheckoutSeams {
        before_track: Some(Box::new(|_| Err(io::Error::other("paused too long")))),
        ..CheckoutSeams::none()
    });
    let err = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap_err();
    assert!(format!("{err:#}").contains("paused too long"), "{err:#}");
    assert_eq!(
        fs::read_dir(checkouts.root()).unwrap().count(),
        0,
        "no dir, no manifest"
    );
    assert!(checkouts.is_empty().unwrap());
    engine::with_archive_lock(&fx.locks(), &fx.archive(), || Ok(())).unwrap();
}

/// Audit round 3 finding 8: when the partial dir cannot be removed, the error says so and names
/// it, instead of "nothing was left behind".
#[test]
fn failed_extract_reports_a_partial_dir_it_could_not_remove() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let checkouts = fx.checkouts().with_seams(CheckoutSeams {
        extract: ExtractHooks {
            after_entry: Some(Box::new(|file| {
                // A dir the cleanup cannot empty: a file under a read-only dir.
                let stuck = file.parent().unwrap().join("stuck");
                fs::create_dir_all(&stuck)?;
                fs::write(stuck.join("left.txt"), b"plaintext")?;
                fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500))?;
                Err(io::Error::other("No space left on device"))
            })),
        },
        ..CheckoutSeams::none()
    });
    let err = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap_err();
    let message = format!("{err:#}");
    assert!(!message.contains("nothing was left behind"), "{message}");
    assert!(message.contains("could not be removed"), "{message}");
    assert!(message.contains("No space left on device"), "{message}");
    assert!(checkouts.is_empty().unwrap());
    for stuck in walk_dirs(checkouts.root()) {
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn walk_dirs(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.push(path.clone());
            found.extend(walk_dirs(&path));
        }
    }
    found
}

/// Audit round 3 finding 8: a duration whose deadline is out of range is an error before any
/// plaintext is written: no checkout dir, no manifest.
#[test]
fn an_out_of_range_duration_fails_before_extracting() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    for duration in [Duration::MAX, Duration::from_secs(10_000 * 366 * 86_400)] {
        let err = checkouts.checkout(&fx.archive(), &key(), duration).unwrap_err();
        assert!(format!("{err:#}").contains("is too long"), "{err:#}");
        assert!(
            !checkouts.root().exists() || fs::read_dir(checkouts.root()).unwrap().count() == 0,
            "plaintext was written"
        );
        assert!(checkouts.is_empty().unwrap());
    }
}

/// Audit round 3 finding 8: a sub-second duration is not truncated into a deadline already due.
#[test]
fn a_sub_second_duration_is_not_due_at_once() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_millis(1))
        .unwrap();
    assert!(manifest.expires_at > fx.clock.now());
    assert!(checkouts.take_due().unwrap().0.is_empty());
}

/// Implementation audit round 3: checking out an archive held inside a checkout leaves nothing
/// beside `inner.7z` (its lock is in the runtime dir), so the outer checkin archives nothing new
/// and settles.
#[test]
fn a_nested_checkout_leaves_nothing_beside_the_inner_archive() {
    let fx = Fixture::new();
    let inner = fx.root().join("inner.7z");
    add(
        &inner,
        &key(),
        vec![NewEntry::File {
            name: "secret.txt".into(),
            source: EntrySource::Bytes(b"inner".to_vec()),
        }],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    add(
        &fx.archive(),
        &key(),
        vec![NewEntry::File {
            name: "inner.7z".into(),
            source: EntrySource::Bytes(fs::read(&inner).unwrap()),
        }],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    let before = fx.contents();
    let checkouts = fx.checkouts();
    let outer = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&outer.id);
    let listing = || {
        let mut names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before_nested = listing();
    let nested = checkouts
        .checkout(&dir.join("inner.7z"), &key(), Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        listing(),
        before_nested,
        "the nested checkout put nothing beside inner.7z"
    );

    let settled = checkouts.settle(&outer.id, Some(&key()), SettleMode::Finish).unwrap();
    assert_eq!(
        settled,
        Settled::CheckedIn {
            written: 0,
            saved_as: Vec::new(),
            deleted: BTreeSet::new(),
            deleted_unknown: false,
            pruned: 0,
        }
    );
    assert_eq!(fx.contents(), before, "nothing new is archived");
    assert!(!dir.exists(), "the outer checkout dir is gone");
    drop(nested);
}

#[test]
fn finish_writes_back_and_removes() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    fs::write(dir.join("new.txt"), b"new").unwrap();
    fs::remove_file(dir.join("d/b.txt")).unwrap();

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::Finish)
        .unwrap();
    assert_eq!(
        settled,
        Settled::CheckedIn {
            written: 2,
            saved_as: Vec::new(),
            deleted: ["d/b.txt".to_string()].into(),
            deleted_unknown: false,
            pruned: 0,
        }
    );
    assert!(!dir.exists());
    assert!(!manifest_path(checkouts.root(), &manifest.id).exists());
    assert_eq!(
        checkouts.lookup(&manifest.id).unwrap(),
        Lookup::Finished { archive: fx.archive() }
    );
    let contents = fx.contents();
    assert_eq!(contents["a.txt"], sha(b"edited"));
    assert_eq!(contents["new.txt"], sha(b"new"));
    assert_eq!(
        contents["d/b.txt"],
        sha(b"bravo"),
        "a deletion never shrinks the archive"
    );
    assert_eq!(
        checkouts
            .settle(&manifest.id, Some(&key()), SettleMode::Finish)
            .unwrap(),
        Settled::Gone
    );
}

/// A settle with no key and an edit touches nothing: no file is unlinked and nothing is marked
/// as removed by lokr, so a later prune is still allowed.
#[test]
fn finish_without_key_touches_nothing() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();

    let settled = checkouts.settle(&manifest.id, None, SettleMode::Finish).unwrap();
    assert_eq!(settled, Settled::NoKey { unsaved: 1 });
    assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"edited");
    assert_eq!(
        fs::read(dir.join("d/b.txt")).unwrap(),
        b"bravo",
        "the unchanged file stays"
    );
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert!(!saved.lokr_unlinked);
    assert_eq!(fx.contents()["a.txt"], sha(b"alpha"));
}

#[test]
fn finish_without_key_and_without_edits_needs_no_key() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    assert!(!checkouts.has_unsaved(&manifest.id).unwrap());
    let settled = checkouts.settle(&manifest.id, None, SettleMode::Finish).unwrap();
    assert!(matches!(settled, Settled::CheckedIn { written: 0, .. }), "{settled:?}");
}

#[test]
fn save_only_writes_back_keeps_the_checkout_and_records_what_was_saved() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::SaveOnly)
        .unwrap();
    assert_eq!(settled, Settled::Saved { written: 1 });
    assert!(dir.join("d/b.txt").exists() && dir.join("a.txt").exists());
    assert!(!checkouts.has_unsaved(&manifest.id).unwrap());
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert_eq!(saved.entries["a.txt"], sha(b"edited"));
    assert_eq!(fx.contents()["a.txt"], sha(b"edited"));
}

#[test]
fn take_due_follows_the_clock_and_skips_in_flight() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let (due, next) = checkouts.take_due().unwrap();
    assert!(due.is_empty());
    assert_eq!(next, Some(manifest.expires_at));

    fx.clock.advance(Duration::from_secs(61));
    assert_eq!(checkouts.take_due().unwrap().0, vec![manifest.id.clone()]);
    assert!(checkouts.take_due().unwrap().0.is_empty(), "in flight");
}

/// A failed discard retries on the scheduler after `ERROR_RETRY`.
#[test]
fn a_failed_expiry_retries_on_the_scheduler() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    fx.clock.advance(Duration::from_secs(61));
    assert_eq!(checkouts.take_due().unwrap().0, vec![manifest.id.clone()]);
    checkouts.attempt_done(&manifest.id, Attempt::Failed).unwrap();
    let (due, next) = checkouts.take_due().unwrap();
    assert!(due.is_empty(), "not before the retry time");
    assert_eq!(next, Some(fx.clock.now() + ERROR_RETRY));
    fx.clock.advance(ERROR_RETRY);
    assert_eq!(checkouts.take_due().unwrap().0, vec![manifest.id]);
}

/// No plaintext outlives its expiry: an archive that cannot be read fails the settle, so the
/// expiry deletes the checkout, edit included, and leaves the archive alone.
#[test]
fn expire_with_an_unreadable_archive_deletes_the_checkout() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    let keys = Mutex::new(KeyStore::default());
    crate::custody::unlock(&keys, &fx.archive(), PW).unwrap();
    fs::write(fx.archive(), b"not a 7z any more").unwrap();
    fx.clock.advance(Duration::from_secs(61));

    assert_eq!(checkouts.take_due().unwrap().0.len(), 1);
    expiry::expire(&keys, &checkouts, &manifest.id);
    assert!(!dir.exists(), "the checkout dir is deleted");
    assert!(!manifest_path(checkouts.root(), &manifest.id).exists());
    assert!(matches!(
        checkouts.lookup(&manifest.id).unwrap(),
        Lookup::Finished { .. }
    ));
    assert_eq!(fs::read(fx.archive()).unwrap(), b"not a 7z any more");
}

#[test]
fn expire_with_a_cached_key_checks_in_and_without_one_deletes() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    // Another password, so the cached key of box.7z does not open it.
    let other = fx.root().join("other.7z");
    let other_key = ArchiveKey::new("another-password").unwrap();
    add(
        &other,
        &other_key,
        vec![NewEntry::File {
            name: "a.txt".into(),
            source: EntrySource::Bytes(b"alpha".to_vec()),
        }],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    let kept = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let lost = checkouts.checkout(&other, &other_key, Duration::from_secs(60)).unwrap();
    for id in [&kept.id, &lost.id] {
        fs::write(checkouts.dir_of(id).join("a.txt"), b"edited").unwrap();
    }
    let other_before = fs::read(&other).unwrap();
    let keys = Mutex::new(KeyStore::default());
    crate::custody::unlock(&keys, &fx.archive(), PW).unwrap();
    fx.clock.advance(Duration::from_secs(61));

    assert_eq!(checkouts.take_due().unwrap().0.len(), 2);
    expiry::expire(&keys, &checkouts, &kept.id);
    expiry::expire(&keys, &checkouts, &lost.id);
    assert!(!checkouts.dir_of(&kept.id).exists());
    assert_eq!(
        fx.contents()["a.txt"],
        sha(b"edited"),
        "the cached key writes the edit back"
    );
    assert!(!checkouts.dir_of(&lost.id).exists(), "no key: deleted, edit included");
    assert!(!manifest_path(checkouts.root(), &lost.id).exists());
    assert_eq!(fs::read(&other).unwrap(), other_before, "nothing written without a key");
    assert!(checkouts.live_ids().unwrap().is_empty());
    assert!(checkouts.take_due().unwrap().0.is_empty(), "nothing left to retry");
}

#[test]
fn discard_deletes_the_dir_and_manifest_and_counts_the_edits() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    fs::write(dir.join("d/new.txt"), b"new").unwrap();

    assert_eq!(checkouts.discard(&manifest.id).unwrap(), 2);
    assert!(!dir.exists());
    assert!(!manifest_path(checkouts.root(), &manifest.id).exists());
    assert!(matches!(
        checkouts.lookup(&manifest.id).unwrap(),
        Lookup::Finished { .. }
    ));
    assert_eq!(
        checkouts.discard(&manifest.id).unwrap(),
        0,
        "a second discard is a no-op"
    );
}

#[test]
fn save_live_saves_with_cached_keys_only_and_names_the_unsaved() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();

    let unsaved = expiry::save_live(&Mutex::new(KeyStore::default()), &checkouts, "test");
    assert_eq!(unsaved, std::slice::from_ref(&manifest.id), "no key: named as unsaved");
    assert_eq!(fx.contents()["a.txt"], sha(b"alpha"), "no key, nothing written");
    assert!(dir.join("d/b.txt").exists(), "a shutdown never unlinks");

    let keys = Mutex::new(KeyStore::default());
    crate::custody::unlock(&keys, &fx.archive(), PW).unwrap();
    assert!(expiry::save_live(&keys, &checkouts, "test").is_empty());
    assert_eq!(fx.contents()["a.txt"], sha(b"edited"));
    assert!(dir.join("a.txt").exists() && dir.join("d/b.txt").exists());

    // A frozen store (the machine is going to sleep) has no key to save with.
    fs::write(dir.join("a.txt"), b"edited again").unwrap();
    keys.lock().unwrap().freeze();
    assert_eq!(
        expiry::save_live(&keys, &checkouts, "test"),
        std::slice::from_ref(&manifest.id)
    );
    assert_eq!(fx.contents()["a.txt"], sha(b"edited"), "frozen, nothing written");
}

#[test]
fn save_live_tracked_settles_every_live_id_and_drops_a_stale_one() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let other = fx.root().join("other.7z");
    fs::copy(fx.archive(), &other).unwrap();
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let second = checkouts.checkout(&other, &key(), Duration::from_secs(60)).unwrap();
    for id in [&first.id, &second.id] {
        fs::write(checkouts.dir_of(id).join("a.txt"), b"edited").unwrap();
    }
    let pending = expiry::Pending::default();
    pending.fill(["not-live".to_string()]);

    let unsaved = expiry::save_live_tracked(&Mutex::new(KeyStore::default()), &checkouts, "test", &pending);

    let mut both = vec![first.id, second.id];
    both.sort();
    assert_eq!(unsaved, both, "no key: both named as unsaved");
    assert!(pending.left().is_empty(), "left: {:?}", pending.left());
}

#[test]
fn pending_fill_replaces_the_set_and_left_is_ordered() {
    let pending = expiry::Pending::default();
    pending.fill(["b".to_string(), "a".to_string()]);
    assert_eq!(pending.left(), ["a", "b"]);
    pending.fill(["c".to_string()]);
    assert_eq!(pending.left(), ["c"], "a fill replaces, never adds");
    pending.fill(Vec::new());
    assert!(pending.left().is_empty());
}

#[test]
fn recover_picks_up_manifests_and_clears_half_states() {
    let fx = Fixture::new();
    let first = fx.checkouts();
    let other = fx.root().join("other.7z");
    fs::copy(fx.archive(), &other).unwrap();
    let live = first.checkout(&fx.archive(), &key(), Duration::from_secs(60)).unwrap();
    let gone = first.checkout(&other, &key(), Duration::from_secs(60)).unwrap();
    let root = first.root().to_path_buf();
    fs::remove_dir_all(first.dir_of(&gone.id)).unwrap();
    fs::create_dir(root.join("0badc0de")).unwrap();
    fs::write(root.join("0badc0de/plain.txt"), b"never handed out").unwrap();
    fs::write(root.join(".0123abcd.json.tmp"), b"{").unwrap();
    fs::create_dir(root.join("feedface")).unwrap();
    fs::write(root.join("feedface.json"), b"not json").unwrap();

    let second = fx.checkouts();
    assert_eq!(second.recover().unwrap(), 1);
    assert_eq!(second.live_ids().unwrap(), vec![live.id.clone()]);
    assert!(!manifest_path(&root, &gone.id).exists(), "manifest without dir removed");
    assert!(!root.join("0badc0de").exists(), "dir without manifest removed");
    assert!(!root.join(".0123abcd.json.tmp").exists());
    assert!(
        !root.join("feedface.json").exists() && !root.join("feedface").exists(),
        "an unreadable manifest is deleted with its dir"
    );
}

#[test]
fn recover_without_a_checkouts_dir_is_nothing() {
    let fx = Fixture::new();
    assert_eq!(fx.checkouts().recover().unwrap(), 0);
}

#[test]
fn status_reports_unsaved_edits() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let infos = checkouts.status().unwrap();
    assert_eq!(infos.len(), 1);
    assert!(!infos[0].unsaved_edits);
    assert_eq!(infos[0].expires_at, format_time(manifest.expires_at));
    fs::write(checkouts.dir_of(&manifest.id).join("x"), b"new").unwrap();
    assert!(checkouts.status().unwrap()[0].unsaved_edits);
}

#[tokio::test]
async fn scheduler_expires_a_due_checkout() {
    let fx = Fixture::new();
    let checkouts = Arc::new(fx.checkouts());
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    let keys = Arc::new(Mutex::new(KeyStore::default()));
    let task = tokio::spawn(expiry::run_scheduler(keys, Arc::clone(&checkouts)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(dir.exists(), "not due yet");

    fx.clock.advance(Duration::from_secs(61));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while dir.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "scheduler did not expire the checkout"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    task.abort();
}

mod prune;
