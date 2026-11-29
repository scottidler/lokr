#![allow(clippy::unwrap_used)]
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use sevenz_rust2::{Archive, ArchiveReader, Password, SIGNATURE_HEADER_SIZE};

use super::*;
use crate::engine::{AddReport, ClashRule, EntryKind, EntrySource, InventoryMismatch, NewEntry, add, open};

const PASSWORD: &str = "rename-test-password";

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

fn pairs(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter()
        .map(|(old, new)| (old.to_string(), new.to_string()))
        .collect()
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

    /// One `add` per batch: one solid block per batch with data.
    fn build(&self, batches: Vec<Vec<NewEntry>>) -> PathBuf {
        let archive = self.archive();
        for batch in batches {
            let report: AddReport = add(
                &archive,
                &key(),
                batch,
                ClashRule::Replace,
                &self.locks(),
                &WriteHooks::none(),
            )
            .unwrap();
            assert!(report.publish.as_ref().is_none_or(Publish::is_published));
        }
        archive
    }

    fn rename(&self, plan: RenamePlan) -> Result<RenameReport, EngineError> {
        rename(
            &self.archive(),
            &key(),
            |_: &[EntryInfo]| Ok::<_, EngineError>(plan),
            &self.locks(),
            &WriteHooks::none(),
        )
    }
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

/// `before` with each renamed key moved to its new name.
fn moved(
    mut before: BTreeMap<String, (EntryKind, Vec<u8>)>,
    renames: &[(&str, &str)],
) -> BTreeMap<String, (EntryKind, Vec<u8>)> {
    for (old, new) in renames {
        let value = before.remove(*old).unwrap();
        before.insert(new.to_string(), value);
    }
    before
}

/// The packed bytes of every block, in order.
fn packed_blocks(archive: &Path) -> Vec<Vec<u8>> {
    let mut file = File::open(archive).unwrap();
    let parsed = Archive::read(&mut file, &Password::from(PASSWORD)).unwrap();
    let firsts = parsed.stream_map.block_first_pack_stream_index();
    (0..parsed.blocks.len())
        .map(|block| {
            let end = firsts.get(block + 1).copied().unwrap_or(parsed.pack_sizes().len());
            let mut out = Vec::new();
            for stream in firsts[block]..end {
                let offset =
                    SIGNATURE_HEADER_SIZE + parsed.pack_pos() + parsed.stream_map.pack_stream_offsets()[stream];
                file.seek(SeekFrom::Start(offset)).unwrap();
                let mut buf = vec![0u8; parsed.pack_sizes()[stream] as usize];
                file.read_exact(&mut buf).unwrap();
                out.extend(buf);
            }
            out
        })
        .collect()
}

#[test]
fn rename_in_a_multi_block_archive_decodes_no_block() {
    let fx = Fixture::new();
    let archive = fx.build(vec![
        vec![file("trip/a.jpg", b"alpha jpeg"), file("trip/b.jpg", b"bravo jpeg")],
        vec![file("notes/c.txt", b"charlie"), file("notes/d.txt", b"delta")],
        vec![file("e.bin", b"echo")],
    ]);
    let before = contents(&archive);
    let blocks = packed_blocks(&archive);
    assert_eq!(blocks.len(), 3);

    let report = fx
        .rename(RenamePlan {
            rename: pairs(&[("notes/c.txt", "2024/c.txt")]),
            dirs: ["2024".to_string()].into(),
        })
        .unwrap();
    assert!(report.publish.is_published());
    assert_eq!(report.source_blocks_decoded, 0, "a rename decodes no block");
    assert_eq!(report.raw_copied_blocks, 3);
    assert_eq!(packed_blocks(&archive), blocks, "every block is copied byte for byte");
    let mut want = moved(before, &[("notes/c.txt", "2024/c.txt")]);
    want.insert("2024".to_string(), (EntryKind::Dir, Vec::new()));
    assert_eq!(contents(&archive), want);
}

#[test]
fn rename_moves_empty_files_and_dirs() {
    let fx = Fixture::new();
    let archive = fx.build(vec![vec![
        dir("d"),
        dir("d/sub"),
        file("d/empty", b""),
        file("d/full", b"data"),
    ]]);
    let before = contents(&archive);
    let renames = [
        ("d", "e"),
        ("d/sub", "e/sub"),
        ("d/empty", "e/empty"),
        ("d/full", "e/full"),
    ];
    let report = fx
        .rename(RenamePlan {
            rename: pairs(&renames),
            dirs: BTreeSet::new(),
        })
        .unwrap();
    assert_eq!(report.source_blocks_decoded, 0);
    assert_eq!(contents(&archive), moved(before, &renames));
}

#[test]
fn rename_beside_a_remove_renames_a_reencoded_survivor() {
    // A block that loses an entry is decoded; its renamed survivor is re-encoded under the new name.
    let fx = Fixture::new();
    let archive = fx.build(vec![vec![file("a.txt", b"alpha"), file("b.txt", b"bravo")]]);
    let spec = WriteSpec {
        remove: ["a.txt".to_string()].into(),
        rename: pairs(&[("b.txt", "kept/b.txt")]),
        add: Vec::new(),
    };
    let report = crate::engine::write(&archive, &key(), spec, &fx.locks(), &WriteHooks::none()).unwrap();
    assert_eq!(report.source_blocks_decoded, 1);
    let want: BTreeMap<_, _> = [("kept/b.txt".to_string(), (EntryKind::File, b"bravo".to_vec()))].into();
    assert_eq!(contents(&archive), want);
}

#[test]
fn rename_refuses_bad_plans_before_writing() {
    let fx = Fixture::new();
    let archive = fx.build(vec![vec![
        file("a.txt", b"alpha"),
        file("b.txt", b"bravo"),
        file("f", b"x"),
    ]]);
    let original = fs::read(&archive).unwrap();
    let cases = [
        (pairs(&[("nope", "x")]), SpecProblem::RenameMissing("nope".into())),
        (pairs(&[("a.txt", "b.txt")]), SpecProblem::NameExists("b.txt".into())),
        (
            pairs(&[("a.txt", "c.txt"), ("b.txt", "c.txt")]),
            SpecProblem::NameExists("c.txt".into()),
        ),
        (
            pairs(&[("a.txt", "f/a.txt")]),
            SpecProblem::FileIsParent {
                file: "f".into(),
                entry: "f/a.txt".into(),
            },
        ),
        (BTreeMap::new(), SpecProblem::NothingSelected),
    ];
    for (rename, want) in cases {
        let err = fx
            .rename(RenamePlan {
                rename,
                dirs: BTreeSet::new(),
            })
            .unwrap_err();
        match err {
            EngineError::InvalidSpec { problem, .. } => assert_eq!(problem, want),
            other => panic!("expected {want}, got {other}"),
        }
        assert_eq!(fs::read(&archive).unwrap(), original);
    }
    let err = fx
        .rename(RenamePlan {
            rename: pairs(&[("a.txt", "../x")]),
            dirs: BTreeSet::new(),
        })
        .unwrap_err();
    assert!(matches!(err, EngineError::EntryName(_)), "{err}");
    let spec = WriteSpec {
        remove: ["a.txt".to_string()].into(),
        rename: pairs(&[("a.txt", "z")]),
        add: Vec::new(),
    };
    match crate::engine::write(&archive, &key(), spec, &fx.locks(), &WriteHooks::none()).unwrap_err() {
        EngineError::InvalidSpec { problem, .. } => assert_eq!(problem, SpecProblem::RenameRemoved("a.txt".into())),
        other => panic!("expected RenameRemoved, got {other}"),
    }
    assert_eq!(fs::read(&archive).unwrap(), original);
}

#[test]
fn a_missing_archive_is_no_archive() {
    let fx = Fixture::new();
    let err = fx
        .rename(RenamePlan {
            rename: pairs(&[("a", "b")]),
            dirs: BTreeSet::new(),
        })
        .unwrap_err();
    assert!(matches!(err, EngineError::NoArchive { .. }), "{err}");
}

/// The register of a reflected CRC-32 (init `!0`, no final xor) after `bytes`.
fn crc_register(mut register: u32, bytes: &[u8]) -> u32 {
    for byte in bytes {
        register ^= u32::from(*byte);
        for _ in 0..8 {
            register = (register >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(register & 1));
        }
    }
    register
}

fn crc32(bytes: &[u8]) -> u32 {
    !crc_register(!0, bytes)
}

/// `prefix` plus 4 bytes, so that the whole has CRC-32 `target`: the 32 register steps of the last
/// 4 bytes are run backwards from the target register.
fn with_crc(prefix: &[u8], target: u32) -> Vec<u8> {
    let mut register = !target;
    for _ in 0..32 {
        register = if register & 0x8000_0000 != 0 {
            ((register ^ 0xEDB8_8320) << 1) | 1
        } else {
            register << 1
        };
    }
    let tail = register ^ crc_register(!0, prefix);
    let mut out = prefix.to_vec();
    out.extend(tail.to_le_bytes());
    out
}

#[test]
fn equal_size_equal_crc_swap_in_one_block_is_not_published() {
    let fx = Fixture::new();
    let a = b"AAAAAAAAAAAA".to_vec();
    let b = with_crc(b"BBBBBBBB", crc32(&a));
    assert_eq!((a.len(), crc32(&a)), (b.len(), crc32(&b)));
    assert_ne!(a, b);
    let archive = fx.build(vec![vec![file("a.txt", &a), file("b.txt", &b)]]);
    let headers: Vec<_> = open(&archive, &key()).unwrap().entries();
    assert_eq!(headers.len(), 2);
    assert_eq!(
        (headers[0].size, headers[0].crc32, headers[0].block),
        (headers[1].size, headers[1].crc32, headers[1].block),
        "both entries share size, CRC32 and block"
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
        vec![file("c.txt", b"charlie")],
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
                mismatch: InventoryMismatch::WrongPosition { .. },
                ..
            }
        ),
        "cause: {cause}"
    );
    assert_eq!(fs::read(&archive).unwrap(), original, "the original is untouched");
}
