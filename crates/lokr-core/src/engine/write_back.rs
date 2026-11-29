//! `write_back`: put a checkout's edited and new files into its archive, under the archive lock.
//!
//! The collision rule for checkout write-back: an edited file replaces its entry when the archive
//! entry still holds the content it had at checkout. When the entry changed since (another `add`
//! replaced it), or a new file's name is now taken, both are kept: the checked-out version is
//! written under the keep-both name (`collision::place_keep_both`), so another writer's change is
//! never overwritten. Content already in the archive at the chosen name is not written again.
//! Deleted files are not this function's business: a write-back never removes an entry it does
//! not replace.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::crypto::ArchiveKey;
use super::error::{EngineError, SpecProblem};
use super::hooks::WriteHooks;
use super::inventory::InventoryMismatch;
use super::lock::{LockDir, with_archive_lock};
use super::source::EntryKind;
use super::write::{EntrySource, NewEntry, Publish, WriteSpec, confirm_unchanged, open_existing, write_locked};
use crate::collision::{Placement, Slot, SuffixForm, conflict_name, place_keep_both};
use crate::digest::Sha256Digest;
use crate::entry::validate_entry_name;
use crate::identity::archive_identity;

/// One edited or new file of a checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteBackFile {
    /// Its entry name: the path relative to the checkout directory.
    pub name: String,
    /// The file in the checkout.
    pub path: PathBuf,
    /// What the archive held at this name when it was checked out; `None` for a new file.
    pub at_checkout: Option<Sha256Digest>,
    /// The file's content now, hashed by the caller to decide it changed.
    pub sha256: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteBackAction {
    /// The archive entry was as checked out; it now holds the edit.
    Replaced,
    /// The name was free; the file was added under it.
    Inserted,
    /// The name holds other content now; the file was added as `saved_as`.
    KeptBoth { saved_as: String },
    /// The same content already sits at `name` (the file's own name or its keep-both name).
    AlreadyThere { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteBackItem {
    pub name: String,
    pub action: WriteBackAction,
    /// The digest the archive holds for this file now: the one taken while it fed the encoder, or
    /// the caller's for [`WriteBackAction::AlreadyThere`].
    pub archived: Sha256Digest,
}

#[derive(Debug)]
pub struct WriteBackReport {
    /// One per input file, in input order.
    pub items: Vec<WriteBackItem>,
    /// `None` when every file was already there, nothing was written, and the archive and its
    /// directory were fsynced. `PublishedUncertain` when that fsync failed: the checkout is kept.
    pub publish: Option<Publish>,
}

/// Write `files` back to the archive at `archive` with `key`, under the archive's lock in `locks`.
pub fn write_back(
    archive: &Path,
    key: &ArchiveKey,
    files: Vec<WriteBackFile>,
    locks: &LockDir,
    hooks: &WriteHooks,
) -> Result<WriteBackReport, EngineError> {
    let archive = archive_identity(archive).map_err(|e| EngineError::io("cannot resolve archive", archive, e))?;
    log::debug!("write_back: {} files to {}", files.len(), archive.display());
    with_archive_lock(locks, &archive, || write_back_locked(&archive, key, files, hooks))
}

fn write_back_locked(
    archive: &Path,
    key: &ArchiveKey,
    files: Vec<WriteBackFile>,
    hooks: &WriteHooks,
) -> Result<WriteBackReport, EngineError> {
    let mut seen = BTreeSet::new();
    for file in &files {
        validate_entry_name(&file.name)?;
        if !seen.insert(file.name.as_str()) {
            return Err(EngineError::InvalidSpec {
                archive: archive.to_path_buf(),
                problem: SpecProblem::DuplicateName(file.name.clone()),
            });
        }
    }
    let mut existing = open_existing(archive, key)?;
    if existing.is_none() {
        log::warn!(
            "write_back: {} does not exist any more; it is created with the checkout's changes",
            archive.display()
        );
    }

    let present: BTreeMap<String, EntryKind> = existing
        .as_ref()
        .map(|open| open.entries().into_iter().map(|e| (e.name, e.kind)).collect())
        .unwrap_or_default();
    // Every name a placement can look at: the file's own and both keep-both forms.
    let candidates: BTreeSet<String> = files
        .iter()
        .flat_map(|file| {
            [
                file.name.clone(),
                conflict_name(&file.name, &file.sha256, SuffixForm::Short),
                conflict_name(&file.name, &file.sha256, SuffixForm::Full),
            ]
        })
        .filter(|name| matches!(present.get(name), Some(EntryKind::File | EntryKind::EmptyFile)))
        .collect();
    let digests = match existing.as_mut() {
        Some(open) if !candidates.is_empty() => open.hash_entries(&candidates)?.digests,
        _ => BTreeMap::new(),
    };
    let mut slots: BTreeMap<String, Slot> = present
        .iter()
        .filter_map(|(name, kind)| match kind {
            EntryKind::Dir => Some((name.clone(), Slot::Dir)),
            EntryKind::File | EntryKind::EmptyFile => digests.get(name).map(|d| (name.clone(), Slot::File(*d))),
        })
        .collect();

    let mut spec = WriteSpec::default();
    let mut planned = Vec::with_capacity(files.len());
    let mut targets = Vec::with_capacity(files.len());
    let mut taken_this_batch = BTreeSet::new();
    for file in files {
        let current = slots.get(&file.name).copied().unwrap_or(Slot::Free);
        let unchanged_since_checkout = file
            .at_checkout
            .is_some_and(|base| current == Slot::File(base) && base != file.sha256);
        let (action, target) = if unchanged_since_checkout && !taken_this_batch.contains(&file.name) {
            spec.remove.insert(file.name.clone());
            (WriteBackAction::Replaced, Some(file.name.clone()))
        } else {
            match place_keep_both(&file.name, &file.sha256, |name| {
                slots.get(name).copied().unwrap_or(Slot::Free)
            })? {
                Placement::Dedupe { name } => (WriteBackAction::AlreadyThere { name }, None),
                Placement::Insert { name } if name == file.name => (WriteBackAction::Inserted, Some(name)),
                Placement::Insert { name } => (WriteBackAction::KeptBoth { saved_as: name.clone() }, Some(name)),
            }
        };
        if let Some(target) = &target {
            slots.insert(target.clone(), Slot::File(file.sha256));
            taken_this_batch.insert(target.clone());
            spec.add.push(NewEntry::File {
                name: target.clone(),
                source: EntrySource::Path(file.path.clone()),
            });
        }
        log::debug!("write_back: {} -> {action:?}", file.name);
        targets.push(target);
        planned.push(WriteBackItem {
            name: file.name,
            action,
            archived: file.sha256,
        });
    }

    if spec.add.is_empty() {
        log::debug!("write_back: {} already holds every file", archive.display());
        return Ok(WriteBackReport {
            items: planned,
            publish: confirm_unchanged(archive, existing.as_ref(), hooks)?,
        });
    }
    let report = write_locked(archive, key, existing, spec, hooks)?;
    for (item, target) in planned.iter_mut().zip(&targets) {
        if let Some(target) = target {
            item.archived = report
                .written
                .get(target)
                .copied()
                .flatten()
                .ok_or_else(|| EngineError::Inventory {
                    archive: archive.to_path_buf(),
                    mismatch: InventoryMismatch::NotEncoded(target.clone()),
                })?;
        }
    }
    Ok(WriteBackReport {
        items: planned,
        publish: Some(report.publish),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs;

    use super::*;
    use crate::engine::{ClashRule, add, open};

    const PW: &str = "write-back-test-password";

    fn key() -> ArchiveKey {
        ArchiveKey::new(PW).unwrap()
    }

    fn bytes(name: &str, data: &[u8]) -> NewEntry {
        NewEntry::File {
            name: name.to_string(),
            source: EntrySource::Bytes(data.to_vec()),
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(entries: Vec<NewEntry>) -> Self {
            let fixture = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            add(
                &fixture.archive(),
                &key(),
                entries,
                ClashRule::Replace,
                &fixture.locks(),
                &WriteHooks::none(),
            )
            .unwrap();
            fixture
        }

        /// The test's own dir: these tests are not about where the lock lives.
        fn locks(&self) -> LockDir {
            LockDir::new(self.root())
        }

        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        fn archive(&self) -> PathBuf {
            self.root().join("box.7z")
        }

        /// A checkout file `name` holding `data`, checked out with `at_checkout` content.
        fn file(&self, name: &str, data: &[u8], at_checkout: Option<&[u8]>) -> WriteBackFile {
            let path = self.root().join(format!("co-{}", name.replace('/', "_")));
            fs::write(&path, data).unwrap();
            WriteBackFile {
                name: name.to_string(),
                path,
                at_checkout: at_checkout.map(Sha256Digest::of),
                sha256: Sha256Digest::of(data),
            }
        }

        fn contents(&self) -> BTreeMap<String, Sha256Digest> {
            let mut open = open(&self.archive(), &key()).unwrap();
            let names = open.entries().into_iter().map(|e| e.name).collect();
            open.hash_entries(&names).unwrap().digests
        }
    }

    fn sha(data: &[u8]) -> Sha256Digest {
        Sha256Digest::of(data)
    }

    /// Audit round 3 finding 2: a write-back that finds every file already there (a retry after
    /// `PublishedUncertain`) fsyncs the archive before reporting success, and reports
    /// `PublishedUncertain` when that fsync fails, so the checkout is kept.
    #[test]
    fn already_there_confirms_durability_before_success() {
        let fx = Fixture::new(vec![bytes("a.txt", b"alpha")]);
        let failing = WriteHooks {
            before_unchanged_sync: Some(Box::new(|_: &Path| Err(std::io::Error::other("injected fsync")))),
            ..WriteHooks::none()
        };
        let files = vec![fx.file("a.txt", b"alpha", None)];
        let report = write_back(&fx.archive(), &key(), files.clone(), &fx.locks(), &failing).unwrap();
        assert_eq!(
            report.items[0].action,
            WriteBackAction::AlreadyThere { name: "a.txt".into() }
        );
        assert!(
            matches!(report.publish, Some(Publish::PublishedUncertain { .. })),
            "{:?}",
            report.publish
        );

        let report = write_back(&fx.archive(), &key(), files, &fx.locks(), &WriteHooks::none()).unwrap();
        assert!(report.publish.is_none(), "{:?}", report.publish);
    }

    #[test]
    fn edit_of_an_unchanged_entry_replaces_it_and_new_files_are_inserted() {
        let fx = Fixture::new(vec![
            bytes("a.txt", b"alpha"),
            bytes("gone.txt", b"deleted in checkout"),
        ]);
        let files = vec![
            fx.file("a.txt", b"alpha edited", Some(b"alpha")),
            fx.file("sub/new.txt", b"brand new", None),
        ];
        let report = write_back(&fx.archive(), &key(), files, &fx.locks(), &WriteHooks::none()).unwrap();
        assert!(report.publish.as_ref().is_some_and(Publish::is_published));
        let actions: Vec<_> = report.items.iter().map(|i| i.action.clone()).collect();
        assert_eq!(actions, vec![WriteBackAction::Replaced, WriteBackAction::Inserted]);
        assert_eq!(report.items[0].archived, sha(b"alpha edited"));
        let expected: BTreeMap<String, Sha256Digest> = [
            ("a.txt", sha(b"alpha edited")),
            ("gone.txt", sha(b"deleted in checkout")),
            ("sub/new.txt", sha(b"brand new")),
        ]
        .into_iter()
        .map(|(n, d)| (n.to_string(), d))
        .collect();
        assert_eq!(
            fx.contents(),
            expected,
            "a file absent from the write-back is never removed"
        );
    }

    #[test]
    fn entry_changed_since_checkout_keeps_both() {
        let fx = Fixture::new(vec![bytes("a.txt", b"theirs")]);
        let mine = fx.file("a.txt", b"mine", Some(b"original at checkout"));
        let report = write_back(&fx.archive(), &key(), vec![mine], &fx.locks(), &WriteHooks::none()).unwrap();
        let saved_as = conflict_name("a.txt", &sha(b"mine"), SuffixForm::Short);
        assert_eq!(
            report.items[0].action,
            WriteBackAction::KeptBoth {
                saved_as: saved_as.clone()
            }
        );
        let contents = fx.contents();
        assert_eq!(contents["a.txt"], sha(b"theirs"), "the other writer's change survives");
        assert_eq!(contents[&saved_as], sha(b"mine"));
    }

    #[test]
    fn new_file_whose_name_was_taken_meanwhile_keeps_both() {
        let fx = Fixture::new(vec![bytes("n.txt", b"added by someone else")]);
        let report = write_back(
            &fx.archive(),
            &key(),
            vec![fx.file("n.txt", b"mine", None)],
            &fx.locks(),
            &WriteHooks::none(),
        )
        .unwrap();
        assert!(matches!(report.items[0].action, WriteBackAction::KeptBoth { .. }));
        assert_eq!(fx.contents()["n.txt"], sha(b"added by someone else"));
    }

    #[test]
    fn content_already_there_writes_nothing() {
        let fx = Fixture::new(vec![bytes("a.txt", b"same")]);
        let before = fs::read(fx.archive()).unwrap();
        let report = write_back(
            &fx.archive(),
            &key(),
            vec![fx.file("a.txt", b"same", Some(b"older"))],
            &fx.locks(),
            &WriteHooks::none(),
        )
        .unwrap();
        assert!(report.publish.is_none());
        assert_eq!(
            report.items[0].action,
            WriteBackAction::AlreadyThere { name: "a.txt".into() }
        );
        assert_eq!(fs::read(fx.archive()).unwrap(), before, "archive not rewritten");
    }

    #[test]
    fn duplicate_input_names_are_refused() {
        let fx = Fixture::new(vec![bytes("a.txt", b"a")]);
        let files = vec![fx.file("x.txt", b"1", None), fx.file("x.txt", b"2", None)];
        let err = write_back(&fx.archive(), &key(), files, &fx.locks(), &WriteHooks::none()).unwrap_err();
        assert!(matches!(err, EngineError::InvalidSpec { .. }), "{err}");
    }

    #[test]
    fn missing_archive_is_created_with_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("x");
        fs::write(&path, b"only").unwrap();
        let archive = root.join("gone.7z");
        let file = WriteBackFile {
            name: "x".into(),
            path,
            at_checkout: Some(sha(b"was")),
            sha256: sha(b"only"),
        };
        let report = write_back(&archive, &key(), vec![file], &LockDir::new(&root), &WriteHooks::none()).unwrap();
        assert_eq!(report.items[0].action, WriteBackAction::Inserted);
        assert!(archive.exists());
    }
}
