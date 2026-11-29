//! `lokr ls` end to end against a real `lokr-daemon`: names, kinds and sizes from the header, the
//! house format rule (JSON when piped, `--format` in any case), the reply cap, and no file written.

mod common;

use std::fs;
use std::path::Path;

use common::{Daemon, Env, text};
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};

const PW: &str = "Gentian-Ferry-8841-listing";

fn line() -> String {
    format!("{PW}\n")
}

fn build(env: &Env, name: &str, entries: Vec<NewEntry>) {
    engine::add(
        &env.work().join(name),
        &ArchiveKey::new(PW).expect("key"),
        entries,
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("build archive");
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

/// Every path under `dir` with its length and mtime, sorted: a file that appears, vanishes or is
/// rewritten changes it.
fn snapshot(dir: &Path) -> Vec<(String, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).expect("read_dir") {
            let path = entry.expect("entry").path();
            let meta = fs::symlink_metadata(&path).expect("stat");
            if meta.is_dir() {
                stack.push(path.clone());
            }
            out.push((path.display().to_string(), meta.len(), meta.modified().expect("mtime")));
        }
    }
    out.sort();
    out
}

fn json(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_str(&text(&out.stdout)).unwrap_or_else(|e| panic!("not json ({e}): {}", text(&out.stdout)))
}

#[test]
fn ls_lists_names_sizes_and_dirs_without_writing_a_file() {
    let env = Env::new();
    let daemon: Daemon = env.start_daemon();
    build(
        &env,
        "box.7z",
        vec![
            NewEntry::Dir { name: "trip".into() },
            file("trip/a.jpg", &[7u8; 2048]),
            file("notes.txt", b"hello"),
            file("empty.txt", b""),
        ],
    );
    // The first ls prompts and caches the key, which writes nothing; measure the second.
    let first = env.lokr(&["--password-stdin", "ls", "box.7z"], &line());
    assert!(first.status.success(), "ls: {}", text(&first.stderr));
    let before = (snapshot(&env.root().join("work")), snapshot(&env.root().join("run")));
    let archive_before = fs::read(env.work().join("box.7z")).expect("read archive");

    let piped = env.lokr(&["--password-stdin", "ls", "box.7z"], &line());
    assert!(piped.status.success(), "ls: {}", text(&piped.stderr));
    assert_eq!(
        json(&piped),
        serde_json::json!({"entries": [
            {"name": "empty.txt", "kind": "file", "size": 0},
            {"name": "notes.txt", "kind": "file", "size": 5},
            {"name": "trip", "kind": "dir"},
            {"name": "trip/a.jpg", "kind": "file", "size": 2048},
        ]}),
        "piped stdout is json, sizes in bytes"
    );

    let yaml = env.lokr(&["ls", "--format", "YAML", "box.7z"], "");
    assert!(yaml.status.success(), "ls yaml: {}", text(&yaml.stderr));
    assert_eq!(
        text(&yaml.stdout),
        "entries:\n- name: empty.txt\n  kind: file\n  size: 0 B\n- name: notes.txt\n  kind: file\n  size: 5 B\n- name: trip\n  kind: dir\n- name: trip/a.jpg\n  kind: file\n  size: 2.00 KiB\n"
    );
    let forced = env.lokr(&["ls", "--format", "Json", "box.7z"], "");
    assert_eq!(json(&forced), json(&piped));

    assert_eq!(
        before,
        (snapshot(&env.root().join("work")), snapshot(&env.root().join("run"))),
        "ls wrote or touched a file"
    );
    assert_eq!(
        archive_before,
        fs::read(env.work().join("box.7z")).expect("read archive")
    );
    drop(daemon);
}

#[test]
fn ls_of_an_empty_archive_prints_an_empty_list_and_a_missing_one_fails() {
    let env = Env::new();
    let daemon = env.start_daemon();
    build(&env, "box.7z", vec![file("x", b"1")]);
    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "x"], &line());
    assert!(out.status.success(), "rm: {}", text(&out.stderr));

    let yaml = env.lokr(&["ls", "--format", "yaml", "box.7z"], "");
    assert!(yaml.status.success(), "ls: {}", text(&yaml.stderr));
    assert_eq!(text(&yaml.stdout), "entries: []\n");

    let missing = env.lokr(&["ls", "nope.7z"], "");
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        text(&missing.stderr).contains("no archive at"),
        "{}",
        text(&missing.stderr)
    );
    assert!(!env.work().join("nope.7z").exists(), "ls must not create an archive");
    drop(daemon);
}

#[test]
fn ls_of_5000_entries_stays_under_the_reply_cap_and_reports_more() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let entries: Vec<NewEntry> = (0..5000)
        .map(|i| file(&format!("photos/img-{i:05}.jpg"), b"x"))
        .collect();
    build(&env, "box.7z", entries);

    let out = env.lokr(&["--password-stdin", "ls", "--format", "json", "box.7z"], &line());
    assert!(out.status.success(), "ls: {}", text(&out.stderr));
    assert!(out.stdout.len() < 80 * 1024, "reply is {} bytes", out.stdout.len());
    let doc = json(&out);
    let listed = doc["entries"].as_array().expect("entries");
    let more = doc["more"].as_u64().expect("more is reported when the list is cut");
    assert!(!listed.is_empty() && listed.len() < 5000, "listed {}", listed.len());
    assert_eq!(listed.len() as u64 + more, 5000);
    assert_eq!(listed[0]["name"], "photos/img-00000.jpg");
    assert_eq!(listed[1]["name"], "photos/img-00001.jpg");
    drop(daemon);
}
