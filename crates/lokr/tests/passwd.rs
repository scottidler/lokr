//! `lokr passwd` end to end: a real `lokr-daemon` against a temp runtime dir, driven by the `lokr`
//! binary. Every spawned daemon is owned by a `Daemon` guard that kills it on drop.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use common::{Env, text};

const OLD: &str = "Falcon-Cedar-5172-old";
const NEW: &str = "Lantern-Moss-8846-new";

fn ok(what: &str, out: std::process::Output) -> String {
    assert!(out.status.success(), "{what}: {}", text(&out.stderr));
    text(&out.stdout)
}

/// `lokr --password-stdin ls --format json <archive>` fed `stdin`.
fn ls(env: &Env, archive: &str, stdin: &str) -> std::process::Output {
    env.lokr(&["--password-stdin", "ls", "--format", "json", archive], stdin)
}

/// Every path under `root`, relative, with its bytes (`None` for a directory).
fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            let name = path.strip_prefix(root).expect("under root").display().to_string();
            if path.is_dir() {
                found.insert(name, None);
                stack.push(path);
            } else {
                found.insert(name, Some(fs::read(&path).expect("read")));
            }
        }
    }
    found
}

/// Phase 8 criterion: on a cold cache, stdin `old\nnew\nnew\n` changes the password. Then, with
/// the key locked, `ls` with the new password succeeds and with the old one fails.
#[test]
fn passwd_on_a_cold_cache_reads_old_new_new() {
    let env = Env::new();
    let vault = env.make_archive("vault.7z", OLD);
    let daemon = env.start_daemon();
    let out = env.lokr(
        &["--password-stdin", "passwd", "vault.7z"],
        &format!("{OLD}\n{NEW}\n{NEW}\n"),
    );
    assert!(out.status.success(), "passwd: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("changed the password of {}\n", env.shown(&vault))
    );
    // The new key is cached: no password is asked for.
    ok("ls with the cached key", ls(&env, "vault.7z", ""));

    ok("lock", env.lokr(&["lock", "vault.7z"], ""));
    let old = ls(&env, "vault.7z", &format!("{OLD}\n"));
    assert_eq!(old.status.code(), Some(1), "ls with the old password");
    assert_eq!(
        text(&old.stderr),
        format!("Error: wrong password for {}\n", env.shown(&vault))
    );
    ok("ls with the new password", ls(&env, "vault.7z", &format!("{NEW}\n")));
    drop(daemon);

    // After a restart nothing is cached: only the new password opens it.
    let daemon = env.start_daemon();
    ok("ls after restart", ls(&env, "vault.7z", &format!("{NEW}\n")));
    drop(daemon);
}

/// A cached key: only the two new-password lines are read. A mismatch is refused before anything
/// is sent, and the archive keeps its password.
#[test]
fn passwd_with_a_cached_key_reads_only_the_new_password_and_refuses_a_mismatch() {
    let env = Env::new();
    let vault = env.make_archive("vault.7z", OLD);
    let before = fs::read(&vault).expect("read vault");
    let daemon = env.start_daemon();
    ok(
        "unlock",
        env.lokr(&["--password-stdin", "unlock", "vault.7z"], &format!("{OLD}\n")),
    );

    let out = env.lokr(
        &["--password-stdin", "passwd", "vault.7z"],
        &format!("{NEW}\nLantern-Moss-8846-typo\n"),
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "Error: passwords do not match\n");
    assert_eq!(
        fs::read(&vault).expect("read vault"),
        before,
        "a mismatch changed the archive"
    );

    let out = env.lokr(&["--password-stdin", "passwd", "vault.7z"], &format!("{NEW}\n{NEW}\n"));
    assert!(out.status.success(), "passwd: {}", text(&out.stderr));
    ok("lock", env.lokr(&["lock", "vault.7z"], ""));
    ok("ls with the new password", ls(&env, "vault.7z", &format!("{NEW}\n")));
    drop(daemon);
}

/// Codex's addition: after the rotation the full inventory (names, kinds, sizes) and every
/// entry's bytes equal the originals, compared through `lokr get` and `lokr ls`. Another archive
/// that shared the old password keeps it, and keeps its cached key.
#[test]
fn passwd_keeps_every_entry_and_leaves_a_sibling_alone() {
    let env = Env::new();
    let src = env.work().join("src");
    fs::create_dir_all(src.join("docs/sub")).expect("mkdir");
    fs::write(src.join("docs/a.txt"), b"alpha alpha alpha").expect("write");
    fs::write(src.join("docs/empty.txt"), b"").expect("write");
    let photo: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(src.join("photo.jpg"), &photo).expect("write");
    let sibling = env.make_archive("sibling.7z", OLD);
    let daemon = env.start_daemon();
    let new_archive = format!("{OLD}\n{OLD}\n");
    ok(
        "add docs",
        env.lokr(&["--password-stdin", "add", "vault.7z", "src/docs"], &new_archive),
    );
    ok("add photo", env.lokr(&["add", "vault.7z", "src/photo.jpg"], ""));
    ok(
        "unlock sibling",
        env.lokr(&["--password-stdin", "unlock", "sibling.7z"], &format!("{OLD}\n")),
    );

    let listing = ok("ls before", ls(&env, "vault.7z", ""));
    fs::create_dir(env.work().join("before")).expect("mkdir");
    ok(
        "get before",
        env.lokr(&["get", "-o", "before", "vault.7z", "docs", "photo.jpg"], ""),
    );

    ok(
        "passwd",
        env.lokr(&["--password-stdin", "passwd", "vault.7z"], &format!("{NEW}\n{NEW}\n")),
    );
    ok("lock", env.lokr(&["lock", "vault.7z"], ""));
    assert_eq!(ok("ls after", ls(&env, "vault.7z", &format!("{NEW}\n"))), listing);
    fs::create_dir(env.work().join("after")).expect("mkdir");
    ok(
        "get after",
        env.lokr(&["get", "-o", "after", "vault.7z", "docs", "photo.jpg"], ""),
    );
    let before = tree(&env.work().join("before"));
    assert_eq!(
        before.keys().map(String::as_str).collect::<Vec<_>>(),
        ["docs", "docs/a.txt", "docs/empty.txt", "docs/sub", "photo.jpg"]
    );
    assert_eq!(before.get("photo.jpg"), Some(&Some(photo)));
    assert_eq!(tree(&env.work().join("after")), before);

    // The sibling keeps its key: it lists with no password, and opens with the old one.
    ok("ls sibling with its cached key", ls(&env, "sibling.7z", ""));
    ok("lock sibling", env.lokr(&["lock", "sibling.7z"], ""));
    ok(
        "ls sibling with the old password",
        ls(&env, "sibling.7z", &format!("{OLD}\n")),
    );
    assert!(sibling.is_file());
    let staging = env.root().join("run/lokr/merge");
    assert_eq!(
        fs::read_dir(staging).expect("staging root").count(),
        0,
        "staging left behind"
    );
    drop(daemon);
}

/// Refused while the archive has a live checkout, with the same words as `rm`.
#[test]
fn passwd_is_refused_while_a_checkout_is_live() {
    let env = Env::new();
    let vault = env.make_archive("vault.7z", OLD);
    let before = fs::read(&vault).expect("read vault");
    let daemon = env.start_daemon();
    ok(
        "checkout",
        env.lokr(&["--password-stdin", "checkout", "vault.7z"], &format!("{OLD}\n")),
    );
    let out = env.lokr(&["--password-stdin", "passwd", "vault.7z"], &format!("{NEW}\n{NEW}\n"));
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.starts_with(&format!("Error: {} has a live checkout (", env.shown(&vault)))
            && err.ends_with("); check it in first\n"),
        "{err}"
    );
    assert_eq!(fs::read(&vault).expect("read vault"), before);
    drop(daemon);
}

/// A missing archive is refused before any password is read.
#[test]
fn passwd_of_a_missing_archive_reads_no_password() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let out = env.lokr(&["--password-stdin", "passwd", "none.7z"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        format!("Error: no archive at {}\n", env.shown(env.work().join("none.7z")))
    );
    drop(daemon);
}
