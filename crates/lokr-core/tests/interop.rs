//! Interop against the system `7z` (7-Zip 26.00). `#[ignore]`d: run by `otto interop`, not by
//! `otto ci`, because the CI runner's 7z version is unverified. A missing `7z` fails these
//! tests; it never skips them.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lokr_core::engine::{ArchiveKey, ClashRule, EngineError, EntrySource, LockDir, NewEntry, WriteHooks, add, remove};
use lokr_core::testdata::{self, ModelEntry};
use tempfile::TempDir;

const PASSWORD: &str = "interop password";
const SEVEN_ZIP_TIMEOUT: Duration = Duration::from_secs(60);
const ENTRY_NAMES: [&str; 5] = ["alpha.txt", "bravo.txt", "docs", "docs/empty.txt", "charlie.bin"];

/// A lokr archive built in two batches, so it holds a raw-copied block, a new block, an empty
/// file and a directory.
/// The archive, and the temp dir that holds it alive.
/// The archive's own temp dir as the lock dir: these tests are about what 7-Zip reads, not where
/// the lock lives.
fn beside(archive: &Path) -> LockDir {
    LockDir::new(archive.parent().unwrap())
}

struct LokrArchive {
    path: PathBuf,
    dir: TempDir,
}

fn lokr_archive() -> LokrArchive {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().canonicalize().unwrap().join("interop.7z");
    let key = ArchiveKey::new(PASSWORD).unwrap();
    let source = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name.replace('/', "_"));
        fs::write(&path, bytes).unwrap();
        NewEntry::File {
            name: name.to_string(),
            source: EntrySource::Path(path),
        }
    };
    let first = vec![
        source("alpha.txt", b"alpha alpha alpha"),
        source("bravo.txt", b"bravo"),
        NewEntry::Dir { name: "docs".into() },
        source("docs/empty.txt", b""),
    ];
    add(
        &archive,
        &key,
        first,
        ClashRule::Replace,
        &beside(&archive),
        &WriteHooks::none(),
    )
    .unwrap();
    let second = vec![source("charlie.bin", &[0xA5; 100_000])];
    let report = add(
        &archive,
        &key,
        second,
        ClashRule::Replace,
        &beside(&archive),
        &WriteHooks::none(),
    )
    .unwrap();
    assert_eq!(report.raw_copied_blocks, 1);
    LokrArchive { path: archive, dir }
}

/// Run `7z <args> <archive>`, feeding `stdin` (the password line, or nothing), with a timeout.
fn seven_zip(args: &[&str], archive: &Path, stdin: Option<&str>) -> Output {
    let mut child = Command::new("7z")
        .args(args)
        .arg(archive)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("system 7z must be installed for `otto interop`");
    {
        let mut pipe = child.stdin.take().unwrap();
        if let Some(line) = stdin {
            pipe.write_all(line.as_bytes()).unwrap();
            pipe.write_all(b"\n").unwrap();
        }
    }
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > SEVEN_ZIP_TIMEOUT {
            child.kill().unwrap();
            panic!("7z {args:?} timed out after {SEVEN_ZIP_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_version_is_26() {
    let output = Command::new("7z")
        .arg("i")
        .output()
        .expect("system 7z must be installed");
    assert!(text(&output).contains("7-Zip 26.00"), "{}", text(&output));
}

#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_tests_lokr_archive_clean() {
    let fixture = lokr_archive();
    let archive = &fixture.path;
    assert!(fixture.dir.path().exists());
    let output = seven_zip(&["t"], archive, Some(PASSWORD));
    let shown = text(&output);
    assert!(output.status.success(), "7z t failed:\n{shown}");
    assert!(shown.contains("Everything is Ok"), "{shown}");
}

#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_shows_aes_19_on_every_block() {
    let fixture = lokr_archive();
    let archive = &fixture.path;
    assert!(fixture.dir.path().exists());
    let output = seven_zip(&["l", "-slt"], archive, Some(PASSWORD));
    let shown = text(&output);
    assert!(output.status.success(), "7z l -slt failed:\n{shown}");
    // `Path = X` opens a record; its `Method = ...` line follows. The archive's own record
    // summarizes methods without properties (7-Zip prints `7zAES` there for its own archives
    // too); each entry with data shows its block's coders, properties included.
    let mut methods = std::collections::BTreeMap::new();
    let mut path = None;
    for line in shown.lines() {
        if let Some(p) = line.strip_prefix("Path = ") {
            path = Some(p.to_string());
        } else if let Some(m) = line.strip_prefix("Method = ")
            && let Some(p) = path.take()
        {
            methods.insert(p, m.to_string());
        }
    }
    let summary = methods
        .get(archive.to_str().unwrap())
        .unwrap_or_else(|| panic!("archive record not found:\n{shown}"));
    assert!(summary.contains("7zAES"), "archive method: {summary}\n{shown}");
    for name in ["alpha.txt", "bravo.txt", "charlie.bin"] {
        let method = methods
            .get(name)
            .unwrap_or_else(|| panic!("{name} not listed:\n{shown}"));
        assert!(
            method.split(' ').any(|coder| coder == "7zAES:19"),
            "{name}: {method}\n{shown}"
        );
    }
    for name in ["docs", "docs/empty.txt"] {
        assert_eq!(
            methods.get(name).map(String::as_str),
            Some(""),
            "{name} has no data:\n{shown}"
        );
    }
}

#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_without_password_lists_no_entry_names() {
    let fixture = lokr_archive();
    let archive = &fixture.path;
    assert!(fixture.dir.path().exists());
    let output = seven_zip(&["l"], archive, None);
    // 7z echoes the archive path; only what it reveals about the contents counts.
    let shown = text(&output).replace(archive.to_str().unwrap(), "<archive>");
    assert!(!output.status.success(), "7z l without a password must fail:\n{shown}");
    for name in ENTRY_NAMES {
        assert!(!shown.contains(name), "{name} leaked without a password:\n{shown}");
    }
}

/// The default corpus written by lokr in two batches (the 8 MiB file alone in the second, so it
/// has a block of its own), at `root/corpus.7z`.
fn corpus_archive(root: &Path) -> (PathBuf, testdata::Model) {
    let archive = root.join("corpus.7z");
    let key = ArchiveKey::new(PASSWORD).unwrap();
    let model = testdata::default_corpus();
    let (late, early): (Vec<NewEntry>, Vec<NewEntry>) = model
        .entries()
        .iter()
        .map(|(name, entry)| match entry {
            ModelEntry::Dir => NewEntry::Dir { name: name.clone() },
            ModelEntry::File(bytes) => NewEntry::File {
                name: name.clone(),
                source: EntrySource::Bytes(bytes.clone()),
            },
            ModelEntry::Generated(generated) => panic!("the default corpus holds no generated file: {generated:?}"),
        })
        .partition(|entry| entry.name().starts_with("corpus/sizes/8mib"));
    add(
        &archive,
        &key,
        early,
        ClashRule::Replace,
        &beside(&archive),
        &WriteHooks::none(),
    )
    .unwrap();
    let report = add(
        &archive,
        &key,
        late,
        ClashRule::Replace,
        &beside(&archive),
        &WriteHooks::none(),
    )
    .unwrap();
    assert_eq!(report.raw_copied_blocks, 1);
    (archive, model)
}

/// Remove `names` from `archive` through the engine, as `lokr rm` does.
fn remove_names(archive: &Path, names: BTreeSet<String>) -> lokr_core::engine::RemoveReport {
    let key = ArchiveKey::new(PASSWORD).unwrap();
    remove(
        archive,
        &key,
        |_| Ok::<_, EngineError>(names),
        &beside(archive),
        &WriteHooks::none(),
    )
    .unwrap()
}

/// The default corpus (boundary sizes up to 8 MiB, odd names, a 255-byte name, a 32-level path),
/// written by lokr in two batches, extracted by 7-Zip and compared to the model byte for byte.
#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_extracts_every_entry_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (archive, model) = corpus_archive(&root);

    let out = root.join("extracted");
    fs::create_dir(&out).unwrap();
    let output = seven_zip(&["x", &format!("-o{}", out.display())], &archive, Some(PASSWORD));
    let shown = text(&output);
    assert!(output.status.success(), "7z x failed:\n{shown}");
    assert!(shown.contains("Everything is Ok"), "{shown}");
    let found = testdata::read_tree(&out).unwrap();
    if let Some(difference) = model.first_difference(&found) {
        panic!("7z x of {} differs from the model: {difference}", archive.display());
    }
}

/// After a remove that drops a whole block (the 8 MiB file), re-encodes a shared block (a 64 KiB
/// file beside survivors), 7-Zip tests the archive clean
/// and extracts exactly the surviving model.
#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_tests_archive_after_remove() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (archive, mut model) = corpus_archive(&root);

    let doomed: BTreeSet<String> = model
        .entries()
        .keys()
        .filter(|name| {
            *name == "corpus/small/level2"
                || name.starts_with("corpus/small/level2/")
                || *name == "corpus/sizes/8mib-plus-3.bin"
                || *name == "corpus/sizes/65536.bin"
        })
        .cloned()
        .collect();
    assert!(doomed.len() > 20, "{doomed:?}");
    for name in &doomed {
        model.remove(name);
    }
    let report = remove_names(&archive, doomed.clone());
    assert_eq!(report.removed, doomed);
    assert_eq!(report.dropped_blocks, 1, "the 8 MiB file's block is dropped");
    assert_eq!(report.source_blocks_decoded, 1, "the shared block is re-encoded");

    let output = seven_zip(&["t"], &archive, Some(PASSWORD));
    let shown = text(&output);
    assert!(output.status.success(), "7z t failed:\n{shown}");
    assert!(shown.contains("Everything is Ok"), "{shown}");

    let out = root.join("extracted");
    fs::create_dir(&out).unwrap();
    let output = seven_zip(&["x", &format!("-o{}", out.display())], &archive, Some(PASSWORD));
    let shown = text(&output);
    assert!(output.status.success(), "7z x failed:\n{shown}");
    assert!(shown.contains("Everything is Ok"), "{shown}");
    let found = testdata::read_tree(&out).unwrap();
    if let Some(difference) = model.first_difference(&found) {
        panic!(
            "7z x of {} after remove differs from the model: {difference}",
            archive.display()
        );
    }
}

/// Removing every entry leaves an archive 7-Zip tests clean, with no files in it.
#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_tests_emptied_archive() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (archive, model) = corpus_archive(&root);

    let everything: BTreeSet<String> = model.entries().keys().cloned().collect();
    let report = remove_names(&archive, everything.clone());
    assert_eq!(report.removed, everything);

    let output = seven_zip(&["t"], &archive, Some(PASSWORD));
    let shown = text(&output);
    assert!(output.status.success(), "7z t failed:\n{shown}");
    assert!(shown.contains("Everything is Ok"), "{shown}");
    assert!(shown.contains("Files: 0"), "{shown}");

    let output = seven_zip(&["l", "-slt"], &archive, Some(PASSWORD));
    let listed = text(&output);
    assert!(output.status.success(), "7z l -slt failed:\n{listed}");
    let leftovers: Vec<&str> = listed
        .lines()
        .filter(|line| line.starts_with("Path = corpus"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "entries left in the emptied archive: {leftovers:?}"
    );
}
