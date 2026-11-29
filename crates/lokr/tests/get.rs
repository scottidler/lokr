//! `lokr get` end to end against a real `lokr-daemon`: only the selected entries are written, in
//! the `cp -r` layout (each operand under its last segment), only their blocks are decoded, files
//! are 0600 and dirs 0700, an existing target, two operands on one target or a watched output
//! folder is refused before anything is written, and errors are the house shape.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;

use common::{Env, text};
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};

const PW: &str = "Osprey-Cobalt-7302-getting";

fn line() -> String {
    format!("{PW}\n")
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

/// `work/<name>`, one block per batch.
fn build(env: &Env, name: &str, batches: Vec<Vec<NewEntry>>) -> std::path::PathBuf {
    let archive = env.work().join(name);
    for batch in batches {
        engine::add(
            &archive,
            &ArchiveKey::new(PW).expect("key"),
            batch,
            ClashRule::Replace,
            &env.locks(),
            &WriteHooks::none(),
        )
        .expect("build archive");
    }
    archive
}

/// `dir`'s own mtime: a file created and then removed again still changes it.
fn dir_mtime(dir: &Path) -> std::time::SystemTime {
    fs::metadata(dir).expect("stat").modified().expect("mtime")
}

/// Every path under `dir` with its bytes (empty for a directory), relative and sorted.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).expect("read_dir") {
            let path = entry.expect("entry").path();
            let rel = path.strip_prefix(dir).expect("prefix").display().to_string();
            if fs::symlink_metadata(&path).expect("stat").is_dir() {
                stack.push(path.clone());
                out.push((rel, Vec::new()));
            } else {
                out.push((rel, fs::read(&path).expect("read")));
            }
        }
    }
    out.sort();
    out
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).expect("stat").permissions().mode() & 0o777
}

fn daemon_log(env: &Env) -> String {
    text(&fs::read(env.root().join("data/lokr/logs/lokr-daemon.log")).unwrap_or_default())
}

/// A failed `lokr` run in the house shape; returns the stderr.
fn house_error(what: &str, out: &Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{what}: {}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(err.starts_with("Error: "), "{what}: {err}");
    assert!(!err.contains("Location:"), "{what}: {err}");
    err
}

#[test]
fn get_one_entry_decodes_only_its_block() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let archive = build(
        &env,
        "box.7z",
        vec![
            vec![file("a.txt", b"alpha"), file("a2.txt", b"alpha two")],
            vec![file("b.txt", b"bravo"), file("b2.txt", b"bravo two")],
            vec![file("c.txt", b"charlie")],
        ],
    );

    let out = env.lokr(&["--password-stdin", "get", "box.7z", "b2.txt"], &line());
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: wrote 1 into {}\n  b2.txt\n",
            env.shown(&archive),
            env.shown(env.work())
        )
    );
    assert_eq!(fs::read(env.work().join("b2.txt")).expect("read"), b"bravo two");
    for other in ["a.txt", "a2.txt", "b.txt", "c.txt"] {
        assert!(!env.work().join(other).exists(), "{other} was written");
    }
    let expected = format!(
        "get: {}: wrote 1 files and 0 dirs into {} (1 of 3 blocks decoded)",
        archive.display(),
        env.work().display()
    );
    assert!(daemon_log(&env).contains(&expected), "{}", daemon_log(&env));
    drop(daemon);
}

#[test]
fn get_refuses_an_existing_target_and_writes_nothing() {
    let env = Env::new();
    let daemon = env.start_daemon();
    build(
        &env,
        "box.7z",
        vec![vec![
            file("a.txt", b"alpha"),
            file("b.txt", b"bravo"),
            file("trip/x.jpg", b"photo"),
        ]],
    );
    fs::write(env.work().join("b.txt"), b"mine").expect("write");
    let before = snapshot(&env.work());
    let mtime = dir_mtime(&env.work());

    let out = env.lokr(&["--password-stdin", "get", "box.7z", "a.txt", "b.txt"], &line());
    let err = house_error("existing target", &out);
    assert!(
        err.contains(&format!("{} already exists", env.shown(env.work().join("b.txt")))),
        "{err}"
    );
    assert_eq!(snapshot(&env.work()), before, "get wrote or changed a file");
    assert_eq!(
        dir_mtime(&env.work()),
        mtime,
        "get wrote a file before the check refused"
    );

    // The operand `trip` lands on `trip/x.jpg`, so a file named `trip` is in its parent's way.
    fs::write(env.work().join("trip"), b"a file, not a dir").expect("write");
    let before = snapshot(&env.work());
    let mtime = dir_mtime(&env.work());
    let out = env.lokr(&["get", "box.7z", "a.txt", "trip"], "");
    let err = house_error("file in a parent's way", &out);
    assert!(
        err.contains(&format!(
            "{} is in the way of {}",
            env.shown(env.work().join("trip")),
            env.shown(env.work().join("trip/x.jpg"))
        )),
        "{err}"
    );
    assert_eq!(snapshot(&env.work()), before, "get wrote or changed a file");
    assert_eq!(
        dir_mtime(&env.work()),
        mtime,
        "get wrote a file before the check refused"
    );
    drop(daemon);
}

#[test]
fn get_into_a_watched_dir_is_refused() {
    let env = Env::new();
    let inbox = env.work().join("inbox");
    fs::create_dir(&inbox).expect("mkdir inbox");
    let config = env.root().join("config/lokr");
    fs::create_dir_all(&config).expect("mkdir config");
    // A long debounce: a file that did land in the inbox would still be there to see.
    fs::write(
        config.join("lokr.yml"),
        format!(
            "watch:\n  - path: {}\n    patterns: [\"*\"]\n    archive: box.7z\n    debounce: 1h\n",
            inbox.display()
        ),
    )
    .expect("write config");
    let daemon = env.start_daemon();
    build(
        &env,
        "src.7z",
        vec![vec![
            file("x.jpg", b"photo"),
            file("inbox/y.jpg", b"other"),
            file("deep/z.jpg", b"deeper"),
        ]],
    );

    let out = env.lokr(&["--password-stdin", "get", "-o", "inbox", "src.7z", "x.jpg"], &line());
    let err = house_error("watched -o", &out);
    assert!(
        err.contains(&format!(
            "{} would land in {}, which lokr watches into {}",
            env.shown(inbox.join("x.jpg")),
            env.shown(&inbox),
            env.shown(inbox.join("box.7z"))
        )),
        "{err}"
    );

    // The check runs on the target, not the entry name: `deep/z.jpg` lands on `inbox/z.jpg`.
    let out = env.lokr(&["get", "-o", "inbox", "src.7z", "deep/z.jpg"], "");
    let err = house_error("watched -o, nested entry", &out);
    assert!(
        err.contains(&format!(
            "{} would land in {}",
            env.shown(inbox.join("z.jpg")),
            env.shown(&inbox)
        )),
        "{err}"
    );

    // A target whose parent is a watched subdir of -o (here the cwd): the operand `inbox` lands
    // on `inbox/y.jpg`.
    let out = env.lokr(&["get", "src.7z", "x.jpg", "inbox"], "");
    let err = house_error("watched subdir of -o", &out);
    assert!(
        err.contains(&format!(
            "{} would land in {}",
            env.shown(inbox.join("y.jpg")),
            env.shown(&inbox)
        )),
        "{err}"
    );
    assert!(
        fs::read_dir(&inbox).expect("read inbox").next().is_none(),
        "inbox got a file"
    );
    assert!(
        !env.work().join("x.jpg").exists(),
        "x.jpg was written beside the refused target"
    );

    // The same entry into an unwatched dir is fine.
    let out = env.lokr(&["get", "src.7z", "x.jpg"], "");
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert_eq!(fs::read(env.work().join("x.jpg")).expect("read"), b"photo");
    drop(daemon);
}

#[test]
fn get_writes_mode_0600() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let archive = build(
        &env,
        "box.7z",
        vec![vec![
            file("trip/a.jpg", b"photo a"),
            file("trip/sub/b.jpg", b"photo b"),
            file("trip/empty", b""),
            NewEntry::Dir { name: "hollow".into() },
            file("left.txt", b"not asked for"),
        ]],
    );
    fs::create_dir(env.work().join("out")).expect("mkdir out");
    let out_dir = env.work().join("out");

    let out = env.lokr(
        &[
            "--password-stdin",
            "get",
            "-o",
            "out/../out",
            "box.7z",
            "trip",
            "hollow",
        ],
        &line(),
    );
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: wrote 4 into {}\n  hollow\n  trip/a.jpg\n  trip/empty\n  trip/sub/b.jpg\n",
            env.shown(&archive),
            env.shown(&out_dir)
        ),
        "-o is resolved to a canonical path"
    );
    for file in ["trip/a.jpg", "trip/sub/b.jpg", "trip/empty"] {
        assert_eq!(mode(&out_dir.join(file)), 0o600, "{file}");
    }
    for dir in ["trip", "trip/sub", "hollow"] {
        assert_eq!(mode(&out_dir.join(dir)), 0o700, "{dir}");
    }
    assert_eq!(
        snapshot(&out_dir),
        vec![
            ("hollow".to_string(), Vec::new()),
            ("trip".to_string(), Vec::new()),
            ("trip/a.jpg".to_string(), b"photo a".to_vec()),
            ("trip/empty".to_string(), Vec::new()),
            ("trip/sub".to_string(), Vec::new()),
            ("trip/sub/b.jpg".to_string(), b"photo b".to_vec()),
        ]
    );
    drop(daemon);
}

#[test]
fn get_error_prints_no_location_line() {
    let env = Env::new();
    let daemon = env.start_daemon();
    env.make_archive("box.7z", PW);

    let out = env.lokr(&["--password-stdin", "get", "box.7z", "old/dir/statement.pdf"], &line());
    let err = house_error("no match", &out);
    assert!(err.contains("matches no entry"), "{err}");
    assert!(err.contains("did you mean statement.pdf?"), "{err}");

    let out = env.lokr(&["get", "-o", "missing", "box.7z", "statement.pdf"], "");
    let err = house_error("missing -o", &out);
    assert!(err.contains("cannot resolve output directory"), "{err}");

    let out = env.lokr(&["get", "box.7z", "../statement.pdf"], "");
    let err = house_error("dotdot operand", &out);
    assert!(err.contains("is not a valid entry name"), "{err}");

    let out = env.lokr(&["get", "nope.7z", "statement.pdf"], "");
    let err = house_error("missing archive", &out);
    assert!(err.contains("no archive at"), "{err}");

    fs::write(env.work().join("statement.pdf"), b"mine").expect("write");
    let out = env.lokr(&["get", "box.7z", "statement.pdf"], "");
    let err = house_error("existing target", &out);
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(fs::read(env.work().join("statement.pdf")).expect("read"), b"mine");
    drop(daemon);
}

/// E4: an operand lands under its last segment, as `cp -r` puts it: `trip/x.jpg` is `out/x.jpg`,
/// and no `out/trip` is made.
#[test]
fn get_writes_a_nested_file_under_its_last_segment() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let photo: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
    let archive = build(
        &env,
        "box.7z",
        vec![vec![file("trip/x.jpg", &photo), file("trip/y.jpg", b"other")]],
    );
    fs::create_dir(env.work().join("out")).expect("mkdir out");
    let out_dir = env.work().join("out");

    let out = env.lokr(
        &["--password-stdin", "get", "-o", "out", "box.7z", "trip/x.jpg"],
        &line(),
    );
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: wrote 1 into {}\n  x.jpg\n",
            env.shown(&archive),
            env.shown(&out_dir)
        )
    );
    assert!(!out_dir.join("trip").exists(), "out/trip was made");
    assert_eq!(snapshot(&out_dir), vec![("x.jpg".to_string(), photo)]);
    drop(daemon);
}

/// A dir operand takes its subtree under its own last segment, with the implicit dirs below it and
/// none of the dirs above it.
#[test]
fn get_writes_a_dir_operand_under_its_last_segment() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let archive = build(
        &env,
        "box.7z",
        vec![vec![
            file("trip/sub/a.jpg", b"photo a"),
            file("trip/sub/deep/b.jpg", b"photo b"),
            file("trip/other.jpg", b"not asked for"),
        ]],
    );
    fs::create_dir(env.work().join("out")).expect("mkdir out");
    let out_dir = env.work().join("out");

    let out = env.lokr(&["--password-stdin", "get", "-o", "out", "box.7z", "trip/sub"], &line());
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: wrote 2 into {}\n  sub/a.jpg\n  sub/deep/b.jpg\n",
            env.shown(&archive),
            env.shown(&out_dir)
        )
    );
    assert_eq!(
        snapshot(&out_dir),
        vec![
            ("sub".to_string(), Vec::new()),
            ("sub/a.jpg".to_string(), b"photo a".to_vec()),
            ("sub/deep".to_string(), Vec::new()),
            ("sub/deep/b.jpg".to_string(), b"photo b".to_vec()),
        ]
    );
    for dir in ["sub", "sub/deep"] {
        assert_eq!(mode(&out_dir.join(dir)), 0o700, "{dir}");
    }
    drop(daemon);
}

/// `trip` and `trip/x.jpg` together: the dir lands at `out/trip/...` and the file again at
/// `out/x.jpg`, as `cp -r trip trip/x.jpg out` does.
#[test]
fn get_overlapping_operands_writes_both_targets() {
    let env = Env::new();
    let daemon = env.start_daemon();
    build(
        &env,
        "box.7z",
        vec![vec![file("trip/x.jpg", b"photo"), file("trip/y.jpg", b"other")]],
    );
    fs::create_dir(env.work().join("out")).expect("mkdir out");
    let out_dir = env.work().join("out");

    let out = env.lokr(
        &["--password-stdin", "get", "-o", "out", "box.7z", "trip", "trip/x.jpg"],
        &line(),
    );
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert_eq!(
        snapshot(&out_dir),
        vec![
            ("trip".to_string(), Vec::new()),
            ("trip/x.jpg".to_string(), b"photo".to_vec()),
            ("trip/y.jpg".to_string(), b"other".to_vec()),
            ("x.jpg".to_string(), b"photo".to_vec()),
        ]
    );
    drop(daemon);
}

/// Two operands with one last segment would land on one target: refused, and `out` stays empty.
#[test]
fn get_two_operands_on_one_target_is_refused_and_writes_nothing() {
    let env = Env::new();
    let daemon = env.start_daemon();
    build(
        &env,
        "box.7z",
        vec![vec![
            file("a/IMG_0001.jpg", b"from a"),
            file("b/IMG_0001.jpg", b"from b"),
        ]],
    );
    fs::create_dir(env.work().join("out")).expect("mkdir out");
    let out_dir = env.work().join("out");
    let mtime = dir_mtime(&out_dir);

    let out = env.lokr(
        &[
            "--password-stdin",
            "get",
            "-o",
            "out",
            "box.7z",
            "a/IMG_0001.jpg",
            "b/IMG_0001.jpg",
        ],
        &line(),
    );
    let err = house_error("same target", &out);
    assert!(
        err.contains(&format!(
            "a/IMG_0001.jpg and b/IMG_0001.jpg would both be written to {}; nothing was written",
            env.shown(out_dir.join("IMG_0001.jpg"))
        )),
        "{err}"
    );
    assert_eq!(snapshot(&out_dir), Vec::new(), "out is not empty");
    assert_eq!(dir_mtime(&out_dir), mtime, "get wrote a file before the check refused");
    drop(daemon);
}
