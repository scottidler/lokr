//! Phase 3 end to end: what a failing `lokr` prints. stderr is one `Error: ` line chain, never
//! eyre's `Location:` block (that goes to the log file), and the message names the fix.

mod common;

use std::os::unix::process::CommandExt;
use std::process::{Output, Stdio};

use common::{Env, text};

const PASSWORD: &str = "Falcon-Pewter-5521-errors";

fn stdin() -> String {
    format!("{PASSWORD}\n")
}

/// A failed `lokr` run whose stderr is the house shape; returns the stderr.
fn assert_house_error(what: &str, out: &Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{what}: {}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.starts_with("Error: "), "{what}: {err}");
    assert!(!err.contains("Location:"), "{what}: {err}");
    err
}

#[test]
fn no_error_prints_a_location_line() {
    let env = Env::new();

    let out = env.lokr(&["status"], "");
    let err = assert_house_error("no daemon", &out);
    assert!(
        err.contains(&format!(
            "no lokr daemon at {}; run lokr daemon install, or systemctl --user start lokr-daemon",
            env.socket().display()
        )),
        "{err}"
    );

    let daemon = env.start_daemon();
    let out = env.lokr(&["--password-stdin", "checkout", "nope.7z"], &stdin());
    let err = assert_house_error("missing archive", &out);
    assert!(err.contains("no archive at"), "{err}");

    env.make_archive("box.7z", PASSWORD);
    let out = env.lokr(
        &["--password-stdin", "rm", "box.7z", "statement.pdf"],
        "not-the-password\n",
    );
    let err = assert_house_error("wrong password", &out);
    assert!(err.contains("wrong password"), "{err}");

    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "nothing-like-it"], &stdin());
    let err = assert_house_error("no match", &out);
    assert!(err.contains("matches no entry"), "{err}");

    let out = env.lokr(&["--password-stdin", "checkout", "box.7z"], &stdin());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "statement.pdf"], &stdin());
    let err = assert_house_error("live checkout", &out);
    assert!(err.contains("has a live checkout"), "{err}");
    drop(daemon);
}

#[test]
fn the_error_is_in_the_log_file() {
    let env = Env::new();
    let out = env.lokr(&["status"], "");
    assert_house_error("no daemon", &out);
    let logs = env.all_logs();
    let log = logs
        .iter()
        .find(|(path, _)| path.file_name().is_some_and(|n| n == "lokr.log"))
        .expect("lokr.log");
    assert!(common::contains(&log.1, b"no lokr daemon at"), "{}", text(&log.1));
}

#[test]
fn no_tty_password_names_unlock_and_password_stdin() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let archive = env.make_archive("box.7z", PASSWORD);

    let mut command = env.command(env!("CARGO_BIN_EXE_lokr"));
    command
        .args(["checkout", "box.7z"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the forked child before exec and calls only setsid(2), which
    // is async-signal-safe; it starts a session with no controlling terminal.
    unsafe {
        command.pre_exec(|| nix::unistd::setsid().map(drop).map_err(std::io::Error::from));
    }
    let out = command.output().expect("spawn lokr");
    let err = assert_house_error("no tty", &out);
    let archive = env.shown(&archive);
    assert!(
        err.contains(&format!(
            "no terminal to ask for the password of {archive}; run lokr unlock {archive} in a terminal, or pass --password-stdin"
        )),
        "{err}"
    );
    drop(daemon);
}

#[test]
fn no_match_suggests_the_entry_with_that_file_name() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let archive = env.make_archive("box.7z", PASSWORD);

    let out = env.lokr(
        &["--password-stdin", "rm", "box.7z", "old/long/path/statement.pdf"],
        &stdin(),
    );
    let err = assert_house_error("old long name", &out);
    assert!(
        err.contains(&format!(
            "old/long/path/statement.pdf matches no entry in {}; did you mean statement.pdf?",
            env.shown(&archive)
        )),
        "{err}"
    );

    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "statment.pdf"], &stdin());
    let err = assert_house_error("typo", &out);
    assert!(err.contains("did you mean statement.pdf?"), "{err}");
    drop(daemon);
}

/// E2: an operand that is neither a file nor a checkout id is not an archive, and says so.
#[test]
fn checkin_of_a_missing_archive_says_no_archive() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let out = env.lokr(&["checkin", "bx.7z"], "");
    let err = assert_house_error("checkin of a missing archive", &out);
    assert!(err.contains("no archive at"), "{err}");
    assert!(!err.contains("malformed"), "{err}");
    drop(daemon);
}

/// E3: only `rm` has `--glob`, so only `rm` offers it.
#[test]
fn rm_of_an_unmatched_glob_shaped_operand_offers_glob_and_get_does_not() {
    let env = Env::new();
    let daemon = env.start_daemon();
    env.make_archive("box.7z", PASSWORD);

    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "trip/*.png"], &stdin());
    let err = assert_house_error("rm glob-shaped", &out);
    assert!(err.contains("trip/*.png matches no entry in"), "{err}");
    assert!(
        err.trim_end().ends_with("pass --glob to match it as a pattern"),
        "{err}"
    );

    std::fs::create_dir(env.work().join("out")).expect("mkdir out");
    let out = env.lokr(
        &["--password-stdin", "get", "-o", "out", "box.7z", "trip/*.png"],
        &stdin(),
    );
    let err = assert_house_error("get glob-shaped", &out);
    assert!(err.contains("trip/*.png matches no entry in"), "{err}");
    assert!(!err.contains("--glob"), "{err}");

    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "nothing-like-it"], &stdin());
    let err = assert_house_error("rm plain name", &out);
    assert!(!err.contains("--glob"), "{err}");
    drop(daemon);
}

/// A runtime dir whose `lokr/daemon.sock` socket path is `len` bytes.
fn runtime_dir_for_socket_len(env: &Env, name: &str, len: usize) -> std::path::PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let tail = "/lokr/daemon.sock".len();
    let base = env.root().join(name);
    let pad = len - tail - base.as_os_str().len() - 1;
    let dir = base.join("x".repeat(pad));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .expect("mkdir long runtime dir");
    assert_eq!(dir.join("lokr").join("daemon.sock").as_os_str().len(), len);
    dir
}

/// E6: 107 bytes is the longest socket path both bins take; 108 is refused in words.
#[test]
fn a_socket_path_of_107_bytes_works_and_108_is_refused_by_both_bins() {
    let env = Env::new();
    let ok = runtime_dir_for_socket_len(&env, "r107", 107);
    let mut daemon = common::Daemon::adopt(env.spawn_daemon_process_with(&[("XDG_RUNTIME_DIR", ok.as_os_str())]));
    let socket = ok.join("lokr").join("daemon.sock");
    let deadline = std::time::Instant::now() + common::STARTUP;
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(daemon.try_wait().is_none(), "daemon exited at 107 bytes");
        assert!(std::time::Instant::now() < deadline, "no socket at 107 bytes");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = env.lokr_env(&["status"], "", &[("XDG_RUNTIME_DIR", ok.to_str().expect("utf8"))]);
    assert!(out.status.success(), "107: {}", text(&out.stderr));
    drop(daemon);

    let too_long = runtime_dir_for_socket_len(&env, "r108", 108);
    let out = env.lokr_env(
        &["status"],
        "",
        &[("XDG_RUNTIME_DIR", too_long.to_str().expect("utf8"))],
    );
    let err = assert_house_error("lokr at 108", &out);
    assert!(err.contains("too long for a unix socket"), "{err}");
    assert!(!err.contains("SUN_LEN"), "{err}");

    let mut child = env.spawn_daemon_process_with(&[("XDG_RUNTIME_DIR", too_long.as_os_str())]);
    let status = common::wait_exit(&mut child, common::STARTUP);
    assert!(!status.success());
    let daemon_err = std::fs::read_to_string(env.daemon_stderr()).unwrap_or_default();
    assert!(daemon_err.contains("too long for a unix socket"), "{daemon_err}");
    assert!(
        !too_long.join("lokr").exists(),
        "a refused daemon touches nothing: no lokr dir, so no checkouts dir"
    );
}
