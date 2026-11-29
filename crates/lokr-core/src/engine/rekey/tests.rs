#![allow(clippy::unwrap_used)]
use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use super::*;
use crate::digest::Sha256Digest;
use crate::engine::{ClashRule, EntryInfo, EntrySource, NewEntry, PathHook, add, open};

const OLD: &str = "rekey-old-password";
const NEW: &str = "rekey-new-password";

fn old_key() -> ArchiveKey {
    ArchiveKey::new(OLD).unwrap()
}

fn new_key() -> ArchiveKey {
    ArchiveKey::new(NEW).unwrap()
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// An archive of two batches (two blocks), an empty file and a directory.
    fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(fixture.staging()).unwrap();
        fs::create_dir(fixture.root().join("locks")).unwrap();
        fixture.batch(vec![
            file("a.txt", b"alpha alpha alpha"),
            file("docs/b.txt", b"bravo"),
            NewEntry::Dir { name: "docs".into() },
            file("docs/empty.txt", b""),
        ]);
        fixture.batch(vec![file("c.bin", &[0xA5; 100_000])]);
        fixture
    }

    fn batch(&self, entries: Vec<NewEntry>) {
        add(
            &self.archive(),
            &old_key(),
            entries,
            ClashRule::Replace,
            &self.locks(),
            &WriteHooks::none(),
        )
        .unwrap();
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn archive(&self) -> PathBuf {
        self.root().join("box.7z")
    }

    fn staging(&self) -> PathBuf {
        self.root().join("staging")
    }

    fn locks(&self) -> LockDir {
        LockDir::new(self.root().join("locks"))
    }

    fn rekey(&self, hooks: &RekeyHooks) -> Result<RekeyReport, EngineError> {
        rekey(
            &self.archive(),
            RekeyKeys {
                old: &old_key(),
                new: &new_key(),
            },
            &self.staging(),
            &self.locks(),
            hooks,
            || Ok(()),
            |_| Ok(()),
        )
    }

    fn staging_is_empty(&self) -> bool {
        fs::read_dir(self.staging()).unwrap().next().is_none()
    }

    /// Every path beside the archive other than the archive and the two fixture dirs.
    fn strays(&self) -> Vec<String> {
        fs::read_dir(self.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !["box.7z", "staging", "locks"].contains(&name.as_str()))
            .collect()
    }

    fn file_digest(&self) -> Sha256Digest {
        Sha256Digest::of(&fs::read(self.archive()).unwrap())
    }
}

/// Every entry's name, kind and size, and every file's content digest.
fn snapshot(archive: &Path, key: &ArchiveKey) -> (Vec<EntryInfo>, BTreeMap<String, Sha256Digest>) {
    let mut open = open(archive, key).unwrap();
    let mut entries = open.entries();
    for entry in &mut entries {
        entry.crc32 = None;
        entry.block = None;
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let names: BTreeSet<String> = entries.iter().map(|e| e.name.clone()).collect();
    (entries, open.hash_entries(&names).unwrap().digests)
}

fn block_count(archive: &Path, key: &ArchiveKey) -> usize {
    open(archive, key).unwrap().archive().blocks.len()
}

fn hook(run: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static) -> Option<PathHook> {
    Some(Box::new(run))
}

#[test]
fn rekey_reencrypts_every_block_under_the_new_key_and_keeps_the_entries() {
    let fixture = Fixture::new();
    let before = snapshot(&fixture.archive(), &old_key());
    assert_eq!(block_count(&fixture.archive(), &old_key()), 2);

    let report = fixture.rekey(&RekeyHooks::none()).unwrap();
    assert!(report.publish.is_published());
    assert_eq!((report.files, report.blocks), (3, 2));
    assert_eq!(report.staged_bytes, 17 + 5 + 100_000);
    assert_eq!(report.verify_blocks_decoded, 2);

    assert_eq!(snapshot(&fixture.archive(), &new_key()), before);
    assert_eq!(
        block_count(&fixture.archive(), &new_key()),
        2,
        "one block per source block"
    );
    assert!(matches!(
        open(&fixture.archive(), &old_key()),
        Err(EngineError::WrongPassword { .. })
    ));
    assert!(fixture.staging_is_empty(), "staging left behind");
    assert!(fixture.strays().is_empty(), "{:?}", fixture.strays());
}

#[test]
fn rekey_keeps_entry_times() {
    let fixture = Fixture::new();
    let times = |key: &ArchiveKey| -> Vec<(String, u64)> {
        open(&fixture.archive(), key)
            .unwrap()
            .archive()
            .files
            .iter()
            .map(|entry| (entry.name().to_string(), u64::from(entry.last_modified_date)))
            .collect()
    };
    let before = times(&old_key());
    fixture.rekey(&RekeyHooks::none()).unwrap();
    let mut after = times(&new_key());
    let mut before = before;
    before.sort();
    after.sort();
    assert_eq!(after, before);
}

/// Phase 8 criterion: a staged file changed between staging and encode fails the gate, which runs
/// on the decode-time digests before the publish. The archive is untouched and still opens with
/// the old password.
#[test]
fn a_staged_file_changed_before_the_encode_fails_the_rekey_and_keeps_the_archive() {
    let fixture = Fixture::new();
    let before = fixture.file_digest();
    let hooks = RekeyHooks {
        after_staged: hook(|staging| {
            for entry in fs::read_dir(staging)? {
                let path = entry?.path();
                if fs::metadata(&path)?.len() == 5 {
                    fs::write(&path, b"BRAVO")?;
                }
            }
            Ok(())
        }),
        ..RekeyHooks::none()
    };
    let err = fixture.rekey(&hooks).unwrap_err();
    let EngineError::NotPublished { cause, .. } = &err else {
        panic!("expected NotPublished, got {err:?}");
    };
    assert!(
        matches!(
            **cause,
            EngineError::Inventory {
                mismatch: InventoryMismatch::Sha256Differs { ref name, .. },
                ..
            } if name == "docs/b.txt"
        ),
        "{cause:?}"
    );
    assert_eq!(fixture.file_digest(), before, "the archive changed");
    open(&fixture.archive(), &old_key()).unwrap();
    assert!(fixture.staging_is_empty(), "staging left behind");
    assert!(fixture.strays().is_empty(), "{:?}", fixture.strays());
}

/// The control for the test above: the same hook writing the same bytes back passes.
#[test]
fn a_staged_file_rewritten_with_the_same_bytes_passes() {
    let fixture = Fixture::new();
    let hooks = RekeyHooks {
        after_staged: hook(|staging| {
            for entry in fs::read_dir(staging)? {
                let path = entry?.path();
                if fs::metadata(&path)?.len() == 5 {
                    fs::write(&path, b"bravo")?;
                }
            }
            Ok(())
        }),
        ..RekeyHooks::none()
    };
    assert!(fixture.rekey(&hooks).unwrap().publish.is_published());
}

#[test]
fn too_little_free_space_refuses_before_anything_is_staged() {
    let fixture = Fixture::new();
    let before = fixture.file_digest();
    let measured = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&measured);
    let hooks = RekeyHooks {
        free_space: Some(Box::new(move |dir| {
            *seen.lock().unwrap() = Some(dir.to_path_buf());
            Ok(1000)
        })),
        after_staged: hook(|_| panic!("staged despite the refusal")),
        ..RekeyHooks::none()
    };
    let err = fixture.rekey(&hooks).unwrap_err();
    let EngineError::NoSpace { free, needed, dir, .. } = &err else {
        panic!("expected NoSpace, got {err:?}");
    };
    assert_eq!((*free, *needed), (1000, 100_022));
    assert_eq!(dir, &fixture.staging());
    assert_eq!(measured.lock().unwrap().as_deref(), Some(fixture.staging().as_path()));
    let message = err.to_string();
    assert!(
        message.starts_with("not enough space in ") && message.contains("1000 bytes free, 100022 bytes needed"),
        "{message}"
    );
    assert_eq!(fixture.file_digest(), before);
    assert!(fixture.staging_is_empty());
}

#[test]
fn exactly_enough_free_space_is_enough() {
    let fixture = Fixture::new();
    let hooks = RekeyHooks {
        free_space: Some(Box::new(|_| Ok(100_022))),
        ..RekeyHooks::none()
    };
    assert!(fixture.rekey(&hooks).unwrap().publish.is_published());
}

/// A publish that fails (the before-rename point) leaves the old archive, opening with the old
/// password, and never runs the caller's `published` step.
#[test]
fn a_failed_publish_keeps_the_old_archive_and_skips_the_published_step() {
    let fixture = Fixture::new();
    let before = fixture.file_digest();
    let hooks = RekeyHooks {
        write: WriteHooks {
            before_rename: hook(|_| Err(io::Error::other("injected"))),
            ..WriteHooks::none()
        },
        ..RekeyHooks::none()
    };
    let ran = Cell::new(false);
    let err = rekey(
        &fixture.archive(),
        RekeyKeys {
            old: &old_key(),
            new: &new_key(),
        },
        &fixture.staging(),
        &fixture.locks(),
        &hooks,
        || Ok::<(), EngineError>(()),
        |_| {
            ran.set(true);
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::NotPublished { .. }), "{err:?}");
    assert!(!ran.get(), "published ran after a failed publish");
    assert_eq!(fixture.file_digest(), before);
    open(&fixture.archive(), &old_key()).unwrap();
    assert!(fixture.staging_is_empty());
    assert!(fixture.strays().is_empty(), "{:?}", fixture.strays());
}

#[test]
fn the_published_step_sees_the_publish_and_its_error_is_returned() {
    let fixture = Fixture::new();
    let err = rekey(
        &fixture.archive(),
        RekeyKeys {
            old: &old_key(),
            new: &new_key(),
        },
        &fixture.staging(),
        &fixture.locks(),
        &RekeyHooks::none(),
        || Ok::<(), Refused>(()),
        |publish| Err(Refused(format!("published: {}", publish.is_published()))),
    )
    .unwrap_err();
    assert_eq!(err, Refused("published: true".to_string()));
    // The archive was published before the step ran.
    open(&fixture.archive(), &new_key()).unwrap();
}

/// A caller's own error type, as the daemon's `eyre::Report` is.
#[derive(Debug, PartialEq, Eq)]
struct Refused(String);

impl From<EngineError> for Refused {
    fn from(e: EngineError) -> Self {
        Self(e.to_string())
    }
}

#[test]
fn a_guard_refusal_stages_and_writes_nothing() {
    let fixture = Fixture::new();
    let before = fixture.file_digest();
    let hooks = RekeyHooks {
        after_staged: hook(|_| panic!("staged despite the guard")),
        ..RekeyHooks::none()
    };
    let err = rekey(
        &fixture.archive(),
        RekeyKeys {
            old: &old_key(),
            new: &new_key(),
        },
        &fixture.staging(),
        &fixture.locks(),
        &hooks,
        || Err(Refused("live checkout".to_string())),
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err, Refused("live checkout".to_string()));
    assert_eq!(fixture.file_digest(), before);
}

#[test]
fn a_wrong_old_key_or_a_missing_archive_is_refused() {
    let fixture = Fixture::new();
    let wrong = ArchiveKey::new("not the password").unwrap();
    let err = rekey(
        &fixture.archive(),
        RekeyKeys {
            old: &wrong,
            new: &new_key(),
        },
        &fixture.staging(),
        &fixture.locks(),
        &RekeyHooks::none(),
        || Ok::<(), EngineError>(()),
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::WrongPassword { .. }), "{err:?}");

    let missing = fixture.root().join("missing.7z");
    let err = rekey(
        &missing,
        RekeyKeys {
            old: &old_key(),
            new: &new_key(),
        },
        &fixture.staging(),
        &fixture.locks(),
        &RekeyHooks::none(),
        || Ok::<(), EngineError>(()),
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::NoArchive { .. }), "{err:?}");
}

#[test]
fn a_staged_reader_opens_on_first_read_and_closes_at_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("1");
    let mut reader = StagedReader::new(path.clone());
    // Not opened yet: the file may appear after the reader is made.
    fs::write(&path, b"abc").unwrap();
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"abc");
    assert!(reader.file.is_none() && reader.done);
    assert_eq!(reader.read(&mut [0u8; 4]).unwrap(), 0);

    let mut missing = StagedReader::new(dir.path().join("missing"));
    assert_eq!(missing.read(&mut [0u8; 4]).unwrap_err().kind(), io::ErrorKind::NotFound);
}
