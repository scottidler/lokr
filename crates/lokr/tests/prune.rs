//! `lokr checkin --prune` and the deleted-names hint, end to end: a real `lokr-daemon` against a
//! temp runtime dir, driven by the `lokr` binary. Expiry runs on the daemon's test clock
//! (`LOKR_TEST_CLOCK`, compiled in through this package's `test-seams` dev-dependency). Every
//! daemon is owned by a `Daemon` guard that kills it on drop.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Daemon, Env, text};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};

const PASSWORD: &str = "Heron-Basalt-6402-prune";
const CLOCK_ENV: &str = "LOKR_TEST_CLOCK";
const WAIT: Duration = Duration::from_secs(20);
/// Past the default checkout duration.
const LATER: u64 = 3 * 3600;

fn stdin() -> String {
    format!("{PASSWORD}\n")
}

fn key() -> ArchiveKey {
    ArchiveKey::new(PASSWORD).expect("key")
}

fn start(env: &Env) -> Daemon {
    let clock = env.root().join("clock");
    env.start_daemon_with(&[(CLOCK_ENV, clock.as_os_str())])
}

fn set_clock(env: &Env, secs: u64) {
    fs::write(env.root().join("clock"), format!("{secs}\n")).expect("write clock");
}

/// `box.7z` in the work dir holding `a.txt`, `one.log` and `dir/b.txt`.
fn make_box(env: &Env) -> PathBuf {
    let archive = env.work().join("box.7z");
    let file = |name: &str, bytes: &[u8]| NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    };
    engine::add(
        &archive,
        &key(),
        vec![
            file("a.txt", b"alpha"),
            file("one.log", b"log line"),
            file("dir/b.txt", b"bravo"),
        ],
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("make box");
    archive
}

/// Every file entry with the SHA-256 of its content.
fn archived(archive: &Path) -> BTreeMap<String, Sha256Digest> {
    let mut open = engine::open(archive, &key()).expect("open archive");
    let names = open.entries().into_iter().map(|e| e.name).collect();
    open.hash_entries(&names).expect("hash entries").digests
}

fn sha_of_file(path: &Path) -> Sha256Digest {
    Sha256Digest::of(&fs::read(path).expect("read"))
}

fn checkout(env: &Env) -> PathBuf {
    let out = env.lokr(&["--password-stdin", "checkout", "box.7z"], &stdin());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    PathBuf::from(text(&out.stdout).trim())
}

fn id_of(dir: &Path) -> String {
    dir.file_name().expect("id").to_string_lossy().into_owned()
}

/// `ls --format json` entry names, with the key cached.
fn ls(env: &Env) -> Vec<String> {
    let out = env.lokr(&["--password-stdin", "ls", "--format", "json", "box.7z"], "");
    assert!(out.status.success(), "ls: {}", text(&out.stderr));
    let listing: serde_json::Value = serde_json::from_str(&text(&out.stdout)).expect("ls json");
    listing["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["name"].as_str().expect("name").to_string())
        .collect()
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in fs::read_dir(&at).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(path.clone(), fs::read(&path).expect("read"));
            }
        }
    }
    files
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Phase 9 criterion 1: a file deleted in the checkout is removed by `checkin --prune <archive>`.
#[test]
fn checkin_prune_by_archive_removes_the_deleted_file() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env);
    fs::remove_file(dir.join("one.log")).expect("delete");
    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");

    let out = env.lokr(&["checkin", "--prune", "box.7z"], "");
    assert!(out.status.success(), "checkin --prune: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "checked in {}: 1 file written back\n{}: pruned 1\n  one.log\n",
            id_of(&dir),
            env.shown(&archive)
        )
    );
    assert_eq!(ls(&env), ["a.txt", "dir/b.txt"]);
    assert_eq!(archived(&archive)["a.txt"], Sha256Digest::of(b"alpha edited"));
    assert!(!dir.exists());
    drop(daemon);
}

/// A plain checkin keeps the deleted names, lists them, and prints the `lokr rm` line, which
/// works as printed.
#[test]
fn plain_checkin_keeps_the_deleted_names_and_prints_the_rm_line() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env);
    fs::remove_file(dir.join("one.log")).expect("delete");
    fs::remove_dir_all(dir.join("dir")).expect("delete dir");

    let out = env.lokr(&["checkin", &id_of(&dir)], "");
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    let shown = env.shown(&archive);
    assert_eq!(
        text(&out.stdout),
        format!(
            "checked in {}: 0 files written back\n\
             2 deleted in the checkout are still in the archive:\n  dir\n  one.log\n\
             lokr rm {shown} dir one.log\n",
            id_of(&dir)
        )
    );
    assert_eq!(ls(&env), ["a.txt", "dir/b.txt", "one.log"]);

    let out = env.lokr(&["rm", "box.7z", "dir", "one.log"], "");
    assert!(out.status.success(), "rm: {}", text(&out.stderr));
    assert_eq!(ls(&env), ["a.txt"]);
    drop(daemon);
}

/// Phase 9 criterion 2: the archive changed during the checkout, so `checkin --prune` exits 1, the
/// archive's sha256 is unchanged, and the checkout dir and its manifest survive as they were.
#[test]
fn checkin_prune_refuses_an_archive_changed_during_the_checkout() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env);
    fs::remove_file(dir.join("one.log")).expect("delete");
    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");
    fs::write(env.work().join("later.txt"), b"added during the checkout").expect("write");
    let out = env.lokr(&["add", "box.7z", "later.txt"], "");
    assert!(out.status.success(), "add: {}", text(&out.stderr));
    let before = sha_of_file(&archive);
    let dir_before = snapshot(&dir);
    let manifest = dir.with_extension("json");
    let manifest_before = fs::read(&manifest).expect("manifest");

    let out = env.lokr(&["checkin", "--prune", "box.7z"], "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        format!(
            "Error: {} changed since the checkout; pruned nothing\n",
            env.shown(&archive)
        )
    );
    assert_eq!(text(&out.stdout), "");
    assert_eq!(sha_of_file(&archive), before, "archive unchanged");
    assert_eq!(snapshot(&dir), dir_before, "checkout dir unchanged");
    assert_eq!(fs::read(&manifest).expect("manifest"), manifest_before);

    let out = env.lokr(&["checkin", "box.7z"], "");
    assert!(out.status.success(), "plain checkin: {}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("1 deleted in the checkout are still in the archive:\n  one.log\n"),
        "{stdout}"
    );
    drop(daemon);
}

/// Phase 9 criterion 3: keyless expiry removed the unchanged files; `checkin --prune` then exits 1
/// (before asking for a password, and after an unlock), and every archived entry survives with
/// its hash.
#[test]
fn checkin_prune_refuses_after_keyless_expiry_removed_files() {
    let env = Env::new();
    let archive = make_box(&env);
    let first = start(&env);
    let dir = checkout(&env);
    let id = id_of(&dir);
    fs::write(dir.join("new.txt"), b"brand new").expect("new");
    // Killed, not stopped: no shutdown save, and the next daemon holds no key.
    drop(first);
    let entries = archived(&archive);

    set_clock(&env, LATER);
    let second = start(&env);
    wait_until("keyless expiry to remove the unchanged files", || {
        !dir.join("a.txt").exists()
    });
    assert!(dir.join("new.txt").exists(), "the new file is kept");
    let manifest = dir.with_extension("json");
    let dir_before = snapshot(&dir);
    let manifest_before = fs::read(&manifest).expect("manifest");

    let out = env.lokr(&["--password-stdin", "checkin", "--prune", &id], &stdin());
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        "Error: lokr removed files from this checkout itself; pruned nothing\n"
    );
    assert_eq!(snapshot(&dir), dir_before);
    assert_eq!(fs::read(&manifest).expect("manifest"), manifest_before);
    assert_eq!(archived(&archive), entries);

    let out = env.lokr(&["--password-stdin", "unlock", "box.7z"], &stdin());
    assert!(out.status.success(), "unlock: {}", text(&out.stderr));
    let out = env.lokr(&["checkin", "--prune", &id], "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(text(&out.stderr).ends_with("pruned nothing\n"), "{}", text(&out.stderr));
    // The unlock lets the waiting expiry check the checkout in (without pruning).
    wait_until("the expiry after the unlock", || !dir.exists());
    let after = archived(&archive);
    for (name, digest) in &entries {
        assert_eq!(after.get(name), Some(digest), "{name} survives with its hash");
    }
    assert_eq!(after["new.txt"], Sha256Digest::of(b"brand new"));
    drop(second);
}

/// A deletion-only checkout checked in with `--prune` by archive on a cold key: the password is
/// asked for once, the resend names the checkout, and the entry goes.
#[test]
fn a_deletion_only_prune_on_a_cold_key_asks_once_and_prunes() {
    let env = Env::new();
    let archive = make_box(&env);
    let first = start(&env);
    let dir = checkout(&env);
    drop(first);
    let second = start(&env);
    fs::remove_file(dir.join("one.log")).expect("delete");

    let out = env.lokr(&["--password-stdin", "checkin", "--prune", "box.7z"], &stdin());
    assert!(out.status.success(), "checkin --prune: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "checked in {}: 0 files written back\n{}: pruned 1\n  one.log\n",
            id_of(&dir),
            env.shown(&archive)
        )
    );
    assert!(!archived(&archive).contains_key("one.log"));
    assert!(!dir.exists());
    drop(second);
}

#[test]
fn checkin_help_lists_prune() {
    let env = Env::new();
    let out = env.lokr(&["checkin", "--help"], "");
    assert!(out.status.success());
    let help = text(&out.stdout);
    assert!(help.contains("--prune"), "{help}");
    assert!(help.contains("changed since the"), "{help}");
}

/// Staff-engineer audit, P1 (Phases 7/9): `mv` can name an entry like a lokr helper file. The
/// checkout extracts it and must also see it, so `checkin --prune` of an untouched checkout
/// removes nothing.
#[test]
fn checkin_prune_keeps_an_entry_moved_to_a_lokr_helper_name() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let out = env.lokr(
        &["--password-stdin", "mv", "box.7z", "one.log", ".report.lokr-tmp-42"],
        &stdin(),
    );
    assert!(out.status.success(), "mv: {}", text(&out.stderr));
    let entries = archived(&archive);
    assert!(entries.contains_key(".report.lokr-tmp-42"));
    let dir = checkout(&env);
    assert!(dir.join(".report.lokr-tmp-42").is_file());

    let out = env.lokr(&["checkin", "--prune", "box.7z"], "");
    assert!(out.status.success(), "checkin --prune: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("checked in {}: 0 files written back\n", id_of(&dir))
    );
    assert_eq!(archived(&archive), entries, "every entry survives");
    assert!(!dir.exists());
    drop(daemon);
}
