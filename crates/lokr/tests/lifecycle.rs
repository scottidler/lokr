//! Real data end to end: the seeded default corpus (boundary sizes up to 8 MiB, incompressible and
//! compressible bytes, odd names, a 255-byte name, a 32-level path) through add, checkout,
//! checkin, replace, rm and merge against a real `lokr-daemon`. After every step the archive, and
//! every checkout tree, is compared to an in-memory model, both ways, by kind and bytes; the
//! archive is decoded with sevenz-rust2 directly. Every daemon is reaped on drop.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Env, added_names, corpus, counts_line, text};
use lokr_core::collision::{SuffixForm, conflict_name};
use lokr_core::digest::Sha256Digest;
use lokr_core::testdata::{self, Model, ModelEntry};

const FIRST_PW: &str = "Cinder-Halyard-3306-first";
const SECOND_PW: &str = "Thistle-Moraine-8174-second";

fn line(password: &str) -> String {
    format!("{password}\n")
}

/// A new archive's password, then its confirmation line.
fn new_archive(password: &str) -> String {
    format!("{password}\n{password}\n")
}

/// The entry names `lokr add` listed, sorted.
fn listed_sorted(stdout: &str) -> Vec<String> {
    let mut names = added_names(stdout);
    names.sort();
    names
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
                Some(_) => panic!("the lifecycle corpus puts no dir over a file: {name}"),
            },
            ModelEntry::Generated(generated) => panic!("the lifecycle corpus holds no generated file: {generated:?}"),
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
    let out = lokr_ok(&env, &["add", "first.7z", "corpus"], &new_archive(FIRST_PW));
    assert_eq!(
        counts_line(&out),
        format!(
            "{}: added {}, replaced 0, unchanged 0",
            env.shown(&first_archive),
            first.len()
        )
    );
    assert_eq!(
        listed_sorted(&out),
        first.entries().keys().cloned().collect::<Vec<_>>(),
        "add lists every entry it added"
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

    // 4. Replace two entries by adding new bytes under their names. A file is named by its file
    // name, so the nested names are reached by re-adding the directory root with `--replace`.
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
    let out = lokr_ok(&env, &["add", "--replace", "first.7z", "corpus"], &line(FIRST_PW));
    assert_eq!(
        out,
        format!("{}: added 0, replaced 2, unchanged 3\n", env.shown(&first_archive))
    );
    corpus::assert_archive_eq(&first_archive, FIRST_PW, &first);
    assert!(
        !work.join("corpus").exists(),
        "the sources and their emptied dirs are gone"
    );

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
    let out = lokr_ok(&env, &["add", "second.7z", "corpus"], &new_archive(SECOND_PW));
    assert_eq!(
        listed_sorted(&out),
        second.entries().keys().cloned().collect::<Vec<_>>(),
        "add lists every entry it added"
    );
    assert_eq!(
        counts_line(&out),
        format!(
            "{}: added {}, replaced 0, unchanged 0",
            env.shown(&second_archive),
            second.len()
        )
    );
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);

    // 6. Check out both, compare, check in.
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

    // 7. Remove from both archives, a literal subtree and a `--glob` pattern each, and compare
    // again: the archives, then a fresh checkout of each. The expected model is computed here from
    // the rules (a selected path takes its subtree; a glob's `*` stays in one segment and skips
    // hidden names), not read back from lokr.
    let first_rm = [
        // The literal subtree: `corpus/small/level2`, its dir entry and everything under it.
        Rm::Literal("corpus/small/level2"),
        // `*.pdf` in `corpus/names`: every name but the hidden `.hidden.pdf`.
        Rm::Glob("corpus/names/*.pdf"),
    ];
    let second_rm = [Rm::Literal("corpus/only-second"), Rm::Glob("corpus/small/note-0?.txt")];
    for (archive, password, model, steps) in [
        (&first_archive, FIRST_PW, &mut first, &first_rm),
        (&second_archive, SECOND_PW, &mut second, &second_rm),
    ] {
        for step in steps {
            let (stdout, expected_removed) = step.apply(&env, archive, password, model);
            assert!(
                stdout.starts_with(&format!("{}: removed {expected_removed}\n", env.shown(archive))),
                "{step:?}: {stdout}"
            );
            corpus::assert_archive_eq(archive, password, model);
        }
        let dir = checkout(&env, archive, password);
        corpus::assert_tree_eq(&dir, model);
        let out = checkin(&env, &dir, password);
        assert!(out.contains(": 0 files written back"), "{out}");
        corpus::assert_archive_eq(archive, password, model);
    }
    assert!(first.get("corpus/small/level2").is_none());
    assert!(
        first.get("corpus/names/.hidden.pdf").is_some(),
        "a glob skips hidden names"
    );
    assert!(first.get("corpus/small/note-00.txt").is_some());
    assert!(second.get("corpus/only-second/notes.txt").is_none());
    assert!(second.get("corpus/small/note-07.txt").is_none());
    assert!(second.get("corpus/small/note-10.txt").is_some(), "`?` is one character");

    // 8. Merge the first archive into the second, last: the merge consumes the first. The first
    // one's 1 MiB and 8 MiB files and the checkout's 100,000-byte file are inserted; its
    // 65537.bin is renamed beside the second's. Step 7's rm took the other shared names with
    // other bytes (note-07, the report pdfs, level2's note-05) out of one side, so 65537.bin is
    // the rename left.
    let (expected, added, renamed, deduped) = merged(&first, &second);
    assert!(renamed >= 1 && added > 0 && deduped > 0, "{added} {renamed} {deduped}");
    let short = conflict_name("corpus/sizes/65537.bin", &Sha256Digest::of(&flipped), SuffixForm::Short);
    assert_eq!(expected.bytes(&short), Some(flipped.as_slice()));
    assert!(expected.bytes("corpus/sizes/8mib-plus-3.bin").is_some());
    let out = lokr_ok(
        &env,
        &["merge", "second.7z", "first.7z"],
        &format!("{FIRST_PW}\n{SECOND_PW}\n"),
    );
    assert!(
        out.starts_with(&format!(
            "merged {} into {}: added {added}, renamed {renamed}, deduped {deduped}\n",
            env.shown(&first_archive),
            env.shown(&second_archive)
        )),
        "{out}"
    );
    second = expected;
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);
    assert!(!first_archive.exists(), "merge deletes SRC");
    let staged: Vec<_> = fs::read_dir(env.root().join("run/lokr/merge"))
        .expect("merge staging root")
        .collect();
    assert!(staged.is_empty(), "merge staging left behind: {staged:?}");

    let dir = checkout(&env, &second_archive, SECOND_PW);
    corpus::assert_tree_eq(&dir, &second);
    let out = checkin(&env, &dir, SECOND_PW);
    assert!(out.contains(": 0 files written back"), "{out}");
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);
    drop(daemon);
}

#[derive(Debug)]
enum Rm {
    Literal(&'static str),
    Glob(&'static str),
}

impl Rm {
    /// Run `lokr rm` on `archive`; update `model` by the rules. Returns stdout and the number of
    /// entries the model says were removed (which must be more than none).
    fn apply(&self, env: &Env, archive: &Path, password: &str, model: &mut Model) -> (String, usize) {
        let doomed: Vec<String> = model
            .entries()
            .keys()
            .filter(|name| match self {
                Rm::Literal(subtree) => name.as_str() == *subtree || name.starts_with(&format!("{subtree}/")),
                Rm::Glob(pattern) => glob_selects_with_subtree(pattern, name),
            })
            .cloned()
            .collect();
        assert!(!doomed.is_empty(), "{self:?} selects nothing in the model");
        for name in &doomed {
            model.remove(name);
        }
        let archive = archive.display().to_string();
        let args: Vec<&str> = match self {
            Rm::Literal(name) => vec!["rm", &archive, name],
            Rm::Glob(pattern) => vec!["rm", "--glob", &archive, pattern],
        };
        (lokr_ok(env, &args, &line(password)), doomed.len())
    }
}

/// Whether `dir/<file pattern>` selects `name`: same directory, visible, and the file part fits
/// (`*` any run of characters, `?` one). Only the shapes this test uses: one wildcard in the file
/// part. No pattern here matches a directory, so no subtree pulls in more than the name itself.
fn glob_selects_with_subtree(pattern: &str, name: &str) -> bool {
    let (dir, file) = pattern.rsplit_once('/').expect("a dir and a file part");
    let Some((name_dir, name_file)) = name.rsplit_once('/') else {
        return false;
    };
    if name_dir != dir || name_file.starts_with('.') {
        return false;
    }
    let (head, tail) = file.split_once(['*', '?']).expect("a wildcard");
    if file.contains('*') {
        name_file.starts_with(head) && name_file.ends_with(tail) && name_file.len() >= head.len() + tail.len()
    } else {
        name_file.len() == head.len() + 1 + tail.len() && name_file.starts_with(head) && name_file.ends_with(tail)
    }
}
