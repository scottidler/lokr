#![allow(clippy::unwrap_used)]
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{
    Archive, ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password,
    SIGNATURE_HEADER_SIZE, SourceReader,
};

use super::*;
use crate::engine::{
    ClashRule, EntryKind, EntrySource, KDF_NUM_CYCLES_POWER, LockDir, NewEntry, add, header_is_encrypted, open,
};
use crate::testdata;

const PASSWORD: &str = "remove-test-password";

fn key() -> ArchiveKey {
    ArchiveKey::new(PASSWORD).unwrap()
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

fn dir(name: &str) -> NewEntry {
    NewEntry::Dir { name: name.to_string() }
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|name| name.to_string()).collect()
}

struct Fixture {
    dir: tempfile::TempDir,
    locks_dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            locks_dir: tempfile::tempdir().unwrap(),
        }
    }

    fn locks(&self) -> LockDir {
        LockDir::new(self.locks_dir.path())
    }

    fn archive(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join("box.7z")
    }

    /// One `add` call: one batch, so one new solid block for its files with data.
    fn batch(&self, entries: Vec<NewEntry>) {
        let report = add(
            &self.archive(),
            &key(),
            entries,
            ClashRule::Replace,
            &self.locks(),
            &WriteHooks::none(),
        )
        .unwrap();
        assert!(report.publish.as_ref().is_none_or(Publish::is_published));
    }

    /// Every path in the archive's directory other than the archive.
    fn strays(&self) -> Vec<String> {
        fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "box.7z")
            .collect()
    }
}

/// Remove exactly `list`, whatever the inventory holds.
fn remove_names(fx: &Fixture, archive: &Path, list: &[&str]) -> Result<RemoveReport, EngineError> {
    let chosen = names(list);
    remove(
        archive,
        &key(),
        |_: &[EntryInfo]| Ok(chosen),
        &fx.locks(),
        &WriteHooks::none(),
    )
}

/// Every entry's kind and bytes, read back through sevenz's own reader, not lokr's.
fn contents(archive: &Path) -> BTreeMap<String, (EntryKind, Vec<u8>)> {
    let mut reader = ArchiveReader::open(archive, Password::from(PASSWORD)).unwrap();
    let mut out = BTreeMap::new();
    reader
        .for_each_entries(|entry, data| {
            let mut bytes = Vec::new();
            data.read_to_end(&mut bytes)?;
            let kind = if entry.is_directory() {
                EntryKind::Dir
            } else if entry.has_stream() {
                EntryKind::File
            } else {
                EntryKind::EmptyFile
            };
            assert!(out.insert(entry.name().to_string(), (kind, bytes)).is_none());
            Ok(true)
        })
        .unwrap();
    out
}

fn files(pairs: &[(&str, &[u8])]) -> BTreeMap<String, (EntryKind, Vec<u8>)> {
    pairs
        .iter()
        .map(|(name, bytes)| (name.to_string(), (EntryKind::File, bytes.to_vec())))
        .collect()
}

/// The raw packed bytes of `block`, read with sevenz's public offsets.
fn packed_bytes(archive: &Path, block: usize) -> Vec<u8> {
    let mut file = File::open(archive).unwrap();
    let parsed = Archive::read(&mut file, &Password::from(PASSWORD)).unwrap();
    let firsts = parsed.stream_map.block_first_pack_stream_index();
    let first = firsts[block];
    let end = firsts.get(block + 1).copied().unwrap_or(parsed.pack_sizes().len());
    let mut out = Vec::new();
    for stream in first..end {
        let offset = SIGNATURE_HEADER_SIZE + parsed.pack_pos() + parsed.stream_map.pack_stream_offsets()[stream];
        file.seek(SeekFrom::Start(offset)).unwrap();
        let mut buf = vec![0u8; parsed.pack_sizes()[stream] as usize];
        file.read_exact(&mut buf).unwrap();
        out.extend(buf);
    }
    out
}

fn block_count(archive: &Path) -> usize {
    let mut file = File::open(archive).unwrap();
    Archive::read(&mut file, &Password::from(PASSWORD))
        .unwrap()
        .blocks
        .len()
}

/// The block of each entry with data, by name.
fn block_of(archive: &Path) -> BTreeMap<String, usize> {
    open(archive, &key())
        .unwrap()
        .entries()
        .into_iter()
        .filter_map(|entry| entry.block.map(|block| (entry.name, block)))
        .collect()
}

/// An archive lokr's policy accepts, written by sevenz directly so its names can be ones lokr
/// would never write.
fn accepted_foreign(path: &Path, files: &[(&str, &[u8])]) {
    let mut writer = ArchiveWriter::create(path).unwrap();
    let mut aes = AesEncoderOptions::new(Password::from(PASSWORD));
    aes.num_cycles_power = KDF_NUM_CYCLES_POWER;
    writer.set_content_methods(vec![
        EncoderConfiguration::from(aes),
        EncoderConfiguration::new(EncoderMethod::LZMA2),
    ]);
    writer.set_encrypt_header(true);
    let entries = files.iter().map(|(name, _)| ArchiveEntry::new_file(name)).collect();
    let readers = files.iter().map(|(_, bytes)| SourceReader::new(*bytes)).collect();
    writer.push_archive_entries(entries, readers).unwrap();
    writer.finish().unwrap();
}

// ---- the Phase 2 named tests ----

#[test]
fn remove_whole_block_decodes_nothing() {
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![file("a.txt", b"alpha"), file("b.txt", b"bravo")]);
    fx.batch(vec![file("c.txt", b"charlie")]);
    let kept_block = packed_bytes(&archive, 1);

    let report = remove_names(&fx, &archive, &["a.txt", "b.txt"]).unwrap();

    assert_eq!(report.removed, names(&["a.txt", "b.txt"]));
    assert!(report.publish.is_published());
    assert_eq!(
        report.source_blocks_decoded, 0,
        "a block with no survivors is never decoded"
    );
    assert_eq!(report.dropped_blocks, 1);
    assert_eq!(report.raw_copied_blocks, 1);
    assert_eq!(block_count(&archive), 1);
    assert_eq!(packed_bytes(&archive, 0), kept_block, "the other block is raw-copied");
    assert_eq!(contents(&archive), files(&[("c.txt", b"charlie")]));
}

#[test]
fn remove_from_shared_block_reencodes_only_survivors() {
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![file("x.txt", b"xray")]);
    fx.batch(vec![
        file("a.txt", b"alpha"),
        file("b.txt", b"bravo"),
        file("c.txt", b"charlie"),
    ]);
    let untouched = packed_bytes(&archive, 0);

    let report = remove_names(&fx, &archive, &["a.txt"]).unwrap();

    assert_eq!(report.removed, names(&["a.txt"]));
    assert_eq!(report.source_blocks_decoded, 1, "only the shared block is decoded");
    assert_eq!(report.raw_copied_blocks, 1);
    assert_eq!(report.dropped_blocks, 0);
    assert_eq!(
        packed_bytes(&archive, 0),
        untouched,
        "the untouched block is raw-copied"
    );
    let blocks = block_of(&archive);
    assert_eq!(blocks["x.txt"], 0);
    assert_eq!(
        (blocks["b.txt"], blocks["c.txt"]),
        (1, 1),
        "the survivors share one re-encoded block"
    );
    assert_eq!(
        contents(&archive),
        files(&[("b.txt", b"bravo"), ("c.txt", b"charlie"), ("x.txt", b"xray")])
    );
}

#[test]
fn remove_every_entry_leaves_a_valid_empty_archive() {
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![dir("docs"), file("docs/a.txt", b"alpha"), file("empty", b"")]);
    fx.batch(vec![file("b.txt", b"bravo")]);

    let report = remove_names(&fx, &archive, &["docs", "docs/a.txt", "empty", "b.txt"]).unwrap();

    assert_eq!(report.removed.len(), 4);
    assert_eq!(report.source_blocks_decoded, 0);
    assert_eq!(report.dropped_blocks, 2);
    assert_eq!(report.raw_copied_blocks, 0);
    assert!(
        header_is_encrypted(&archive).unwrap(),
        "the emptied archive keeps an encrypted header"
    );
    let reopened = open_accepted(&archive, &key()).unwrap();
    assert!(reopened.entries().is_empty(), "{:?}", reopened.entries());
    assert_eq!(block_count(&archive), 0);
    assert!(contents(&archive).is_empty());

    fx.batch(vec![file("later.txt", b"later")]);
    assert_eq!(contents(&archive), files(&[("later.txt", b"later")]));
    assert!(header_is_encrypted(&archive).unwrap());
}

#[test]
fn remove_nothing_selected_leaves_archive_byte_identical() {
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![file("a.txt", b"alpha"), file("b.txt", b"bravo")]);
    let before = fs::read(&archive).unwrap();

    let mut seen = Vec::new();
    let err = remove(
        &archive,
        &key(),
        |entries: &[EntryInfo]| -> Result<BTreeSet<String>, EngineError> {
            seen = entries.iter().map(|entry| entry.name.clone()).collect();
            Ok(BTreeSet::new())
        },
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();

    assert_eq!(seen, ["a.txt", "b.txt"], "the selector sees the inventory");
    assert!(
        matches!(
            err,
            EngineError::InvalidSpec {
                problem: SpecProblem::NothingSelected,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(fs::read(&archive).unwrap(), before, "nothing is written");
    assert!(fx.strays().is_empty(), "{:?}", fx.strays());
}

#[test]
fn remove_mixed_blocks_raw_reencode_and_drop() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let big = testdata::incompressible("remove-mixed-survivor", 65_536 + 4_097);
    // Block 0 (C): dropped, and it sits before the retained raw block.
    fx.batch(vec![file("c/one.bin", b"c-one"), file("c/two.bin", b"c-two")]);
    // Block 1 (A): raw-copied; it moves down to block 0.
    fx.batch(vec![file("a/one.txt", b"a-one"), file("a/two.txt", b"a-two")]);
    // Block 2 (B): part removed beside a survivor over 64 KiB.
    fx.batch(vec![
        file("b/big.bin", &big),
        file("b/gone.txt", b"b-gone"),
        file("b/kept.txt", b"b-kept"),
    ]);
    let block_a = packed_bytes(&archive, 1);

    let report = remove_names(&fx, &archive, &["c/one.bin", "c/two.bin", "b/gone.txt"]).unwrap();

    assert_eq!(report.dropped_blocks, 1, "block C is dropped");
    assert_eq!(report.raw_copied_blocks, 1, "block A is raw-copied");
    assert_eq!(report.source_blocks_decoded, 1, "only block B is decoded");
    assert_eq!(block_count(&archive), 2);
    assert_eq!(
        packed_bytes(&archive, 0),
        block_a,
        "block A's packed bytes are unchanged"
    );
    let blocks = block_of(&archive);
    assert_eq!((blocks["a/one.txt"], blocks["a/two.txt"]), (0, 0));
    assert_eq!((blocks["b/big.bin"], blocks["b/kept.txt"]), (1, 1));
    assert_eq!(
        contents(&archive),
        files(&[
            ("a/one.txt", b"a-one"),
            ("a/two.txt", b"a-two"),
            ("b/big.bin", &big),
            ("b/kept.txt", b"b-kept"),
        ])
    );
}

// ---- edges ----

#[test]
fn remove_refuses_a_missing_archive_before_select() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let mut ran = false;
    let err = remove(
        &archive,
        &key(),
        |_: &[EntryInfo]| -> Result<BTreeSet<String>, EngineError> {
            ran = true;
            Ok(names(&["a"]))
        },
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(!ran, "the selector must not run");
    assert!(matches!(err, EngineError::NoArchive { .. }), "{err:?}");
    assert_eq!(err.to_string(), format!("no archive at {}", archive.display()));
    assert!(!archive.exists(), "remove never creates an archive");
}

#[test]
fn remove_returns_the_selector_error_and_writes_nothing() {
    #[derive(Debug)]
    enum Refusal {
        Live,
        Engine(EngineError),
    }
    impl From<EngineError> for Refusal {
        fn from(e: EngineError) -> Self {
            Self::Engine(e)
        }
    }
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![file("a.txt", b"alpha")]);
    let before = fs::read(&archive).unwrap();
    let err = remove(
        &archive,
        &key(),
        |_: &[EntryInfo]| Err(Refusal::Live),
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, Refusal::Live), "{err:?}");
    assert_eq!(fs::read(&archive).unwrap(), before);

    // An engine failure reaches the same caller type through `From`.
    let err = remove(
        &archive,
        &ArchiveKey::new("not the password").unwrap(),
        |_: &[EntryInfo]| Ok::<_, Refusal>(names(&["a.txt"])),
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(
        matches!(err, Refusal::Engine(EngineError::WrongPassword { .. })),
        "{err:?}"
    );
}

#[test]
fn remove_refuses_a_name_not_in_the_archive() {
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![file("a.txt", b"alpha")]);
    let before = fs::read(&archive).unwrap();
    let err = remove_names(&fx, &archive, &["a.txt", "nope"]).unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::InvalidSpec {
                problem: SpecProblem::RemoveMissing(name),
                ..
            } if name == "nope"
        ),
        "{err:?}"
    );
    assert_eq!(fs::read(&archive).unwrap(), before);
}

#[test]
fn remove_refuses_an_inventory_with_a_duplicate_name_before_select() {
    let fx = Fixture::new();
    let archive = fx.archive();
    accepted_foreign(&archive, &[("twice.txt", b"one"), ("twice.txt", b"two")]);
    let mut ran = false;
    let err = remove(
        &archive,
        &key(),
        |_: &[EntryInfo]| -> Result<BTreeSet<String>, EngineError> {
            ran = true;
            Ok(names(&["twice.txt"]))
        },
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(!ran, "the selector must not run");
    assert!(
        matches!(&err, EngineError::DuplicateEntry { name, .. } if name == "twice.txt"),
        "{err:?}"
    );
}

#[test]
fn remove_refuses_an_inventory_with_an_invalid_name_before_select() {
    let fx = Fixture::new();
    let archive = fx.archive();
    accepted_foreign(&archive, &[("../escape.txt", b"x"), ("ok.txt", b"ok")]);
    let mut ran = false;
    let err = remove(
        &archive,
        &key(),
        |_: &[EntryInfo]| -> Result<BTreeSet<String>, EngineError> {
            ran = true;
            Ok(names(&["ok.txt"]))
        },
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(!ran, "the selector must not run");
    assert!(matches!(err, EngineError::EntryName(_)), "{err:?}");
}

#[test]
fn remove_runs_its_selector_under_the_archive_lock() {
    let fx = Fixture::new();
    let archive = fx.archive();
    fx.batch(vec![file("a.txt", b"alpha"), file("b.txt", b"bravo")]);
    let mut locked_elsewhere = false;
    remove(
        &archive,
        &key(),
        |_: &[EntryInfo]| -> Result<BTreeSet<String>, EngineError> {
            let lock = File::options()
                .read(true)
                .write(true)
                .open(fx.locks().lock_path(&archive))
                .unwrap();
            locked_elsewhere = fd_lock::RwLock::new(lock).try_write().is_err();
            Ok(names(&["a.txt"]))
        },
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    assert!(locked_elsewhere, "the lock was free while the selector ran");
}
