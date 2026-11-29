//! `checkin --prune` ([`SettleMode::FinishPruning`]) and the deleted names every settle reports.
//! The fixture archive holds `a.txt` and `d/b.txt`.

use super::*;

fn names(fx: &Fixture) -> Vec<String> {
    let mut names: Vec<String> = open(&fx.archive(), &key())
        .unwrap()
        .entries()
        .into_iter()
        .map(|e| e.name)
        .collect();
    names.sort();
    names
}

fn lost(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// Every file under `dir` with its bytes, for "the checkout survives unchanged".
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    tree::scan(dir)
        .unwrap()
        .into_iter()
        .map(|file| (file.name, fs::read(&file.path).unwrap()))
        .collect()
}

fn add_later(fx: &Fixture) {
    add(
        &fx.archive(),
        &key(),
        vec![NewEntry::File {
            name: "later.txt".into(),
            source: EntrySource::Bytes(b"added during the checkout".to_vec()),
        }],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
}

fn stamp_of(path: &Path) -> ArchiveStamp {
    ArchiveStamp::of(&fs::metadata(path).unwrap())
}

#[test]
fn the_manifest_records_the_archive_stamp_at_extract() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let before = stamp_of(&fx.archive());
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    assert_eq!(manifest.archive_stamp, Some(before));
    assert!(!manifest.lokr_unlinked);
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert_eq!(saved.archive_stamp, Some(before));
}

/// A lost file and a lost dir go in the same write as the edit; the dir takes its subtree.
#[test]
fn prune_removes_the_lost_names_with_the_edits() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    fs::remove_dir_all(dir.join("d")).unwrap();

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert_eq!(
        settled,
        Settled::CheckedIn {
            written: 1,
            saved_as: Vec::new(),
            deleted: lost(&["d"]),
            pruned: 1,
        }
    );
    assert_eq!(names(&fx), ["a.txt"]);
    assert_eq!(fx.contents()["a.txt"], sha(b"edited"));
    assert!(!dir.exists());
}

/// A deletion-only checkout writes: the archive shrinks with nothing to add.
#[test]
fn a_deletion_only_prune_writes() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::remove_file(dir.join("a.txt")).unwrap();

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert!(
        matches!(&settled, Settled::CheckedIn { written: 0, pruned: 1, deleted, .. } if *deleted == lost(&["a.txt"])),
        "{settled:?}"
    );
    assert_eq!(names(&fx), ["d/b.txt"]);
}

/// Plain checkin (and so expiry) keeps the deleted names in the archive and reports them.
#[test]
fn plain_checkin_keeps_the_deleted_names_and_lists_them() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::remove_file(dir.join("a.txt")).unwrap();
    fs::remove_dir_all(dir.join("d")).unwrap();

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::Finish)
        .unwrap();
    assert_eq!(
        settled,
        Settled::CheckedIn {
            written: 0,
            saved_as: Vec::new(),
            deleted: lost(&["a.txt", "d"]),
            pruned: 0,
        }
    );
    assert_eq!(names(&fx), ["a.txt", "d/b.txt"]);
}

/// The archive changed during the checkout: refused, writing nothing, not even the edit; the
/// checkout dir and its manifest are as they were.
#[test]
fn prune_refuses_an_archive_changed_since_the_checkout_and_changes_nothing() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    fs::remove_file(dir.join("d/b.txt")).unwrap();
    add_later(&fx);
    let archive_before = fs::read(fx.archive()).unwrap();
    let dir_before = snapshot(&dir);
    let manifest_before = fs::read(manifest_path(checkouts.root(), &manifest.id)).unwrap();

    let err = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap_err();
    assert!(
        format!("{err:#}").ends_with("changed since the checkout; pruned nothing"),
        "{err:#}"
    );
    assert_eq!(fs::read(fx.archive()).unwrap(), archive_before, "nothing written");
    assert_eq!(snapshot(&dir), dir_before);
    assert_eq!(
        fs::read(manifest_path(checkouts.root(), &manifest.id)).unwrap(),
        manifest_before
    );
    assert!(matches!(checkouts.lookup(&manifest.id).unwrap(), Lookup::Live { .. }));
}

/// Keyless expiry removed the unchanged files (a partial cleanup: the edit stays) and set
/// `lokr_unlinked` first; a later prune with the key is refused and changes nothing.
#[test]
fn prune_refuses_after_lokr_unlinked_files_itself() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    let settled = checkouts.settle(&manifest.id, None, SettleMode::Finish).unwrap();
    assert_eq!(
        settled,
        Settled::WaitingForKey {
            unsaved: 1,
            unlinked: 1
        }
    );
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert!(saved.lokr_unlinked, "set and saved before the unlink");

    let archive_before = fs::read(fx.archive()).unwrap();
    let dir_before = snapshot(&dir);
    let manifest_before = fs::read(manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert!(
        checkouts.needs_key(&manifest.id, false).unwrap(),
        "the edit still needs the key"
    );
    let err = checkouts.needs_key(&manifest.id, true).unwrap_err();
    assert_eq!(
        err.to_string(),
        "lokr removed files from this checkout itself; pruned nothing"
    );
    let err = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "lokr removed files from this checkout itself; pruned nothing"
    );
    assert_eq!(fs::read(fx.archive()).unwrap(), archive_before);
    assert_eq!(names(&fx), ["a.txt", "d/b.txt"], "every entry survives");
    assert_eq!(snapshot(&dir), dir_before);
    assert_eq!(
        fs::read(manifest_path(checkouts.root(), &manifest.id)).unwrap(),
        manifest_before
    );
}

/// A prune with no key unlinks nothing (so a resend with the key can still prune) and waits.
#[test]
fn prune_without_a_key_waits_and_unlinks_nothing() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::remove_file(dir.join("a.txt")).unwrap();
    assert!(checkouts.needs_key(&manifest.id, true).unwrap());
    assert!(
        !checkouts.needs_key(&manifest.id, false).unwrap(),
        "plain checkin of a deletion needs no key"
    );

    let settled = checkouts.settle(&manifest.id, None, SettleMode::FinishPruning).unwrap();
    assert_eq!(
        settled,
        Settled::WaitingForKey {
            unsaved: 0,
            unlinked: 0
        }
    );
    assert!(dir.join("d/b.txt").exists());
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert!(!saved.lokr_unlinked);

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert!(matches!(settled, Settled::CheckedIn { pruned: 1, .. }), "{settled:?}");
    assert_eq!(names(&fx), ["d/b.txt"]);
}

/// A reuse extends the checkout and keeps the stamp it was extracted with, so an archive changed
/// between the two checkouts still refuses the prune.
#[test]
fn a_reused_checkout_keeps_its_original_archive_stamp() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let first = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    add_later(&fx);
    let again = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(600))
        .unwrap();
    assert_eq!(again.id, first.id);
    assert!(again.expires_at > first.expires_at);
    assert_eq!(again.archive_stamp, first.archive_stamp);
    assert_ne!(again.archive_stamp, Some(stamp_of(&fx.archive())));

    fs::remove_file(checkouts.dir_of(&first.id).join("a.txt")).unwrap();
    let err = checkouts
        .settle(&first.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap_err();
    assert!(format!("{err:#}").contains("changed since the checkout"), "{err:#}");
    assert!(names(&fx).contains(&"a.txt".to_string()));
}

/// The checkout's own write-back (a SIGTERM save) moves the stamp, so a later prune is allowed;
/// a write by someone else before it does not move it, so the prune is still refused.
#[test]
fn the_checkouts_own_write_back_moves_the_stamp_and_another_writers_does_not() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::SaveOnly)
        .unwrap();
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert_eq!(saved.archive_stamp, Some(stamp_of(&fx.archive())));
    fs::remove_file(dir.join("d/b.txt")).unwrap();
    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert!(matches!(settled, Settled::CheckedIn { pruned: 1, .. }), "{settled:?}");
    assert_eq!(names(&fx), ["a.txt"]);

    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    add_later(&fx);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::SaveOnly)
        .unwrap();
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert_eq!(
        saved.archive_stamp, manifest.archive_stamp,
        "not moved past another writer"
    );
    fs::remove_file(dir.join("d/b.txt")).unwrap();
    let err = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap_err();
    assert!(format!("{err:#}").contains("changed since the checkout"), "{err:#}");
}

/// A prune whose publish could not be confirmed keeps the checkout, records the published stamp
/// and drops the pruned names from the manifest; the retry confirms and checks in.
#[test]
fn a_retry_after_an_uncertain_prune_publish_checks_in() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts().with_seams(CheckoutSeams {
        write: WriteHooks {
            after_rename: Some(Box::new(|_: &Path| Err(io::Error::other("injected dir fsync")))),
            ..WriteHooks::none()
        },
        ..CheckoutSeams::none()
    });
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    fs::remove_file(dir.join("d/b.txt")).unwrap();

    let err = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap_err();
    assert!(format!("{err:#}").contains("durability not confirmed"), "{err:#}");
    assert_eq!(names(&fx), ["a.txt"], "the prune was published");
    let saved = Manifest::load(&manifest_path(checkouts.root(), &manifest.id)).unwrap();
    assert_eq!(saved.archive_stamp, Some(stamp_of(&fx.archive())));
    assert!(!saved.entries.contains_key("d/b.txt"));
    assert!(dir.join("a.txt").exists(), "the checkout is kept");

    let checkouts = fx.checkouts();
    checkouts.recover().unwrap();
    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert!(
        matches!(&settled, Settled::CheckedIn { pruned: 0, deleted, .. } if deleted.is_empty()),
        "{settled:?}"
    );
    assert!(!dir.exists());
    assert_eq!(names(&fx), ["a.txt"]);
    assert_eq!(fx.contents()["a.txt"], sha(b"edited"));
}

/// Expiry and the shutdown save never prune, with the key cached.
#[test]
fn expiry_and_the_shutdown_save_never_prune() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::remove_file(dir.join("a.txt")).unwrap();
    fs::write(dir.join("new.txt"), b"new").unwrap();
    let keys = Mutex::new(KeyStore::default());
    crate::custody::unlock(&keys, &fx.archive(), PW).unwrap();

    expiry::save_on_shutdown(&keys, &checkouts);
    assert_eq!(names(&fx), ["a.txt", "d/b.txt", "new.txt"]);

    fx.clock.advance(Duration::from_secs(61));
    assert_eq!(checkouts.take_due().unwrap().0.len(), 1);
    expiry::expire(&keys, &checkouts, &manifest.id);
    assert!(!dir.exists(), "expired");
    assert_eq!(names(&fx), ["a.txt", "d/b.txt", "new.txt"]);
}

/// A manifest from before stamps (a checkout that outlived an upgrade) refuses a prune.
#[test]
fn prune_refuses_a_checkout_with_no_recorded_stamp() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let mut manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    manifest.archive_stamp = None;
    let err = check_prunable(&manifest).unwrap_err();
    assert!(err.to_string().contains("kept no record"), "{err}");
    assert!(err.to_string().ends_with("pruned nothing"), "{err}");
}

/// A checkout an expiry finished is still reported as checked in to a plain checkin, with its
/// archive.
#[test]
fn a_finished_checkout_remembers_its_archive() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    checkouts.settle(&manifest.id, None, SettleMode::Finish).unwrap();
    assert_eq!(
        checkouts.lookup(&manifest.id).unwrap(),
        Lookup::Finished { archive: fx.archive() }
    );
}
