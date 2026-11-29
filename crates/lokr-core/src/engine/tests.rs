#![allow(clippy::unwrap_used)]
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{
    Archive, ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password,
    SIGNATURE_HEADER_SIZE,
};
use tempfile::TempDir;

use super::*;
use crate::digest::Sha256Digest;
use crate::names;

const PASSWORD: &str = "correct horse battery staple";

fn key() -> ArchiveKey {
    ArchiveKey::new(PASSWORD).unwrap()
}

fn bytes_entry(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

fn dir_entry(name: &str) -> NewEntry {
    NewEntry::Dir { name: name.to_string() }
}

struct Fixture {
    dir: TempDir,
    /// The lock dir, apart from the archive's dir: nothing but the archive lands beside it.
    locks_dir: TempDir,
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

    fn file(&self, name: &str, bytes: &[u8]) -> NewEntry {
        let path = self.dir.path().join(name.replace('/', "_"));
        fs::write(&path, bytes).unwrap();
        NewEntry::File {
            name: name.to_string(),
            source: EntrySource::Path(path),
        }
    }

    fn leftovers(&self) -> Vec<String> {
        fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| names::is_lokr_internal(p))
            .map(|p| p.display().to_string())
            .collect()
    }
}

fn add_ok(fx: &Fixture, archive: &Path, items: Vec<NewEntry>) -> AddReport {
    let report = add(
        archive,
        &key(),
        items,
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    assert!(report.publish.as_ref().is_none_or(Publish::is_published));
    report
}

/// Every entry's kind and bytes, read back through sevenz's own reader.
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
            out.insert(entry.name().to_string(), (kind, bytes));
            Ok(true)
        })
        .unwrap();
    out
}

fn file_contents(pairs: &[(&str, &[u8])]) -> BTreeMap<String, (EntryKind, Vec<u8>)> {
    pairs
        .iter()
        .map(|(n, b)| (n.to_string(), (EntryKind::File, b.to_vec())))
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
    open(archive, &key())
        .unwrap()
        .entries()
        .iter()
        .filter_map(|e| e.block)
        .collect::<BTreeSet<_>>()
        .len()
}

/// An archive written by sevenz directly, outside lokr's settings.
fn foreign_archive(path: &Path, aes_power: Option<u8>, encrypt_header: bool) {
    let mut writer = ArchiveWriter::create(path).unwrap();
    let mut methods = Vec::new();
    if let Some(power) = aes_power {
        let mut aes = AesEncoderOptions::new(Password::from(PASSWORD));
        aes.num_cycles_power = power;
        methods.push(EncoderConfiguration::from(aes));
    }
    methods.push(EncoderConfiguration::new(EncoderMethod::LZMA2));
    writer.set_content_methods(methods);
    writer.set_encrypt_header(encrypt_header);
    let entries = vec![ArchiveEntry::new_file("a.txt")];
    let readers = vec![sevenz_rust2::SourceReader::new(&b"alpha"[..])];
    writer.push_archive_entries(entries, readers).unwrap();
    writer.finish().unwrap();
}

// ---- the Phase 2 named tests ----

#[test]
fn append_keeps_existing_block_bytes() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(
        &fx,
        &archive,
        vec![fx.file("a.txt", b"alpha"), fx.file("b.txt", b"bravo")],
    );
    let before = packed_bytes(&archive, 0);

    let report = add_ok(&fx, &archive, vec![fx.file("c.txt", b"charlie")]);
    assert_eq!(report.raw_copied_blocks, 1);
    assert_eq!(block_count(&archive), 2);
    assert_eq!(
        packed_bytes(&archive, 0),
        before,
        "the existing block is copied byte for byte"
    );
    assert_eq!(
        contents(&archive),
        file_contents(&[("a.txt", b"alpha"), ("b.txt", b"bravo"), ("c.txt", b"charlie")])
    );
}

#[test]
fn append_keeps_empty_files_and_dirs() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(
        &fx,
        &archive,
        vec![
            dir_entry("d"),
            fx.file("d/empty", b""),
            fx.file("d/full", b"data"),
            dir_entry("d/sub"),
        ],
    );
    add_ok(&fx, &archive, vec![fx.file("next.txt", b"next")]);

    let got = contents(&archive);
    let want: BTreeMap<_, _> = [
        ("d", EntryKind::Dir, &b""[..]),
        ("d/empty", EntryKind::EmptyFile, b""),
        ("d/full", EntryKind::File, b"data"),
        ("d/sub", EntryKind::Dir, b""),
        ("next.txt", EntryKind::File, b"next"),
    ]
    .into_iter()
    .map(|(n, k, b)| (n.to_string(), (k, b.to_vec())))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn inventory_mismatch_fails_write() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);
    let original = fs::read(&archive).unwrap();

    // Replace the temp archive with a policy-conforming one that lacks the new entry.
    let locks = fx.locks();
    let hooks = WriteHooks {
        after_temp_written: Some(Box::new(move |temp: &Path| {
            let report = write(
                &temp.with_extension("forged"),
                &key(),
                WriteSpec {
                    remove: BTreeSet::new(),
                    rename: BTreeMap::new(),
                    add: vec![bytes_entry("a.txt", b"alpha")],
                },
                &locks,
                &WriteHooks::none(),
            )
            .map_err(std::io::Error::other)?;
            assert!(report.publish.is_published());
            fs::rename(temp.with_extension("forged"), temp)
        })),
        ..WriteHooks::none()
    };
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("b.txt", b"bravo")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap_err();
    let EngineError::NotPublished { cause, .. } = err else {
        panic!("expected NotPublished, got {err}");
    };
    assert!(matches!(*cause, EngineError::Inventory { .. }), "cause: {cause}");
    assert_eq!(fs::read(&archive).unwrap(), original, "the original is untouched");
    assert!(fx.leftovers().is_empty(), "temp removed: {:?}", fx.leftovers());
}

#[test]
fn swapped_raw_names_not_published() {
    let fx = Fixture::new();
    let archive = fx.archive();
    // Two equal-sized entries in one solid block.
    add_ok(
        &fx,
        &archive,
        vec![fx.file("a.txt", b"AAAA"), fx.file("b.txt", b"BBBB")],
    );
    let original = fs::read(&archive).unwrap();

    let hooks = WriteHooks {
        raw_entry_name: Some(Box::new(|name: &str| match name {
            "a.txt" => "b.txt".to_string(),
            "b.txt" => "a.txt".to_string(),
            other => other.to_string(),
        })),
        ..WriteHooks::none()
    };
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("c.txt", b"CCCC")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap_err();
    let EngineError::NotPublished { cause, .. } = err else {
        panic!("expected NotPublished, got {err}");
    };
    assert!(
        matches!(
            *cause,
            EngineError::Inventory {
                mismatch: InventoryMismatch::Crc32Differs { .. },
                ..
            }
        ),
        "cause: {cause}"
    );
    assert_eq!(fs::read(&archive).unwrap(), original);
    assert!(fx.leftovers().is_empty());
}

#[test]
fn add_decodes_no_raw_copied_block() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(
        &fx,
        &archive,
        vec![fx.file("a.txt", b"alpha"), fx.file("b.txt", b"bravo")],
    );
    add_ok(&fx, &archive, vec![fx.file("c.txt", b"charlie")]);

    let report = add_ok(&fx, &archive, vec![fx.file("d.txt", b"delta")]);
    assert_eq!(
        report.source_blocks_decoded, 0,
        "adding a new name decodes zero existing blocks"
    );
    assert_eq!(report.raw_copied_blocks, 2);
    assert_eq!(report.items[0].action, AddAction::Added);
}

#[test]
fn rejects_weak_or_plaintext_archive() {
    let fx = Fixture::new();
    let cases = [
        ("plain.7z", None, false, PolicyViolation::HeaderNotEncrypted),
        ("open-header.7z", Some(19), false, PolicyViolation::HeaderNotEncrypted),
        (
            "weak.7z",
            Some(8),
            true,
            PolicyViolation::WeakKdf {
                block: 0,
                num_cycles_power: 8,
                minimum: KDF_NUM_CYCLES_POWER,
            },
        ),
    ];
    for (name, power, encrypt_header, want) in cases {
        let path = fx.dir.path().canonicalize().unwrap().join(name);
        foreign_archive(&path, power, encrypt_header);
        let original = fs::read(&path).unwrap();
        let err = add(
            &path,
            &key(),
            vec![bytes_entry("new.txt", b"new")],
            ClashRule::Replace,
            &fx.locks(),
            &WriteHooks::none(),
        )
        .unwrap_err();
        match err {
            EngineError::Policy { violation, .. } => assert_eq!(violation, want, "{name}"),
            other => panic!("{name}: expected a policy refusal, got {other}"),
        }
        assert_eq!(fs::read(&path).unwrap(), original, "{name} untouched");
        // A merge source may be any readable 7z: plain open still works.
        assert_eq!(open(&path, &key()).unwrap().entries()[0].name, "a.txt");
    }
}

#[test]
fn rejects_block_without_aes() {
    let mut archive = Archive::default();
    archive.blocks.push(sevenz_rust2::Block::default());
    assert_eq!(
        check_policy(&archive, true),
        Err(PolicyViolation::BlockNotEncrypted { block: 0 })
    );
    assert_eq!(check_policy(&Archive::default(), true), Ok(()));
    assert_eq!(
        check_policy(&Archive::default(), false),
        Err(PolicyViolation::HeaderNotEncrypted)
    );
}

#[test]
fn raw_copy_only_rewrite_keeps_header_encrypted() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);

    // Only a directory is added: the rewrite raw-copies and pushes no new block.
    let report = add_ok(&fx, &archive, vec![dir_entry("docs")]);
    assert_eq!(report.raw_copied_blocks, 1);
    assert_eq!(block_count(&archive), 1);
    assert!(header_is_encrypted(&archive).unwrap(), "the header stays encrypted");
    open_accepted(&archive, &key()).unwrap();
    assert!(matches!(
        Archive::read(&mut File::open(&archive).unwrap(), &Password::empty()),
        Err(sevenz_rust2::Error::PasswordRequired)
    ));
}

#[test]
fn wrong_password_is_typed_error() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);
    let wrong = ArchiveKey::new("not the password").unwrap();

    assert!(matches!(open(&archive, &wrong), Err(EngineError::WrongPassword { .. })));
    let err = add(
        &archive,
        &wrong,
        vec![bytes_entry("b.txt", b"b")],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::WrongPassword { .. }), "got {err}");
}

#[test]
fn failed_write_leaves_original_untouched() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);
    let original = fs::read(&archive).unwrap();

    let hooks = WriteHooks {
        before_rename: Some(Box::new(|_: &Path| Err(std::io::Error::other("injected")))),
        ..WriteHooks::none()
    };
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("b.txt", b"bravo")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::NotPublished { .. }), "got {err}");
    assert_eq!(fs::read(&archive).unwrap(), original, "the original is untouched");
    assert!(fx.leftovers().is_empty(), "temp removed: {:?}", fx.leftovers());
    assert_eq!(contents(&archive), file_contents(&[("a.txt", b"alpha")]));
}

// ---- the rest of the engine ----

#[test]
fn dir_fsync_failure_is_published_uncertain() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let hooks = WriteHooks {
        after_rename: Some(Box::new(|_: &Path| Err(std::io::Error::other("injected fsync")))),
        ..WriteHooks::none()
    };
    let report = add(
        &archive,
        &key(),
        vec![bytes_entry("a.txt", b"alpha")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap();
    assert!(matches!(report.publish, Some(Publish::PublishedUncertain { .. })));
    assert_eq!(contents(&archive), file_contents(&[("a.txt", b"alpha")]));
}

/// Audit round 3 finding 2: the identical retry after a `PublishedUncertain` add finds every item
/// unchanged and writes nothing. It must still fsync the archive and its directory before it
/// reports success, and report `PublishedUncertain` when that fsync fails.
#[test]
fn unchanged_retry_after_uncertain_publish_confirms_durability() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let failing_fsync = || -> PathHook { Box::new(|_: &Path| Err(std::io::Error::other("injected fsync"))) };
    let first = WriteHooks {
        after_rename: Some(failing_fsync()),
        ..WriteHooks::none()
    };
    let report = add(
        &archive,
        &key(),
        vec![bytes_entry("a.txt", b"alpha")],
        ClashRule::Replace,
        &fx.locks(),
        &first,
    )
    .unwrap();
    assert!(matches!(report.publish, Some(Publish::PublishedUncertain { .. })));

    let retry = WriteHooks {
        before_unchanged_sync: Some(failing_fsync()),
        ..WriteHooks::none()
    };
    let report = add(
        &archive,
        &key(),
        vec![bytes_entry("a.txt", b"alpha")],
        ClashRule::Replace,
        &fx.locks(),
        &retry,
    )
    .unwrap();
    assert_eq!(report.items[0].action, AddAction::Unchanged);
    assert!(
        matches!(report.publish, Some(Publish::PublishedUncertain { .. })),
        "{:?}",
        report.publish
    );

    let report = add(
        &archive,
        &key(),
        vec![bytes_entry("a.txt", b"alpha")],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap();
    assert_eq!(report.items[0].action, AddAction::Unchanged);
    assert!(report.publish.is_none(), "{:?}", report.publish);
}

#[test]
fn new_archive_is_accepted_and_private() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let report = add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);
    assert_eq!(report.items[0].sha256, Some(Sha256Digest::of(b"alpha")));
    open_accepted(&archive, &key()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(&archive).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn add_same_content_is_unchanged_and_writes_nothing() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha"), dir_entry("d")]);
    let before = fs::read(&archive).unwrap();

    let report = add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha"), dir_entry("d")]);
    assert!(report.publish.is_none());
    assert!(report.items.iter().all(|i| i.action == AddAction::Unchanged));
    assert_eq!(report.items[0].sha256, Some(Sha256Digest::of(b"alpha")));
    assert_eq!(fs::read(&archive).unwrap(), before);
}

#[test]
fn add_different_content_replaces_and_keeps_block_survivors() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(
        &fx,
        &archive,
        vec![fx.file("a.txt", b"alpha"), fx.file("b.txt", b"bravo")],
    );
    add_ok(&fx, &archive, vec![fx.file("c.txt", b"charlie")]);
    let raw_before = packed_bytes(&archive, 1);

    let report = add_ok(&fx, &archive, vec![fx.file("a.txt", b"ALPHA v2")]);
    assert_eq!(report.items[0].action, AddAction::Replaced);
    assert_eq!(report.items[0].sha256, Some(Sha256Digest::of(b"ALPHA v2")));
    // Block 0 is decoded once to hash a.txt, and once more to re-encode its survivor b.txt.
    assert_eq!(report.source_blocks_decoded, 2);
    assert_eq!(report.raw_copied_blocks, 1);
    assert_eq!(
        packed_bytes(&archive, 0),
        raw_before,
        "the untouched block is raw-copied first"
    );
    assert_eq!(
        contents(&archive),
        file_contents(&[("a.txt", b"ALPHA v2"), ("b.txt", b"bravo"), ("c.txt", b"charlie")])
    );
}

#[test]
fn write_remove_drops_entry_and_reencodes_survivors() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(
        &fx,
        &archive,
        vec![
            fx.file("a.txt", b"alpha"),
            fx.file("b.txt", b"bravo"),
            fx.file("e", b""),
        ],
    );
    let spec = WriteSpec {
        remove: ["a.txt".to_string(), "e".to_string()].into(),
        rename: BTreeMap::new(),
        add: vec![],
    };
    let report = write(&archive, &key(), spec, &fx.locks(), &WriteHooks::none()).unwrap();
    assert_eq!(report.source_blocks_decoded, 1);
    assert_eq!(report.verify_blocks_decoded, 1);
    assert_eq!(contents(&archive), file_contents(&[("b.txt", b"bravo")]));
}

#[test]
fn write_rejects_bad_specs_before_writing() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);
    let original = fs::read(&archive).unwrap();
    let cases = [
        (
            WriteSpec {
                remove: BTreeSet::new(),
                rename: BTreeMap::new(),
                add: vec![bytes_entry("a.txt", b"x")],
            },
            SpecProblem::NameExists("a.txt".into()),
        ),
        (
            WriteSpec {
                remove: ["nope".to_string()].into(),
                rename: BTreeMap::new(),
                add: vec![],
            },
            SpecProblem::RemoveMissing("nope".into()),
        ),
        (
            WriteSpec {
                remove: BTreeSet::new(),
                rename: BTreeMap::new(),
                add: vec![bytes_entry("n", b"1"), bytes_entry("n", b"2")],
            },
            SpecProblem::DuplicateName("n".into()),
        ),
    ];
    for (spec, want) in cases {
        match write(&archive, &key(), spec, &fx.locks(), &WriteHooks::none()).unwrap_err() {
            EngineError::InvalidSpec { problem, .. } => assert_eq!(problem, want),
            other => panic!("expected {want}, got {other}"),
        }
    }
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("../x", b"x")],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::EntryName(_)), "got {err}");
    assert_eq!(fs::read(&archive).unwrap(), original);
}

fn assert_file_is_parent(err: EngineError, want_file: &str, want_entry: &str) {
    match err {
        EngineError::InvalidSpec {
            problem: SpecProblem::FileIsParent { file, entry },
            ..
        } => assert_eq!((file.as_str(), entry.as_str()), (want_file, want_entry)),
        other => panic!("expected a file-is-parent refusal, got {other}"),
    }
}

#[test]
fn add_refuses_an_entry_under_an_archived_file() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a", b"one")]);
    let original = fs::read(&archive).unwrap();
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("a/b", b"two")],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert_file_is_parent(err, "a", "a/b");
    assert_eq!(fs::read(&archive).unwrap(), original);
    assert_eq!(contents(&archive), file_contents(&[("a", b"one")]));
}

#[test]
fn add_refuses_a_file_over_an_archived_subtree() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![bytes_entry("a/b/c", b"deep")]);
    let original = fs::read(&archive).unwrap();
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("a", b"flat")],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert_file_is_parent(err, "a", "a/b/c");
    assert_eq!(fs::read(&archive).unwrap(), original);
}

#[test]
fn write_refuses_a_file_and_its_child_in_one_batch() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let spec = WriteSpec {
        remove: BTreeSet::new(),
        rename: BTreeMap::new(),
        add: vec![bytes_entry("a", b"1"), bytes_entry("a/b", b"2")],
    };
    assert_file_is_parent(
        write(&archive, &key(), spec, &fx.locks(), &WriteHooks::none()).unwrap_err(),
        "a",
        "a/b",
    );
    assert!(!archive.exists());
}

#[test]
fn write_allows_replacing_a_file_by_a_subtree() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![bytes_entry("a", b"one")]);
    let spec = WriteSpec {
        remove: ["a".to_string()].into(),
        rename: BTreeMap::new(),
        add: vec![bytes_entry("a/b", b"two")],
    };
    write(&archive, &key(), spec, &fx.locks(), &WriteHooks::none()).unwrap();
    assert_eq!(contents(&archive), file_contents(&[("a/b", b"two")]));
}

#[test]
fn hash_entries_decodes_only_needed_blocks() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![fx.file("a.txt", b"alpha")]);
    add_ok(
        &fx,
        &archive,
        vec![fx.file("b.txt", b"bravo"), fx.file("e", b""), dir_entry("d")],
    );
    let mut opened = open(&archive, &key()).unwrap();
    let names: BTreeSet<String> = ["b.txt", "e", "d", "missing"].iter().map(|s| s.to_string()).collect();
    let hashed = opened.hash_entries(&names).unwrap();
    assert_eq!(hashed.blocks_decoded, 1);
    assert_eq!(
        hashed.digests,
        [
            ("b.txt".to_string(), Sha256Digest::of(b"bravo")),
            ("e".to_string(), Sha256Digest::empty())
        ]
        .into()
    );
}

#[test]
fn missing_source_fails_before_publish() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let item = NewEntry::File {
        name: "gone".into(),
        source: EntrySource::Path(fx.dir.path().join("gone")),
    };
    let err = add(
        &archive,
        &key(),
        vec![item],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::NotPublished { .. }), "got {err}");
    assert!(!archive.exists());
    assert!(fx.leftovers().is_empty());
}

#[test]
fn symlink_source_is_refused_not_followed() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let target = fx.dir.path().join("target.txt");
    fs::write(&target, b"followed bytes").unwrap();
    let link = fx.dir.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let via_link = NewEntry::File {
        name: "link.txt".to_string(),
        source: EntrySource::Path(link.clone()),
    };

    // A new name: the open happens inside the write, so the write is not published.
    let err = add(
        &archive,
        &key(),
        vec![via_link.clone()],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::NotPublished { .. }), "{err}");
    assert!(err.to_string().contains("is a symlink"), "{err}");
    assert!(!archive.exists());

    // A colliding name: the pre-hash that decides dedupe vs replace refuses it too.
    add_ok(&fx, &archive, vec![bytes_entry("link.txt", b"archived")]);
    let err = add(
        &archive,
        &key(),
        vec![via_link],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("is a symlink"), "{err}");
    assert_eq!(contents(&archive)["link.txt"].1, b"archived");
}

#[test]
fn add_and_then_runs_under_the_archive_lock() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let (report, locked_elsewhere) = add_and_then(
        &archive,
        &key(),
        vec![bytes_entry("a.txt", b"alpha")],
        ClashRule::Replace,
        &fx.locks(),
        &WriteHooks::none(),
        |report| {
            assert!(report.publish.as_ref().is_some_and(Publish::is_published));
            let file = File::options()
                .read(true)
                .write(true)
                .open(fx.locks().lock_path(&archive))
                .unwrap();
            let mut other = fd_lock::RwLock::new(file);
            other.try_write().is_err()
        },
    )
    .unwrap();
    assert_eq!(report.items[0].action, AddAction::Added);
    assert!(locked_elsewhere, "the lock was free while `then` ran");
}

// ---- locks in the lock dir, change detection (D2) ----

/// Every file in the archive's directory.
fn dir_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_250_byte_archive_name_publishes() {
    let fx = Fixture::new();
    let name = format!("{}.7z", "a".repeat(247));
    assert_eq!(name.len(), 250);
    let archive = fx.dir.path().canonicalize().unwrap().join(&name);
    add_ok(&fx, &archive, vec![bytes_entry("a.txt", b"alpha")]);
    add_ok(&fx, &archive, vec![bytes_entry("b.txt", b"bravo")]);
    assert_eq!(
        contents(&archive),
        file_contents(&[("a.txt", b"alpha"), ("b.txt", b"bravo")])
    );
    assert_eq!(dir_listing(fx.dir.path()), vec![name], "nothing beside the archive");
}

/// Write `bytes` to a new file and rename it onto `archive`: another writer's publish.
fn replace_under(archive: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let other = archive.with_file_name("other-writer");
    fs::write(&other, bytes)?;
    fs::rename(&other, archive)
}

#[test]
fn publish_refuses_an_archive_replaced_under_it() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![bytes_entry("a.txt", b"alpha")]);
    let theirs = b"another writer's archive".to_vec();
    let hooks = WriteHooks {
        before_rename: Some(Box::new({
            let (archive, theirs) = (archive.clone(), theirs.clone());
            move |_: &Path| replace_under(&archive, &theirs)
        })),
        ..WriteHooks::none()
    };
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("b.txt", b"bravo")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap_err();
    let EngineError::NotPublished { cause, .. } = err else {
        panic!("expected NotPublished, got {err}");
    };
    assert!(matches!(*cause, EngineError::ArchiveChanged { .. }), "cause: {cause}");
    assert!(cause.to_string().contains("no source was deleted"), "{cause}");
    assert_eq!(fs::read(&archive).unwrap(), theirs, "the other writer's archive stays");
    assert!(fx.leftovers().is_empty(), "temp removed: {:?}", fx.leftovers());
}

#[test]
fn publish_refuses_an_archive_rewritten_in_place() {
    let fx = Fixture::new();
    let archive = fx.archive();
    add_ok(&fx, &archive, vec![bytes_entry("a.txt", b"alpha")]);
    let hooks = WriteHooks {
        before_rename: Some(Box::new({
            let archive = archive.clone();
            move |_: &Path| {
                let mut file = File::options().append(true).open(&archive)?;
                std::io::Write::write_all(&mut file, b"appended in place")
            }
        })),
        ..WriteHooks::none()
    };
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("b.txt", b"bravo")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap_err();
    let EngineError::NotPublished { cause, .. } = err else {
        panic!("expected NotPublished, got {err}");
    };
    assert!(matches!(*cause, EngineError::ArchiveChanged { .. }), "cause: {cause}");
    assert!(fs::read(&archive).unwrap().ends_with(b"appended in place"));
    assert!(fx.leftovers().is_empty(), "temp removed: {:?}", fx.leftovers());
}

#[test]
fn unchanged_add_keeps_sources_when_the_archive_changed() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let source = fx.file("a.txt", b"alpha");
    add_ok(&fx, &archive, vec![source.clone()]);
    let theirs = b"another writer's archive".to_vec();
    let hooks = WriteHooks {
        before_unchanged_sync: Some(Box::new({
            let (archive, theirs) = (archive.clone(), theirs.clone());
            move |_: &Path| replace_under(&archive, &theirs)
        })),
        ..WriteHooks::none()
    };
    let mut deleted_sources = false;
    let err = add_and_then(
        &archive,
        &key(),
        vec![source.clone()],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
        |_| {
            deleted_sources = true;
        },
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::ArchiveChanged { .. }), "got {err}");
    assert!(!deleted_sources, "the source cleanup must not run");
    let NewEntry::File {
        source: EntrySource::Path(path),
        ..
    } = source
    else {
        unreachable!("fx.file is a path source")
    };
    assert_eq!(fs::read(path).unwrap(), b"alpha", "the source is kept");
    assert_eq!(fs::read(&archive).unwrap(), theirs);
}

#[test]
fn new_archive_publish_does_not_replace_one_created_meanwhile() {
    let fx = Fixture::new();
    let archive = fx.archive();
    let theirs = b"created by another writer".to_vec();
    let hooks = WriteHooks {
        before_rename: Some(Box::new({
            let (archive, theirs) = (archive.clone(), theirs.clone());
            move |_: &Path| fs::write(&archive, &theirs)
        })),
        ..WriteHooks::none()
    };
    let err = add(
        &archive,
        &key(),
        vec![bytes_entry("a.txt", b"alpha")],
        ClashRule::Replace,
        &fx.locks(),
        &hooks,
    )
    .unwrap_err();
    let EngineError::NotPublished { cause, .. } = err else {
        panic!("expected NotPublished, got {err}");
    };
    assert!(matches!(*cause, EngineError::ArchiveChanged { .. }), "cause: {cause}");
    assert_eq!(fs::read(&archive).unwrap(), theirs, "the other archive is not replaced");
    assert!(fx.leftovers().is_empty(), "temp removed: {:?}", fx.leftovers());
}
