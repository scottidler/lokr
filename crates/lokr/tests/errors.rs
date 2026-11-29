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
    let archive = archive.display();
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
            archive.display()
        )),
        "{err}"
    );

    let out = env.lokr(&["--password-stdin", "rm", "box.7z", "statment.pdf"], &stdin());
    let err = assert_house_error("typo", &out);
    assert!(err.contains("did you mean statement.pdf?"), "{err}");
    drop(daemon);
}
