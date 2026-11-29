//! `lokr lock` end to end: a real `lokr-daemon` against a temp runtime dir, driven by the `lokr`
//! binary. Every spawned daemon is owned by a `Daemon` guard that kills it on drop.

mod common;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{Env, text};

const SHARED: &str = "Osprey-Copper-7710-shared";
const OTHER: &str = "Badger-Linen-3054-other";
const WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(20);

/// `lokr --password-stdin ls <archive>` with empty stdin: exit 0 only when the daemon has, or can
/// probe, a key for it.
fn ls_without_password(env: &Env, archive: &str) -> std::process::Output {
    env.lokr(&["--password-stdin", "ls", archive], "")
}

fn unlock(env: &Env, archive: &str, password: &str) {
    let out = env.lokr(&["--password-stdin", "unlock", archive], &format!("{password}\n"));
    assert!(out.status.success(), "unlock {archive}: {}", text(&out.stderr));
}

fn lock(env: &Env, args: &[&str]) -> String {
    let mut argv = vec!["lock"];
    argv.extend_from_slice(args);
    let out = env.lokr(&argv, "");
    assert!(out.status.success(), "lock {args:?}: {}", text(&out.stderr));
    text(&out.stdout)
}

/// `a.7z` and `b.7z` share a password and only `b.7z` is unlocked: before the lock, `a.7z` opens
/// by probing with `b.7z`'s key. After `lock a.7z` it does not, `b.7z` and a different-password
/// `c.7z` keep their keys, a second lock succeeds, and an unlock clears the mark.
#[test]
fn lock_one_archive_leaves_its_siblings_unlocked() {
    let env = Env::new();
    let a = env.make_archive("a.7z", SHARED);
    env.make_archive("b.7z", SHARED);
    env.make_archive("c.7z", OTHER);
    let daemon = env.start_daemon();
    unlock(&env, "b.7z", SHARED);
    unlock(&env, "c.7z", OTHER);

    let before = ls_without_password(&env, "a.7z");
    assert!(
        before.status.success(),
        "a.7z opens by probing before the lock: {}",
        text(&before.stderr)
    );

    assert_eq!(lock(&env, &["a.7z"]), format!("locked {}\n", env.shown(&a)));
    let locked = ls_without_password(&env, "a.7z");
    assert_eq!(locked.status.code(), Some(1), "ls a.7z: {}", text(&locked.stdout));
    assert_eq!(
        text(&locked.stderr),
        format!("Error: --password-stdin: no password for {}\n", env.shown(&a))
    );
    for sibling in ["b.7z", "c.7z"] {
        let out = ls_without_password(&env, sibling);
        assert!(out.status.success(), "ls {sibling}: {}", text(&out.stderr));
    }

    assert_eq!(
        lock(&env, &["a.7z"]),
        format!("locked {}\n", env.shown(&a)),
        "a second lock exits 0"
    );

    unlock(&env, "a.7z", SHARED);
    let out = ls_without_password(&env, "a.7z");
    assert!(out.status.success(), "ls a.7z after unlock: {}", text(&out.stderr));
    drop(daemon);
}

/// Staff-engineer audit, coverage gap (Phase 6): the specified precondition, with nothing run
/// against `a.7z` before the lock. `a.7z` has no cached key and its sibling `b.7z` shares its
/// password; `lock a.7z` marks it, so the probe that would have opened it never runs.
#[test]
fn lock_of_an_uncached_archive_stops_a_sibling_probe() {
    let env = Env::new();
    let a = env.make_archive("a.7z", SHARED);
    env.make_archive("b.7z", SHARED);
    let daemon = env.start_daemon();
    unlock(&env, "b.7z", SHARED);

    assert_eq!(lock(&env, &["a.7z"]), format!("locked {}\n", env.shown(&a)));
    let out = ls_without_password(&env, "a.7z");
    assert_eq!(out.status.code(), Some(1), "ls a.7z: {}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        format!("Error: --password-stdin: no password for {}\n", env.shown(&a))
    );
    let out = ls_without_password(&env, "b.7z");
    assert!(out.status.success(), "ls b.7z: {}", text(&out.stderr));
    drop(daemon);
}

fn write_watch_config(env: &Env, inbox: &Path) {
    let dir = env.root().join("config/lokr");
    fs::create_dir_all(&dir).expect("mkdir config");
    let yaml = format!(
        "watch:\n  - path: {}\n    patterns: [\"*.pdf\"]\n    archive: box.7z\n    debounce: 200ms\n",
        inbox.display()
    );
    fs::write(dir.join("lokr.yml"), yaml).expect("write config");
}

fn watcher_state(env: &Env) -> String {
    let out = env.lokr(&["status", "--format", "json"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("status json");
    report["watchers"][0]["state"].as_str().expect("state").to_string()
}

/// `status` reports the watcher's last published state, so each state is awaited with a deadline.
fn wait_for_state(env: &Env, want: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let state = watcher_state(env);
        if state == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "watcher state {state:?}, waited for {want:?}"
        );
        std::thread::sleep(POLL);
    }
}

/// `lock --all` drops every key: the watcher goes to `waiting for key`, `status` lists nothing
/// unlocked, and a second `lock --all` says `nothing to lock` and exits 0.
#[test]
fn lock_all_sends_the_watcher_to_waiting_for_key() {
    let env = Env::new();
    let inbox = env.work().join("inbox");
    fs::create_dir_all(&inbox).expect("mkdir inbox");
    write_watch_config(&env, &inbox);
    let daemon = env.start_daemon();
    let archive = inbox.join("box.7z");
    let out = env.lokr(
        &["--password-stdin", "unlock", &archive.display().to_string()],
        &format!("{SHARED}\n{SHARED}\n"),
    );
    assert!(out.status.success(), "unlock: {}", text(&out.stderr));
    wait_for_state(&env, "watching");

    assert_eq!(lock(&env, &["--all"]), format!("locked {}\n", env.shown(&archive)));
    wait_for_state(&env, "waiting for key");
    let out = env.lokr(&["status", "--format", "json"], "");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("status json");
    assert_eq!(report["unlocked"], serde_json::json!([]), "{report}");

    assert_eq!(lock(&env, &["--all"]), "nothing to lock\n");
    drop(daemon);
}

#[test]
fn lock_needs_an_archive_or_all() {
    let env = Env::new();
    for args in [&["lock"][..], &["lock", "a.7z", "--all"][..]] {
        let out = env.lokr(args, "");
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out.stderr));
    }
}
