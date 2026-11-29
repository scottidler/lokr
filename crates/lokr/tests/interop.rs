//! CLI interop against the system `7z` (7-Zip 26.00): archives written through the `lokr` binary
//! and a real `lokr-daemon`, read back by 7-Zip. `#[ignore]`d: run by `otto interop`, not by
//! `otto ci`. A missing `7z` fails these tests; it never skips them. Passwords reach 7z on its
//! stdin, never in argv.

mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Env, text};

const OLD: &str = "Pelican-Garnet-3318-interop";
const NEW: &str = "Walnut-Breeze-7754-rotated";
const SEVEN_ZIP_TIMEOUT: Duration = Duration::from_secs(60);

/// Run `7z <args> <archive>`, the password line (if any) on its stdin, with a timeout.
fn seven_zip(args: &[&str], archive: &Path, password: Option<&str>) -> Output {
    let mut child = Command::new("7z")
        .args(args)
        .arg(archive)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("system 7z must be installed for `otto interop`");
    {
        let mut pipe = child.stdin.take().expect("7z stdin");
        if let Some(line) = password {
            pipe.write_all(format!("{line}\n").as_bytes()).expect("write 7z stdin");
        }
    }
    let started = Instant::now();
    while child.try_wait().expect("7z wait").is_none() {
        if started.elapsed() > SEVEN_ZIP_TIMEOUT {
            child.kill().expect("kill 7z");
            panic!("7z {args:?} timed out after {SEVEN_ZIP_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().expect("7z output")
}

fn both(output: &Output) -> String {
    format!("{}\n{}", text(&output.stdout), text(&output.stderr))
}

/// Phase 8 criterion: after `lokr passwd`, 7-Zip tests the archive clean with the new password
/// and fails with the old one. The archive has two blocks, an empty file and a directory.
#[test]
#[ignore = "needs system 7z; run with `otto interop`"]
fn seven_zip_reads_a_rekeyed_archive_with_the_new_password_only() {
    let env = Env::new();
    let src = env.work().join("src");
    std::fs::create_dir_all(src.join("docs")).expect("mkdir");
    std::fs::write(src.join("docs/a.txt"), b"alpha alpha alpha").expect("write");
    std::fs::write(src.join("docs/empty.txt"), b"").expect("write");
    std::fs::write(src.join("photo.bin"), vec![0xA5; 100_000]).expect("write");
    let daemon = env.start_daemon();
    let first = env.lokr(
        &["--password-stdin", "add", "vault.7z", "src/docs"],
        &format!("{OLD}\n{OLD}\n"),
    );
    assert!(first.status.success(), "add docs: {}", text(&first.stderr));
    let second = env.lokr(&["add", "vault.7z", "src/photo.bin"], "");
    assert!(second.status.success(), "add photo: {}", text(&second.stderr));
    let vault = env.work().join("vault.7z");
    let before = seven_zip(&["t"], &vault, Some(OLD));
    assert!(before.status.success(), "7z t before passwd:\n{}", both(&before));

    let out = env.lokr(&["--password-stdin", "passwd", "vault.7z"], &format!("{NEW}\n{NEW}\n"));
    assert!(out.status.success(), "passwd: {}", text(&out.stderr));
    drop(daemon);

    let new = seven_zip(&["t"], &vault, Some(NEW));
    let shown = both(&new);
    assert!(new.status.success(), "7z t with the new password:\n{shown}");
    assert!(shown.contains("Everything is Ok"), "{shown}");
    assert!(shown.contains("Files: 3") && shown.contains("Folders: 1"), "{shown}");
    let old = seven_zip(&["t"], &vault, Some(OLD));
    let shown = both(&old);
    assert!(!old.status.success(), "7z t with the old password must fail:\n{shown}");
    assert!(!shown.contains("Everything is Ok"), "{shown}");
}
