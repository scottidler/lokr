//! Phase 3 end to end: a real `lokr-daemon` against a temp `XDG_RUNTIME_DIR`, `XDG_CONFIG_HOME`
//! and `XDG_DATA_HOME`, driven by `lokr --password-stdin`. Every spawned daemon is owned by a
//! `Daemon` guard (in `common`) that kills it on drop, panics included.

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::Path;

use common::{Env, STARTUP, contains, text, wait_exit};

const PASSWORD: &str = "Zebra-Quartz-9931-custody";
/// `rm.7z`'s own password, never cached before its `rm`, so that `rm` has to prompt.
const RM_PASSWORD: &str = "Walrus-Ember-4417-remove";
const LS_PASSWORD: &str = "Heron-Quartz-9063-listing";
const GET_PASSWORD: &str = "Kestrel-Marble-3378-getting";
/// `box.7z`'s password after `passwd`.
const PASSWD_PASSWORD: &str = "Ptarmigan-Slate-6620-passwd";

/// What `lokr` says when nothing answers on `env`'s socket.
fn no_daemon(env: &Env) -> String {
    format!(
        "no lokr daemon at {}; run lokr daemon install, or lokr daemon start",
        env.socket().display()
    )
}

/// Key custody hardening D5: under a finite hard `RLIMIT_MEMLOCK` the daemon starts, does not
/// lock its memory, and `status` says so with the limit. The `Locked` path is unit-tested only: an
/// unprivileged test cannot raise a hard limit.
#[test]
fn status_reports_memory_not_locked_under_a_finite_memlock_limit() {
    let env = Env::new();
    // 64 KiB, the smallest default any kernel has shipped: lowering a hard limit needs no
    // privilege, raising one does, so this spawns on any runner.
    let daemon = env.start_daemon_with_memlock(65_536, 65_536);
    let out = env.lokr(&["status", "--format", "json"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    let json = text(&out.stdout);
    assert!(json.contains(r#""memory":{"not-locked":{"limit":65536}}"#), "{json}");
    let out = env.lokr(&["status", "--format", "yaml"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    let yaml = text(&out.stdout);
    assert!(
        yaml.contains("memory: not locked (RLIMIT_MEMLOCK is 64 KiB; see README \"Swap and hibernation\")\n"),
        "{yaml}"
    );
    assert!(daemon.terminate().success());
    let log = fs::read_to_string(env.root().join("data/lokr/logs/lokr-daemon.log")).expect("daemon log");
    assert!(
        log.contains("memory not locked: the hard RLIMIT_MEMLOCK is 65536 bytes"),
        "{log}"
    );
}

/// Audit round 3 finding 4: the systemd unit sets no `RUST_LOG`, so the daemon's default filter
/// must keep its info and warn lines (custody, checkout, locked watch batches).
#[test]
fn daemon_logs_info_with_rust_log_unset() {
    let env = Env::new();
    let daemon = env.start_daemon_without_log_filter();
    assert!(daemon.terminate().success());
    let log = fs::read(env.root().join("data/lokr/logs/lokr-daemon.log")).expect("daemon log");
    assert!(
        contains(&log, b"INFO") && contains(&log, b"run: SIGTERM"),
        "{}",
        text(&log)
    );
    assert!(
        !contains(&log, b"DEBUG"),
        "debug lines without RUST_LOG:\n{}",
        text(&log)
    );
}

#[test]
fn password_never_logged() {
    let env = Env::new();
    let existing = env.make_archive("box.7z", PASSWORD);
    let daemon = env.start_daemon();

    let out = env.lokr(&["--password-stdin", "unlock", "box.7z"], &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "unlock existing: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("unlocked {}\n", env.shown(&existing)));

    let fresh = env.work().join("new.7z");
    let out = env.lokr(
        &["--password-stdin", "unlock", "new.7z"],
        &format!("{PASSWORD}\n{PASSWORD}\n"),
    );
    assert!(out.status.success(), "unlock new: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "unlocked {} (new: the first add creates it with this password)\n",
            env.shown(&fresh)
        )
    );

    // `add` to an archive with no key: the daemon asks, the CLI prompts (stdin), unlocks, resends.
    let doc = env.work().join("doc.txt");
    fs::write(&doc, b"statement body").expect("write doc");
    let out = env.lokr(
        &["--password-stdin", "add", "added.7z", "doc.txt"],
        &format!("{PASSWORD}\n{PASSWORD}\n"),
    );
    assert!(out.status.success(), "add: {}", text(&out.stderr));
    assert!(!doc.exists(), "add did not delete its source");
    let added = env.work().join("added.7z");

    // `rm` on an archive with no key: the daemon asks, the CLI prompts (stdin), unlocks, resends.
    // Its password differs from every cached one, so no cached key opens it by probing.
    let rm_archive = env.make_archive("rm.7z", RM_PASSWORD);
    let rm_args = ["--password-stdin", "rm", "rm.7z", "statement.pdf"];
    let out = env.lokr(&rm_args, &format!("{RM_PASSWORD}\n"));
    assert!(out.status.success(), "rm: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("{}: removed 1\n  statement.pdf\n", env.shown(&rm_archive))
    );
    // A refused rm, and a refused unlock that carried the password: each `Response::Error` is
    // logged at warn, the password never.
    let out = env.lokr(&rm_args, &format!("{RM_PASSWORD}\n"));
    assert_eq!(out.status.code(), Some(1), "second rm: {}", text(&out.stdout));
    // The daemon refuses an unlock of a directory that does not exist; the CLI would stop at the
    // identity first, so the refusal that reaches the daemon is a wrong password.
    let out = env.lokr(&["--password-stdin", "unlock", "rm.7z"], &format!("{PASSWORD}\n"));
    assert_eq!(
        out.status.code(),
        Some(1),
        "unlock wrong password: {}",
        text(&out.stdout)
    );

    // `ls` on an archive with no key prompts, caches the key, and lists. Its password differs from
    // every cached one, so only the prompt can have supplied it.
    let ls_archive = env.make_archive("ls.7z", LS_PASSWORD);
    let out = env.lokr(&["--password-stdin", "ls", "ls.7z"], &format!("{LS_PASSWORD}\n"));
    assert!(out.status.success(), "ls: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "{\"entries\":[{\"name\":\"statement.pdf\",\"kind\":\"file\",\"size\":19}]}\n"
    );
    // A refused ls (a password that does not open the archive) is logged at warn, never with the
    // password.
    env.make_archive("other.7z", "Plover-Basalt-2290-other");
    let out = env.lokr(&["--password-stdin", "ls", "other.7z"], &format!("{LS_PASSWORD}\n"));
    assert_eq!(
        out.status.code(),
        Some(1),
        "ls of an archive the password does not open"
    );

    // `get` on an archive with no key prompts, caches the key, and writes the entry. Its password
    // differs from every cached one, so only the prompt can have supplied it.
    let get_archive = env.make_archive("get.7z", GET_PASSWORD);
    fs::create_dir(env.work().join("got")).expect("mkdir got");
    let out = env.lokr(
        &["--password-stdin", "get", "-o", "got", "get.7z", "statement.pdf"],
        &format!("{GET_PASSWORD}\n"),
    );
    assert!(out.status.success(), "get: {}", text(&out.stderr));
    assert!(env.work().join("got/statement.pdf").is_file(), "get wrote nothing");
    // A refused get (a password that does not open the archive) is logged at warn, never with the
    // password.
    let out = env.lokr(
        &["--password-stdin", "get", "-o", "got", "other.7z", "statement.pdf"],
        &format!("{GET_PASSWORD}\n"),
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "get of an archive the password does not open"
    );

    // `passwd` on a cached archive: the new password goes out in a `Passwd` request, twice on
    // stdin; neither log may carry it.
    let out = env.lokr(
        &["--password-stdin", "passwd", "box.7z"],
        &format!("{PASSWD_PASSWORD}\n{PASSWD_PASSWORD}\n"),
    );
    assert!(out.status.success(), "passwd: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("changed the password of {}\n", env.shown(&existing))
    );

    let status = env.lokr(&["status"], "");
    assert!(status.status.success(), "status: {}", text(&status.stderr));
    let shown = text(&status.stdout);
    assert!(shown.contains(&existing.display().to_string()), "{shown}");
    assert!(shown.contains(&fresh.display().to_string()), "{shown}");
    assert!(shown.contains(&added.display().to_string()), "{shown}");
    assert!(shown.contains(&rm_archive.display().to_string()), "{shown}");
    assert!(shown.contains(&ls_archive.display().to_string()), "{shown}");
    assert!(shown.contains(&get_archive.display().to_string()), "{shown}");
    assert!(
        !shown.contains(PASSWORD)
            && !shown.contains(RM_PASSWORD)
            && !shown.contains(LS_PASSWORD)
            && !shown.contains(GET_PASSWORD)
            && !shown.contains(PASSWD_PASSWORD),
        "{shown}"
    );

    assert!(daemon.terminate().success());

    let utf16: Vec<u8> = PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let logs = env.all_logs();
    let rm_utf16: Vec<u8> = RM_PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let ls_utf16: Vec<u8> = LS_PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let get_utf16: Vec<u8> = GET_PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let passwd_utf16: Vec<u8> = PASSWD_PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for (path, bytes) in &logs {
        assert!(
            !contains(bytes, PASSWD_PASSWORD.as_bytes()),
            "passwd's new password in {}",
            path.display()
        );
        assert!(
            !contains(bytes, &passwd_utf16),
            "UTF-16 passwd new password in {}",
            path.display()
        );
        assert!(
            !contains(bytes, GET_PASSWORD.as_bytes()),
            "get password in {}",
            path.display()
        );
        assert!(
            !contains(bytes, &get_utf16),
            "UTF-16 get password in {}",
            path.display()
        );
        assert!(
            !contains(bytes, LS_PASSWORD.as_bytes()),
            "ls password in {}",
            path.display()
        );
        assert!(!contains(bytes, &ls_utf16), "UTF-16 ls password in {}", path.display());
        assert!(!contains(bytes, PASSWORD.as_bytes()), "password in {}", path.display());
        assert!(!contains(bytes, &utf16), "UTF-16 password in {}", path.display());
        assert!(
            !contains(bytes, RM_PASSWORD.as_bytes()),
            "rm password in {}",
            path.display()
        );
        assert!(!contains(bytes, &rm_utf16), "UTF-16 rm password in {}", path.display());
    }
    // The redacted request lines are in both logs, so logging really ran at this level.
    for (name, line) in [
        ("lokr-daemon.log", "request: Unlock"),
        ("lokr.log", "send: Unlock"),
        ("lokr-daemon.log", "request: Passwd"),
        ("lokr.log", "send: Passwd"),
    ] {
        let (_, bytes) = logs
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .unwrap_or_else(|| panic!("no {name}"));
        assert!(
            contains(bytes, line.as_bytes()) && contains(bytes, b"<redacted>"),
            "{name} has no redacted {line:?}:\n{}",
            text(bytes)
        );
    }
    // The rm ran at this level too, and both refusals left a warn line naming kind and archive.
    let (_, daemon_log) = logs
        .iter()
        .find(|(path, _)| path.ends_with("lokr-daemon.log"))
        .expect("no lokr-daemon.log");
    let rm_shown = rm_archive.display().to_string();
    // The rm prompted: its key came from the unlock the CLI sent, not from probing a cached key.
    assert!(
        !contains(
            daemon_log,
            format!("resolve_key: a cached key opens {rm_shown}").as_bytes()
        ),
        "rm.7z was opened by a cached key, so rm never prompted:\n{}",
        text(daemon_log)
    );
    for line in [
        "request: Remove".to_string(),
        "request: List".to_string(),
        format!("list: {}: 1 entries, 1 listed", ls_archive.display()),
        "request: Get".to_string(),
        format!(
            "get: {}: wrote 1 files and 0 dirs into {} (1 of 1 blocks decoded)",
            get_archive.display(),
            env.work().join("got").display()
        ),
        format!("unlock: {rm_shown} unlocked"),
        // The subject is the canonical request; the message is the daemon's, so it names `~/...`.
        format!(
            "rm {rm_shown} failed: statement.pdf matches no entry in {}",
            env.shown(&rm_archive)
        ),
        format!(
            "unlock {rm_shown} failed: wrong password for {}",
            env.shown(&rm_archive)
        ),
    ] {
        assert!(
            contains(daemon_log, line.as_bytes()),
            "lokr-daemon.log has no {line:?}:\n{}",
            text(daemon_log)
        );
    }
    // The refused ls and the refused get each prompted, and the daemon refused each password's
    // unlock with a warn line naming the archive, never the password.
    let other = env.work().join("other.7z");
    let other_refused = format!(
        "unlock {} failed: wrong password for {}",
        other.display(),
        env.shown(&other)
    );
    assert_eq!(
        text(daemon_log).lines().filter(|l| l.contains(&other_refused)).count(),
        2,
        "{}",
        text(daemon_log)
    );
    // The add ran at this level too: its request is in both logs.
    for (name, line) in [("lokr-daemon.log", "request: Add"), ("lokr.log", "send: Add")] {
        let (_, bytes) = logs
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .unwrap_or_else(|| panic!("no {name}"));
        assert!(
            contains(bytes, line.as_bytes()) && contains(bytes, b"added.7z"),
            "{name} has no {line:?} for added.7z:\n{}",
            text(bytes)
        );
    }
}

#[test]
fn no_daemon_exits_1_with_hint() {
    let env = Env::new();
    for args in [&["status"][..], &["--password-stdin", "unlock", "box.7z"][..]] {
        let out = env.lokr(args, &format!("{PASSWORD}\n"));
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = text(&out.stderr);
        assert!(err.contains(&no_daemon(&env)), "{args:?}: {err}");
    }
}

#[test]
fn second_daemon_exits_1_and_keeps_socket() {
    let env = Env::new();
    let first = env.start_daemon();
    let inode = fs::metadata(env.socket()).expect("socket").ino();

    let mut second = env.spawn_daemon_process();
    let status = wait_exit(&mut second, STARTUP);
    assert_eq!(status.code(), Some(1));
    let err = fs::read_to_string(env.daemon_stderr()).expect("stderr");
    assert!(err.contains("another lokr-daemon is running"), "{err}");

    assert_eq!(fs::metadata(env.socket()).expect("socket kept").ino(), inode);
    let out = env.lokr(&["status"], "");
    assert!(
        out.status.success(),
        "first daemon stopped answering: {}",
        text(&out.stderr)
    );
    drop(first);
}

#[test]
fn stale_socket_is_replaced_by_lock_holder() {
    let env = Env::new();
    let lokr_dir = env.root().join("run").join("lokr");
    fs::create_dir_all(&lokr_dir).expect("mkdir");
    fs::set_permissions(&lokr_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    drop(UnixListener::bind(env.socket()).expect("stale socket"));

    let out = env.lokr(&["status"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains(&no_daemon(&env)), "{}", text(&out.stderr));

    let daemon = env.start_daemon();
    let out = env.lokr(&["status"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    drop(daemon);
}

#[test]
fn unlock_wrong_password_exits_1_and_caches_nothing() {
    let env = Env::new();
    env.make_archive("box.7z", PASSWORD);
    let daemon = env.start_daemon();

    let out = env.lokr(
        &["--password-stdin", "unlock", "box.7z"],
        "not-the-password\nsecond-line\n",
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("wrong password"), "{}", text(&out.stderr));

    let status = env.lokr(&["status"], "");
    assert!(
        text(&status.stdout).contains("\"unlocked\":[]"),
        "{}",
        text(&status.stdout)
    );
    drop(daemon);
}

#[test]
fn sigterm_removes_socket_and_exits_0() {
    let env = Env::new();
    let daemon = env.start_daemon();
    assert!(daemon.terminate().success());
    assert!(!env.socket().exists());
    assert!(env.root().join("run").join("lokr").join("daemon.lock").exists());
}

#[test]
fn runtime_dir_and_socket_are_private() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let mode = |path: &Path| fs::symlink_metadata(path).expect("stat").mode() & 0o777;
    assert_eq!(mode(&env.root().join("run").join("lokr")), 0o700);
    assert_eq!(mode(&env.socket()), 0o600);
    drop(daemon);
}

/// E5: unlock of a missing archive reads a confirmation line; one line is refused, and a
/// mismatch is refused. Nothing is cached for a refused unlock.
#[test]
fn unlock_of_a_missing_archive_confirms_the_password() {
    let env = Env::new();
    let daemon = env.start_daemon();

    let out = env.lokr(&["--password-stdin", "unlock", "new.7z"], &format!("{PASSWORD}\n"));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("no confirmation line"),
        "{}",
        text(&out.stderr)
    );

    let out = env.lokr(
        &["--password-stdin", "unlock", "new.7z"],
        &format!("{PASSWORD}\nother\n"),
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("passwords do not match"),
        "{}",
        text(&out.stderr)
    );

    let status = env.lokr(&["status"], "");
    assert!(
        text(&status.stdout).contains("\"unlocked\":[]"),
        "{}",
        text(&status.stdout)
    );
    drop(daemon);
}
