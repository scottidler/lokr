//! The clash rule: keep-both by default, replace on request.
#![allow(clippy::unwrap_used)]
use std::collections::BTreeMap;
use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::collision::{SuffixForm, conflict_name};
use crate::engine::open;
use crate::names::NAME_MAX;

const PASSWORD: &str = "keep-both test password";

fn key() -> ArchiveKey {
    ArchiveKey::new(PASSWORD).unwrap()
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

fn sha(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::of(bytes)
}

struct Fixture {
    dir: TempDir,
    locks: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            locks: tempfile::tempdir().unwrap(),
        }
    }

    fn archive(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join("box.7z")
    }

    fn add(&self, items: Vec<NewEntry>, clash: ClashRule) -> Result<AddReport, EngineError> {
        add(
            &self.archive(),
            &key(),
            items,
            clash,
            &LockDir::new(self.locks.path()),
            &WriteHooks::none(),
        )
    }

    /// Every file entry's digest, and every dir as `None`.
    fn digests(&self) -> BTreeMap<String, Option<Sha256Digest>> {
        let mut open = open(&self.archive(), &key()).unwrap();
        let entries = open.entries();
        let names = entries.iter().map(|e| e.name.clone()).collect();
        let digests = open.hash_entries(&names).unwrap().digests;
        entries
            .into_iter()
            .map(|e| {
                let digest = digests.get(&e.name).copied();
                (e.name, digest)
            })
            .collect()
    }
}

#[test]
fn keep_both_stores_different_bytes_under_the_short_name() {
    let fx = Fixture::new();
    fx.add(vec![file("notes.txt", b"first")], ClashRule::KeepBoth).unwrap();
    let report = fx.add(vec![file("notes.txt", b"second")], ClashRule::KeepBoth).unwrap();
    let kept_as = conflict_name("notes.txt", &sha(b"second"), SuffixForm::Short);
    assert_eq!(
        report.items,
        vec![AddedItem {
            requested: "notes.txt".into(),
            stored: kept_as.clone(),
            action: AddAction::Added,
            sha256: Some(sha(b"second")),
        }]
    );
    assert!(report.items[0].kept_both());
    assert_eq!(
        fx.digests(),
        BTreeMap::from([
            ("notes.txt".to_string(), Some(sha(b"first"))),
            (kept_as, Some(sha(b"second"))),
        ])
    );
}

#[test]
fn keep_both_dedupes_onto_the_keep_both_name_and_falls_back_to_the_full_hash() {
    let fx = Fixture::new();
    let short = conflict_name("a.txt", &sha(b"mine"), SuffixForm::Short);
    let full = conflict_name("a.txt", &sha(b"mine"), SuffixForm::Full);
    fx.add(
        vec![file("a.txt", b"theirs"), file(&short, b"other")],
        ClashRule::KeepBoth,
    )
    .unwrap();
    let report = fx.add(vec![file("a.txt", b"mine")], ClashRule::KeepBoth).unwrap();
    assert_eq!(
        (report.items[0].action, report.items[0].stored.as_str()),
        (AddAction::Added, full.as_str())
    );
    let report = fx.add(vec![file("a.txt", b"mine")], ClashRule::KeepBoth).unwrap();
    assert_eq!(report.items[0].action, AddAction::Unchanged);
    assert_eq!(report.items[0].stored, full);
    assert_eq!(report.items[0].sha256, Some(sha(b"mine")));
    assert!(report.publish.is_none(), "nothing is written for a dedupe");
}

#[test]
fn keep_both_never_takes_a_name_another_input_of_the_batch_claims() {
    let fx = Fixture::new();
    let short = conflict_name("a.txt", &sha(b"new"), SuffixForm::Short);
    let full = conflict_name("a.txt", &sha(b"new"), SuffixForm::Full);
    fx.add(vec![file("a.txt", b"old")], ClashRule::KeepBoth).unwrap();
    let report = fx
        .add(
            vec![file("a.txt", b"new"), file(&short, b"unrelated")],
            ClashRule::KeepBoth,
        )
        .unwrap();
    assert_eq!(report.items[0].stored, full);
    assert_eq!(report.items[1].stored, short);
    let digests = fx.digests();
    assert_eq!(digests[&full], Some(sha(b"new")));
    assert_eq!(digests[&short], Some(sha(b"unrelated")));
}

#[test]
fn keep_both_refuses_a_dir_onto_a_file_and_keeps_a_file_beside_a_dir() {
    let fx = Fixture::new();
    fx.add(
        vec![file("x", b"file x"), NewEntry::Dir { name: "d".into() }],
        ClashRule::KeepBoth,
    )
    .unwrap();
    let err = fx
        .add(vec![NewEntry::Dir { name: "x".into() }], ClashRule::KeepBoth)
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::InvalidSpec { problem: SpecProblem::DirOverFileNeedsReplace(name), .. } if name == "x"),
        "{err}"
    );
    let report = fx.add(vec![file("d", b"file d")], ClashRule::KeepBoth).unwrap();
    assert_eq!(
        report.items[0].stored,
        conflict_name("d", &sha(b"file d"), SuffixForm::Short)
    );
    assert_eq!(fx.digests()["d"], None, "the dir entry stays");
}

#[test]
fn replace_rule_replaces_as_before() {
    let fx = Fixture::new();
    fx.add(vec![file("a.txt", b"first")], ClashRule::Replace).unwrap();
    let report = fx.add(vec![file("a.txt", b"second")], ClashRule::Replace).unwrap();
    assert_eq!(report.items[0].action, AddAction::Replaced);
    assert!(!report.items[0].kept_both());
    assert_eq!(
        fx.digests(),
        BTreeMap::from([("a.txt".to_string(), Some(sha(b"second")))])
    );
}

#[test]
fn keep_both_name_of_a_255_byte_name_fits_and_extracts() {
    let fx = Fixture::new();
    let name = format!("{}.bin", "n".repeat(NAME_MAX - 4));
    fx.add(vec![file(&name, b"one")], ClashRule::KeepBoth).unwrap();
    let report = fx.add(vec![file(&name, b"two")], ClashRule::KeepBoth).unwrap();
    let stored = &report.items[0].stored;
    assert_eq!(stored.len(), NAME_MAX, "{stored}");
    assert!(
        stored.ends_with(&format!(".lokr-{}.bin", sha(b"two").short_hex())),
        "{stored}"
    );
    assert_eq!(fx.digests()[stored], Some(sha(b"two")));
}
