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
    tree::scan(dir, &BTreeMap::new())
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
            deleted_unknown: false,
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
            deleted_unknown: false,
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

/// lokr removed the unchanged files (a checkin that gave up partway: the edit stays) and set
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
    lokr_unlinks_the_unchanged_files(&checkouts, &manifest.id);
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

/// Staff-engineer audit, P2 (Phase 9): after lokr removed the unchanged files itself, a
/// plain checkin cannot tell lokr's removals from the user's deletions, so it names none (a
/// `lokr rm` hint would remove files the user kept) and says why.
#[test]
fn a_plain_checkin_after_lokr_unlinked_files_names_no_deleted_files() {
    let fx = Fixture::new();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    fs::write(dir.join("a.txt"), b"edited").unwrap();
    lokr_unlinks_the_unchanged_files(&checkouts, &manifest.id);
    assert!(!dir.join("d/b.txt").exists(), "lokr removed the unchanged file");

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::Finish)
        .unwrap();
    assert!(
        matches!(&settled, Settled::CheckedIn { written: 1, deleted, deleted_unknown: true, .. } if deleted.is_empty()),
        "{settled:?}"
    );
    assert_eq!(names(&fx), ["a.txt", "d/b.txt"], "every entry survives");
}

/// Staff-engineer audit, P2 (Phase 9), won't fix: the manifest tracks files only, so an archived
/// empty dir removed from the checkout is not lost and `checkin --prune` keeps it, the mirror of
/// the Resolved Decision that an empty dir created in a checkout is not written back. A dir with
/// files under it is still pruned with them (`prune_removes_the_lost_names_with_the_edits`).
#[test]
fn prune_keeps_an_archived_empty_dir_removed_from_the_checkout() {
    let fx = Fixture::new();
    add(
        &fx.archive(),
        &key(),
        vec![NewEntry::Dir { name: "empty".into() }],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    assert!(dir.join("empty").is_dir(), "the empty dir is extracted");
    assert!(!manifest.entries.contains_key("empty"), "the manifest holds files only");
    fs::remove_dir(dir.join("empty")).unwrap();

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert!(
        matches!(&settled, Settled::CheckedIn { pruned: 0, deleted, .. } if deleted.is_empty()),
        "{settled:?}"
    );
    assert_eq!(names(&fx), ["a.txt", "d/b.txt", "empty"]);
}

/// A prune with no key unlinks nothing, so a resend with the key can still prune.
#[test]
fn prune_without_a_key_unlinks_nothing() {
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
    assert_eq!(settled, Settled::NoKey { unsaved: 0 });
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

/// Staff-engineer audit, P1 (Phase 9): a deletion-only prune whose publish could not be confirmed
/// leaves nothing to write back or prune on the retry, and the retry must still confirm the
/// archive's durability before it removes the checkout. A retry whose fsync fails again keeps
/// the checkout; the next one confirms and checks in.
#[test]
fn a_deletion_only_retry_after_an_uncertain_prune_publish_confirms_durability_first() {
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
    fs::remove_file(dir.join("d/b.txt")).unwrap();
    let err = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap_err();
    assert!(format!("{err:#}").contains("durability not confirmed"), "{err:#}");
    assert_eq!(names(&fx), ["a.txt"], "the prune was published");

    let syncs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&syncs);
    let checkouts = fx.checkouts().with_seams(CheckoutSeams {
        write: WriteHooks {
            before_unchanged_sync: Some(Box::new(move |_: &Path| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(io::Error::other("injected fsync, again"))
            })),
            ..WriteHooks::none()
        },
        ..CheckoutSeams::none()
    });
    checkouts.recover().unwrap();
    let settled = checkouts.settle(&manifest.id, Some(&key()), SettleMode::Finish);
    assert_eq!(syncs.load(std::sync::atomic::Ordering::SeqCst), 1, "the retry fsynced");
    let err = settled.unwrap_err();
    assert!(format!("{err:#}").contains("durability not confirmed"), "{err:#}");
    assert!(dir.join("a.txt").exists(), "the checkout is kept");
    assert!(
        checkouts.needs_key(&manifest.id, false).unwrap(),
        "confirming the publish needs the key"
    );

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

    assert!(expiry::save_live(&keys, &checkouts, "test").is_empty());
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

/// Staff-engineer audit, P1 (Phases 7/9): an entry named like a lokr helper file (`mv` to
/// `.report.lokr-tmp-42`, a merge, another tool's archive) is extracted into the checkout, so the
/// scan must see it. An untouched checkout loses nothing, prunes nothing, and checks in with the
/// entries intact and the dir gone.
#[test]
fn an_entry_named_like_a_lokr_helper_is_not_lost_from_an_untouched_checkout() {
    let fx = Fixture::new();
    let helper_named = [".report.lokr-tmp-42", "d/.c.txt.lokr-tmp-12", ".e.txt.lokr-del-7"];
    add(
        &fx.archive(),
        &key(),
        helper_named
            .iter()
            .map(|name| NewEntry::File {
                name: name.to_string(),
                source: EntrySource::Bytes(format!("kept: {name}").into_bytes()),
            })
            .collect(),
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    let before = names(&fx);
    let checkouts = fx.checkouts();
    let manifest = checkouts
        .checkout(&fx.archive(), &key(), Duration::from_secs(60))
        .unwrap();
    let dir = checkouts.dir_of(&manifest.id);
    for name in helper_named {
        assert!(dir.join(name).is_file(), "{name} extracted");
    }
    assert!(
        !checkouts.needs_key(&manifest.id, true).unwrap(),
        "nothing lost, nothing edited"
    );

    let settled = checkouts
        .settle(&manifest.id, Some(&key()), SettleMode::FinishPruning)
        .unwrap();
    assert!(
        matches!(&settled, Settled::CheckedIn { pruned: 0, deleted, .. } if deleted.is_empty()),
        "{settled:?}"
    );
    assert_eq!(names(&fx), before, "every entry survives");
    assert!(!dir.exists());
}

/// What a checkin that gives up partway leaves (`settle_locked` marks, then unlinks, then finds a
/// file changed three rounds running): `lokr_unlinked` saved, then the unchanged files gone.
fn lokr_unlinks_the_unchanged_files(checkouts: &Checkouts, id: &str) {
    let mut manifest = checkouts.state().unwrap().live[id].manifest.clone();
    checkouts.mark_unlinked(id, &mut manifest).unwrap();
    let unlinked = tree::unlink_saved(&checkouts.dir_of(id), &manifest.entries).unwrap();
    assert_eq!(unlinked, 1);
}
