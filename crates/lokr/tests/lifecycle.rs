//! Real data end to end: the seeded default corpus (boundary sizes up to 8 MiB, incompressible and
//! compressible bytes, odd names, a 255-byte name, a 32-level path) through add, checkout,
//! checkin, replace and merge against a real `lokr-daemon`. After every step the archive, and
//! every checkout tree, is compared to an in-memory model, both ways, by kind and bytes; the
//! archive is decoded with sevenz-rust2 directly. Every daemon is reaped on drop.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Env, corpus, text};
use lokr_core::collision::{SuffixForm, conflict_name};
use lokr_core::digest::Sha256Digest;
use lokr_core::testdata::{self, Model, ModelEntry};

const FIRST_PW: &str = "Cinder-Halyard-3306-first";
const SECOND_PW: &str = "Thistle-Moraine-8174-second";

fn line(password: &str) -> String {
    format!("{password}\n")
}

/// Run `lokr --password-stdin <args>`; it must exit 0. Returns stdout.
fn lokr_ok(env: &Env, args: &[&str], stdin: &str) -> String {
    let mut all = vec!["--password-stdin"];
    all.extend_from_slice(args);
    let out = env.lokr(&all, stdin);
    assert!(
        out.status.success(),
        "lokr {args:?} failed:\nstdout: {}\nstderr: {}",
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

/// `lokr checkout`; returns the checkout dir.
fn checkout(env: &Env, archive: &Path, password: &str) -> PathBuf {
    let archive = archive.display().to_string();
    let dir = PathBuf::from(lokr_ok(env, &["checkout", &archive], &line(password)).trim());
    assert!(dir.is_dir(), "{} is not a dir", dir.display());
    dir
}

/// `lokr checkin` of the checkout at `dir`; the dir is gone afterwards. Returns stdout.
fn checkin(env: &Env, dir: &Path, password: &str) -> String {
    let id = dir.file_name().expect("id").to_string_lossy().into_owned();
    let out = lokr_ok(env, &["checkin", &id], &line(password));
    assert!(!dir.exists(), "checkin leaves {} behind", dir.display());
    out
}

fn file_bytes(model: &Model, name: &str) -> Vec<u8> {
    model
        .bytes(name)
        .unwrap_or_else(|| panic!("{name} is not a file of the model"))
        .to_vec()
}

/// What merging `src` into `dst` must produce, by the documented rules, computed here and not
/// read back from lokr: a dir dedupes onto a dir or is added; a file dedupes onto the same bytes at
/// its name or a keep-both name, else goes to the first free of its name, its short keep-both name
/// and its full one. Returns the merged model and the (added, renamed, deduped) counts.
fn merged(src: &Model, dst: &Model) -> (Model, usize, usize, usize) {
    let mut out = dst.clone();
    let (mut added, mut renamed, mut deduped) = (0, 0, 0);
    for (name, entry) in src.entries() {
        match entry {
            ModelEntry::Dir => match out.get(name) {
                Some(ModelEntry::Dir) => deduped += 1,
                None => {
                    out.dir(name.clone());
                    added += 1;
                }
                Some(ModelEntry::File(_)) => panic!("the lifecycle corpus puts no dir over a file: {name}"),
            },
            ModelEntry::File(bytes) => {
                let sha = Sha256Digest::of(bytes);
                let candidates = [
                    name.clone(),
                    conflict_name(name, &sha, SuffixForm::Short),
                    conflict_name(name, &sha, SuffixForm::Full),
                ];
                let slot = candidates.iter().find_map(|candidate| match out.get(candidate) {
                    None => Some((candidate.clone(), false)),
                    Some(ModelEntry::File(held)) if held == bytes => Some((candidate.clone(), true)),
                    Some(_) => None,
                });
                match slot {
                    Some((_, true)) => deduped += 1,
                    Some((at, false)) => {
                        if at == *name {
                            added += 1;
                        } else {
                            renamed += 1;
                        }
                        out.file(at, bytes.clone());
                    }
                    None => panic!("no keep-both name is free for {name}"),
                }
            }
        }
    }
    (out, added, renamed, deduped)
}

#[test]
fn lifecycle_round_trip_is_byte_identical() {
    let env = Env::new();
    let work = env.work();
    let daemon = env.start_daemon();
    let first_archive = work.join("first.7z");
    let second_archive = work.join("second.7z");

    // 1. Add the whole corpus from disk; every source is deleted.
    let mut first = testdata::default_corpus();
    corpus::write_to(&work, &first);
    let out = lokr_ok(&env, &["add", "first.7z", "corpus"], &line(FIRST_PW));
    assert_eq!(
        out,
        format!(
            "{}: added {}, replaced 0, unchanged 0\n",
            first_archive.display(),
            first.len()
        )
    );
    assert!(!work.join("corpus").exists(), "add deletes every source");
    corpus::assert_archive_eq(&first_archive, FIRST_PW, &first);

    // 2. Check out, compare, check in unchanged: nothing is written.
    let before = fs::read(&first_archive).expect("archive");
    let dir = checkout(&env, &first_archive, FIRST_PW);
    corpus::assert_tree_eq(&dir, &first);
    let out = checkin(&env, &dir, FIRST_PW);
    assert!(out.contains(": 0 files written back"), "{out}");
    assert_eq!(
        fs::read(&first_archive).expect("archive"),
        before,
        "an unchanged checkin writes nothing"
    );

    // 3. Check out, edit 3 files, add 2, delete 1, check in. Write-back never removes: the deleted
    // file stays in the archive.
    let dir = checkout(&env, &first_archive, FIRST_PW);
    let mut flipped = file_bytes(&first, "corpus/sizes/65537.bin");
    flipped[65_536] ^= 0xFF;
    let mut appended = file_bytes(&first, "corpus/sizes/words-300k.txt");
    appended.extend_from_slice(b"\nappended in a checkout\n");
    let rewritten = testdata::compressible("rewritten note", 777);
    let new_big = testdata::incompressible("new in a checkout", 100_000);
    let new_note = testdata::compressible("new note", 321);
    for (name, bytes) in [
        ("corpus/sizes/65537.bin", &flipped),
        ("corpus/sizes/words-300k.txt", &appended),
        ("corpus/small/level2/level3/note-05.txt", &rewritten),
        ("corpus/sizes/new-100k.bin", &new_big),
        ("corpus/small/level2/new-note.txt", &new_note),
    ] {
        fs::write(dir.join(name), bytes).expect("edit");
        first.file(name, bytes.clone());
    }
    fs::remove_file(dir.join("corpus/small/note-03.txt")).expect("delete");
    let out = checkin(&env, &dir, FIRST_PW);
    assert!(out.contains(": 5 files written back"), "{out}");
    corpus::assert_archive_eq(&first_archive, FIRST_PW, &first);

    // 4. Replace two entries by adding new bytes under their names.
    let replaced_small = testdata::incompressible("replaced 4095", 4095);
    let replaced_bracket = testdata::incompressible("replaced report[1]", 2500);
    for (name, bytes) in [
        ("corpus/sizes/4095.bin", &replaced_small),
        ("corpus/names/report[1].pdf", &replaced_bracket),
    ] {
        fs::create_dir_all(work.join(name).parent().expect("parent")).expect("mkdir");
        fs::write(work.join(name), bytes).expect("write");
        first.file(name, bytes.clone());
    }
    let out = lokr_ok(
        &env,
        &["add", "first.7z", "corpus/sizes/4095.bin", "corpus/names/report[1].pdf"],
        &line(FIRST_PW),
    );
    assert_eq!(
        out,
        format!("{}: added 0, replaced 2, unchanged 0\n", first_archive.display())
    );
    corpus::assert_archive_eq(&first_archive, FIRST_PW, &first);
    // Only the replaced files' parent dirs are left on disk; the next add must not take them.
    let left = testdata::read_tree(&work.join("corpus")).expect("left tree");
    assert!(
        left.entries().values().all(|entry| *entry == ModelEntry::Dir),
        "{left:?}"
    );
    fs::remove_dir_all(work.join("corpus")).expect("remove empty dirs");

    // 5. A second archive under another password, from a slice of the corpus: shared names with
    // the same bytes (deduped by the merge), shared names with other bytes (renamed, one of them
    // over 64 KiB), and a name of its own.
    let mut second = Model::new();
    for (name, entry) in testdata::default_corpus().entries() {
        if let ModelEntry::File(bytes) = entry
            && (name.starts_with("corpus/small/") || name.starts_with("corpus/names/"))
        {
            second.file(name.clone(), bytes.clone());
        }
    }
    second.file(
        "corpus/small/note-07.txt",
        testdata::compressible("second's note-07", 90),
    );
    second.file(
        "corpus/names/report1.pdf",
        testdata::incompressible("second's report1", 2000),
    );
    second.file(
        "corpus/sizes/65537.bin",
        testdata::incompressible("second's 65537", 65_537),
    );
    second.file(
        "corpus/only-second/notes.txt",
        testdata::compressible("only second", 400),
    );
    second.add_parent_dirs();
    corpus::write_to(&work, &second);
    let out = lokr_ok(&env, &["add", "second.7z", "corpus"], &line(SECOND_PW));
    assert_eq!(
        out,
        format!(
            "{}: added {}, replaced 0, unchanged 0\n",
            second_archive.display(),
            second.len()
        )
    );
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);

    // 6. Merge the first archive into the second. The first one's 1 MiB and 8 MiB files and the
    // checkout's 100,000-byte file are inserted; its 65537.bin is renamed beside the second's.
    let first_bytes = fs::read(&first_archive).expect("first archive");
    let (expected, added, renamed, deduped) = merged(&first, &second);
    assert!(renamed >= 3 && added > 0 && deduped > 0, "{added} {renamed} {deduped}");
    let short = conflict_name("corpus/sizes/65537.bin", &Sha256Digest::of(&flipped), SuffixForm::Short);
    assert_eq!(expected.bytes(&short), Some(flipped.as_slice()));
    assert!(expected.bytes("corpus/sizes/8mib-plus-3.bin").is_some());
    let out = lokr_ok(
        &env,
        &["merge", "first.7z", "second.7z"],
        &format!("{FIRST_PW}\n{SECOND_PW}\n"),
    );
    assert!(
        out.starts_with(&format!(
            "merged {} into {}: added {added}, renamed {renamed}, deduped {deduped}\n",
            first_archive.display(),
            second_archive.display()
        )),
        "{out}"
    );
    second = expected;
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);
    assert_eq!(
        fs::read(&first_archive).expect("first archive"),
        first_bytes,
        "merge never writes SRC"
    );
    let staged: Vec<_> = fs::read_dir(env.root().join("run/lokr/merge"))
        .expect("merge staging root")
        .collect();
    assert!(staged.is_empty(), "merge staging left behind: {staged:?}");

    // 7. Check out both, compare, check in.
    for (archive, password, model) in [
        (&first_archive, FIRST_PW, &first),
        (&second_archive, SECOND_PW, &second),
    ] {
        let dir = checkout(&env, archive, password);
        corpus::assert_tree_eq(&dir, model);
        let out = checkin(&env, &dir, password);
        assert!(out.contains(": 0 files written back"), "{out}");
        corpus::assert_archive_eq(archive, password, model);
    }
    drop(daemon);
}
