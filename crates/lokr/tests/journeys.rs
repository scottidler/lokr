//! User journeys: a person's day with lokr, driven only through the `lokr` binary against a real
//! `lokr-daemon`, on small files. Each journey is the bar for done of the features it walks:
//! file-name entries, `ls`, `get`, checkout reuse and checkin by archive, honest watch state, the
//! no-daemon message after a restart, the errors a mistake gets, reorganizing with `mv`,
//! changing a password with `passwd`, and cleaning up through a checkout with `checkin --prune`.
//! Every daemon is owned by the [`common::Daemon`] drop guard;
//! run with `--test-threads=1`, as `otto ci` does.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use common::{Env, text};

const PASSWORD: &str = "Juniper-Flint-4417-journey";
const WAIT: Duration = Duration::from_secs(20);

fn stdin() -> String {
    format!("{PASSWORD}\n")
}

/// A new archive's password, then its confirmation line.
fn new_archive() -> String {
    format!("{PASSWORD}\n{PASSWORD}\n")
}

/// `len` bytes of a pattern seeded by `seed`, so two photos never share bytes.
fn photo(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

fn ok(what: &str, out: Output) -> String {
    assert!(out.status.success(), "{what}: {}", text(&out.stderr));
    text(&out.stdout)
}

/// A failed run in the house error shape; returns its stderr.
fn failed(what: &str, out: &Output) -> String {
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{what}: {err}");
    assert!(
        err.starts_with("Error: ") && !err.contains("Location:"),
        "{what}: {err}"
    );
    err
}

/// `lokr ls --format json <archive>`, with the key already cached: the entry names in order.
fn ls(env: &Env, archive: &str) -> Vec<String> {
    let out = ok(
        "ls",
        env.lokr(&["--password-stdin", "ls", "--format", "json", archive], ""),
    );
    names_of(&out)
}

fn names_of(json: &str) -> Vec<String> {
    let listing: serde_json::Value = serde_json::from_str(json).expect("ls json");
    listing["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["name"].as_str().expect("name").to_string())
        .collect()
}

fn status_watcher(env: &Env) -> serde_json::Value {
    let out = ok("status", env.lokr(&["status", "--format", "json"], ""));
    let report: serde_json::Value = serde_json::from_str(&out).expect("status json");
    report["watchers"][0].clone()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Lock a photo folder that lives somewhere other than the cwd, add one more photo later by its
/// absolute path, see it by its file name, take it out, and remove it.
#[test]
fn journey_1_lock_a_photo_folder_then_add_get_and_remove_one_photo() {
    let env = Env::new();
    let trip = env.root().join("pictures/trip");
    write(&trip.join("IMG_0001.jpg"), &photo(1, 48 * 1024));
    write(&trip.join("sub/IMG_0002.jpg"), &photo(2, 96 * 1024));
    let daemon = env.start_daemon();

    let trip_arg = trip.display().to_string();
    let out = ok(
        "add folder",
        env.lokr(&["--password-stdin", "add", "box.7z", &trip_arg], &new_archive()),
    );
    assert!(out.contains("  trip/IMG_0001.jpg\n"), "{out}");
    assert!(!trip.exists(), "the folder is gone once it is archived");
    assert_eq!(
        ls(&env, "box.7z"),
        ["trip", "trip/IMG_0001.jpg", "trip/sub", "trip/sub/IMG_0002.jpg"]
    );

    let later = env.root().join("camera/IMG_0100.jpg");
    let later_bytes = photo(100, 200 * 1024);
    write(&later, &later_bytes);
    let out = ok(
        "add photo",
        env.lokr(&["add", "box.7z", &later.display().to_string()], ""),
    );
    assert!(out.ends_with("\n  IMG_0100.jpg\n"), "{out}");
    assert!(ls(&env, "box.7z").contains(&"IMG_0100.jpg".to_string()));

    let dest = env.work().join("out");
    fs::create_dir(&dest).expect("mkdir out");
    let dest_arg = dest.display().to_string();
    ok("get", env.lokr(&["get", "-o", &dest_arg, "box.7z", "IMG_0100.jpg"], ""));
    let got = dest.join("IMG_0100.jpg");
    assert_eq!(fs::read(&got).expect("read got"), later_bytes);
    assert_eq!(fs::metadata(&got).expect("stat").permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(&dest).expect("read_dir").count(), 1, "only the one photo");

    let out = ok("rm", env.lokr(&["rm", "box.7z", "IMG_0100.jpg"], ""));
    assert!(out.contains("removed 1\n  IMG_0100.jpg\n"), "{out}");
    assert_eq!(
        ls(&env, "box.7z"),
        ["trip", "trip/IMG_0001.jpg", "trip/sub", "trip/sub/IMG_0002.jpg"]
    );
    drop(daemon);
}

/// Edit a document: check it out, edit it, check it out again (same dir, edit still there), check
/// it in by the archive's name, and get the edited copy back out.
#[test]
fn journey_2_edit_a_document_through_a_reused_checkout() {
    let env = Env::new();
    write(&env.work().join("report.txt"), b"draft one\n");
    let daemon = env.start_daemon();
    ok(
        "add",
        env.lokr(&["--password-stdin", "add", "box.7z", "report.txt"], &new_archive()),
    );

    let first = PathBuf::from(ok("checkout", env.lokr(&["checkout", "box.7z"], "")).trim());
    fs::write(first.join("report.txt"), b"draft two, edited\n").expect("edit");
    let second = PathBuf::from(ok("second checkout", env.lokr(&["checkout", "box.7z"], "")).trim());
    assert_eq!(second, first, "a second checkout reuses the live one");
    assert_eq!(
        fs::read(second.join("report.txt")).expect("read"),
        b"draft two, edited\n"
    );

    let out = ok("checkin", env.lokr(&["checkin", "box.7z"], ""));
    assert!(out.contains(": 1 file written back"), "{out}");
    assert!(!first.exists(), "checkin removes the checkout");

    let dest = env.work().join("out");
    fs::create_dir(&dest).expect("mkdir out");
    ok(
        "get",
        env.lokr(&["get", "-o", &dest.display().to_string(), "box.7z", "report.txt"], ""),
    );
    assert_eq!(fs::read(dest.join("report.txt")).expect("read"), b"draft two, edited\n");
    drop(daemon);
}

/// A browser downloads into a watched folder: a `.part` is written, then renamed. With no key the
/// watcher says it is waiting and how many files; an unlock archives the download.
#[test]
fn journey_3_download_into_a_watched_folder_waits_for_the_key() {
    let env = Env::new();
    let inbox = env.work().join("downloads");
    fs::create_dir_all(&inbox).expect("mkdir inbox");
    let config = env.root().join("config/lokr");
    fs::create_dir_all(&config).expect("mkdir config");
    fs::write(
        config.join("lokr.yml"),
        format!(
            "watch:\n  - path: {}\n    patterns: [\"*.pdf\"]\n    archive: vault.7z\n    debounce: 300ms\n",
            inbox.display()
        ),
    )
    .expect("write config");
    let archive = inbox.join("vault.7z").display().to_string();
    let daemon = env.start_daemon();

    let part = inbox.join("statement.pdf.part");
    let bytes = photo(7, 256 * 1024);
    fs::write(&part, &bytes[..1024]).expect("write part");
    fs::write(&part, &bytes).expect("finish part");
    let download = inbox.join("statement.pdf");
    fs::rename(&part, &download).expect("rename");

    wait_until("status to show the download waiting for the key", || {
        let w = status_watcher(&env);
        w["state"] == "waiting for key" && w["pending"] == 1
    });
    assert_eq!(status_watcher(&env)["fix"], format!("lokr unlock {archive}"));
    assert!(download.exists(), "nothing is archived without the key");

    ok(
        "unlock",
        env.lokr(&["--password-stdin", "unlock", &archive], &new_archive()),
    );
    wait_until("the download archived and its source gone", || {
        !download.exists() && Path::new(&archive).exists() && ls(&env, &archive) == ["statement.pdf"]
    });
    wait_until("the watcher to show watching with nothing pending", || {
        let w = status_watcher(&env);
        w["state"] == "watching" && w["pending"] == 0
    });
    drop(daemon);
}

/// The daemon stops (a reboot, an upgrade): the CLI names the fix instead of a socket error. Once
/// it is back, the keys are gone, so `ls` asks once, and not again.
#[test]
fn journey_4_restart_names_the_fix_and_asks_for_the_password_once() {
    let env = Env::new();
    write(&env.work().join("taxes.pdf"), b"%PDF-1.7 taxes");
    let daemon = env.start_daemon();
    ok(
        "add",
        env.lokr(&["--password-stdin", "add", "box.7z", "taxes.pdf"], &new_archive()),
    );
    assert!(daemon.terminate().success(), "the daemon stops cleanly");

    let err = failed("ls with no daemon", &env.lokr(&["ls", "box.7z"], ""));
    assert!(
        err.contains(&format!(
            "no lokr daemon at {}; run lokr daemon install",
            env.socket().display()
        )),
        "{err}"
    );

    let daemon = env.start_daemon();
    let err = failed(
        "ls after the restart, no password given",
        &env.lokr(&["--password-stdin", "ls", "box.7z"], ""),
    );
    assert!(err.contains("no password for"), "the restart dropped the key: {err}");
    let out = ok(
        "ls with the password",
        env.lokr(&["--password-stdin", "ls", "--format", "json", "box.7z"], &stdin()),
    );
    assert_eq!(names_of(&out), ["taxes.pdf"]);
    assert_eq!(ls(&env, "box.7z"), ["taxes.pdf"], "the second ls does not ask");
    drop(daemon);
}

/// Mistakes: a wrong password, a typo in `rm`, and a `get` onto a file that is already there. Each
/// is a one-line error that names the way out, and none of them changes anything.
#[test]
fn journey_5_mistakes_get_errors_that_name_the_way_out() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let archive = env.make_archive("box.7z", PASSWORD);

    let err = failed(
        "wrong password",
        &env.lokr(&["--password-stdin", "ls", "box.7z"], "Juniper-Flint-4417-typo\n"),
    );
    assert!(err.contains("wrong password"), "{err}");
    let out = ok(
        "right password",
        env.lokr(&["--password-stdin", "ls", "--format", "json", "box.7z"], &stdin()),
    );
    assert_eq!(names_of(&out), ["statement.pdf"]);

    let err = failed("typo", &env.lokr(&["rm", "box.7z", "statment.pdf"], ""));
    assert!(
        err.contains(&format!(
            "statment.pdf matches no entry in {}; did you mean statement.pdf?",
            env.shown(&archive)
        )),
        "{err}"
    );
    assert_eq!(ls(&env, "box.7z"), ["statement.pdf"], "a typo removes nothing");

    let mine = env.work().join("statement.pdf");
    fs::write(&mine, b"my own copy").expect("write mine");
    let err = failed("get onto a file", &env.lokr(&["get", "box.7z", "statement.pdf"], ""));
    assert!(
        err.contains(&format!(
            "{} already exists; lokr get never overwrites",
            env.shown(&mine)
        )),
        "{err}"
    );
    assert_eq!(fs::read(&mine).expect("read mine"), b"my own copy");
    drop(daemon);
}

/// `status` as `format`: stdout text.
fn status_as(env: &Env, format: &str) -> String {
    ok("status", env.lokr(&["status", "--format", format], ""))
}

/// E1: a person reads paths under the home dir as `~/...`, on every line lokr or the daemon
/// writes; a script reads canonical paths from JSON and from checkout's stdout.
#[test]
fn journey_6_paths_under_home_read_with_a_tilde_and_scripts_get_canonical_paths() {
    let env = Env::new();
    let inbox = env.work().join("inbox");
    fs::create_dir_all(&inbox).expect("mkdir inbox");
    let config = env.root().join("config/lokr");
    fs::create_dir_all(&config).expect("mkdir config");
    fs::write(
        config.join("lokr.yml"),
        format!(
            "watch:\n  - path: {}\n    patterns: [\"*.pdf\"]\n    archive: vault.7z\n    debounce: 1h\n",
            inbox.display()
        ),
    )
    .expect("write config");
    write(&env.work().join("report.txt"), b"quarterly\n");
    let daemon = env.start_daemon();
    let archive = env.root().join("box.7z");
    let archive_arg = archive.display().to_string();
    let canonical = archive_arg.as_str();

    let out = ok(
        "add",
        env.lokr(&["--password-stdin", "add", canonical, "report.txt"], &new_archive()),
    );
    assert_eq!(out, "~/box.7z: added 1, replaced 0, unchanged 0\n  report.txt\n");

    // The wire carries the canonical identity, the line shows `~`: a `~` sent to the daemon
    // would be refused as not absolute.
    let fresh = env.root().join("fresh.7z").display().to_string();
    let out = ok(
        "unlock new",
        env.lokr(&["--password-stdin", "unlock", &fresh], &new_archive()),
    );
    assert_eq!(
        out,
        "unlocked ~/fresh.7z (new: the first add creates it with this password)\n"
    );

    let out = env.lokr(&["checkout", canonical], "");
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = text(&out.stdout);
    assert!(
        dir.starts_with(&env.root().join("run/lokr/checkouts").display().to_string()),
        "checkout's stdout is the canonical dir: {dir}"
    );
    let stderr = text(&out.stderr);
    assert!(stderr.contains(" of ~/box.7z expires "), "{stderr}");
    assert!(stderr.contains("`lokr checkin ~/box.7z`"), "{stderr}");

    let yaml = status_as(&env, "yaml");
    assert!(yaml.contains("- ~/box.7z\n"), "{yaml}");
    assert!(yaml.contains("- ~/fresh.7z\n"), "{yaml}");
    assert!(yaml.contains("archive: ~/box.7z\n"), "{yaml}");
    assert!(yaml.contains("path: ~/work/inbox\n"), "{yaml}");
    assert!(yaml.contains("archive: ~/work/inbox/vault.7z\n"), "{yaml}");
    assert!(yaml.contains("fix: lokr unlock ~/work/inbox/vault.7z\n"), "{yaml}");
    assert!(!yaml.contains(&env.root().display().to_string()), "{yaml}");

    let json: serde_json::Value = serde_json::from_str(&status_as(&env, "json")).expect("status json");
    let unlocked: Vec<&str> = json["unlocked"]
        .as_array()
        .expect("unlocked")
        .iter()
        .map(|p| p.as_str().expect("path"))
        .collect();
    assert!(
        unlocked.contains(&canonical) && unlocked.contains(&fresh.as_str()),
        "{json}"
    );
    assert!(unlocked.iter().all(|p| !p.contains('~')), "{json}");
    assert_eq!(json["checkouts"][0]["archive"], canonical);
    let watcher = &json["watchers"][0];
    assert_eq!(watcher["path"], inbox.display().to_string());
    assert_eq!(watcher["archive"], inbox.join("vault.7z").display().to_string());
    assert_eq!(
        watcher["fix"],
        format!("lokr unlock {}", inbox.join("vault.7z").display())
    );

    ok("checkin", env.lokr(&["checkin", canonical], ""));

    // A message the daemon builds names the archive the same way.
    let missing = env.root().join("nope.7z").display().to_string();
    let err = failed("ls of a missing archive", &env.lokr(&["ls", &missing], ""));
    assert_eq!(err, "Error: no archive at ~/nope.7z\n");

    // A sibling that only starts with the home dir's text is not under it.
    let sibling_home = env.root().join("wor").display().to_string();
    write(&env.work().join("memo.txt"), b"memo\n");
    let out = ok(
        "add beside a sibling home",
        env.lokr_env(
            &["--password-stdin", "add", "side.7z", "memo.txt"],
            &new_archive(),
            &[("HOME", sibling_home.as_str())],
        ),
    );
    assert_eq!(
        out,
        format!(
            "{}: added 1, replaced 0, unchanged 0\n  memo.txt\n",
            env.work().join("side.7z").display()
        )
    );
    drop(daemon);
}

/// Reorganize an archive: move a folder into a new year folder, rename one photo, and get it back
/// out byte for byte under its new name. The old names are gone from `ls`.
#[test]
fn journey_7_reorganize_with_mv() {
    let env = Env::new();
    let trip = env.root().join("pictures/trip");
    let first = photo(7, 32 * 1024);
    write(&trip.join("IMG_0001.jpg"), &first);
    write(&trip.join("IMG_0002.jpg"), &photo(8, 16 * 1024));
    let daemon = env.start_daemon();
    let trip_arg = trip.display().to_string();
    ok(
        "add folder",
        env.lokr(&["--password-stdin", "add", "box.7z", &trip_arg], &new_archive()),
    );

    let out = ok("mv into a year", env.lokr(&["mv", "box.7z", "trip", "2024/"], ""));
    assert!(out.starts_with("~/work/box.7z: moved 3\n"), "{out}");
    assert!(out.contains("  trip/IMG_0001.jpg -> 2024/trip/IMG_0001.jpg\n"), "{out}");
    let out = ok(
        "mv rename",
        env.lokr(&["mv", "box.7z", "2024/trip/IMG_0001.jpg", "2024/trip/beach.jpg"], ""),
    );
    assert_eq!(
        out,
        "~/work/box.7z: moved 1\n  2024/trip/IMG_0001.jpg -> 2024/trip/beach.jpg\n"
    );
    assert_eq!(
        ls(&env, "box.7z"),
        ["2024", "2024/trip", "2024/trip/IMG_0002.jpg", "2024/trip/beach.jpg"]
    );

    let err = failed(
        "mv onto a taken name",
        &env.lokr(&["mv", "box.7z", "2024/trip/beach.jpg", "2024/trip/IMG_0002.jpg"], ""),
    );
    assert_eq!(
        err,
        "Error: 2024/trip/IMG_0002.jpg already exists in ~/work/box.7z; nothing was moved\n"
    );

    let dest = env.work().join("out");
    fs::create_dir(&dest).expect("mkdir out");
    let dest_arg = dest.display().to_string();
    ok(
        "get renamed",
        env.lokr(&["get", "-o", &dest_arg, "box.7z", "2024/trip/beach.jpg"], ""),
    );
    assert_eq!(fs::read(dest.join("beach.jpg")).expect("read beach.jpg"), first);
    drop(daemon);
}

/// Rotate a password after it may have leaked: after a restart nothing is cached, so `passwd`
/// asks for the current password, then the new one twice. Afterwards only the new password opens
/// the archive, and the photo comes back out byte for byte.
#[test]
fn journey_8_change_the_password() {
    const NEW: &str = "Thistle-Harbor-2093-rotated";
    let env = Env::new();
    let first = photo(9, 24 * 1024);
    write(&env.work().join("passport.jpg"), &first);
    let daemon = env.start_daemon();
    ok(
        "add",
        env.lokr(&["--password-stdin", "add", "box.7z", "passport.jpg"], &new_archive()),
    );
    assert!(daemon.terminate().success(), "the daemon stops cleanly");

    let daemon = env.start_daemon();
    let out = ok(
        "passwd on a cold cache",
        env.lokr(
            &["--password-stdin", "passwd", "box.7z"],
            &format!("{PASSWORD}\n{NEW}\n{NEW}\n"),
        ),
    );
    assert_eq!(out, "changed the password of ~/work/box.7z\n");
    assert_eq!(ls(&env, "box.7z"), ["passport.jpg"], "the new key is cached");
    ok("lock", env.lokr(&["lock", "box.7z"], ""));

    let err = failed(
        "ls with the old password",
        &env.lokr(&["--password-stdin", "ls", "box.7z"], &stdin()),
    );
    assert_eq!(err, "Error: wrong password for ~/work/box.7z\n");
    ok(
        "unlock with the new password",
        env.lokr(&["--password-stdin", "unlock", "box.7z"], &format!("{NEW}\n")),
    );
    let dest = env.work().join("out");
    fs::create_dir(&dest).expect("mkdir out");
    let dest_arg = dest.display().to_string();
    ok("get", env.lokr(&["get", "-o", &dest_arg, "box.7z", "passport.jpg"], ""));
    assert_eq!(fs::read(dest.join("passport.jpg")).expect("read passport.jpg"), first);
    drop(daemon);
}

/// Clean up a folder through a checkout: delete the old logs in it, check in, and the archive
/// keeps them and says how to remove them; check out again, delete them, and `checkin --prune`
/// removes them while the edit lands in the same write.
#[test]
fn journey_9_clean_up_through_a_checkout_with_prune() {
    let env = Env::new();
    write(&env.work().join("notes.txt"), b"keep me\n");
    write(&env.work().join("logs/old-1.log"), b"stale one\n");
    write(&env.work().join("logs/old-2.log"), b"stale two\n");
    let daemon = env.start_daemon();
    ok(
        "add",
        env.lokr(
            &["--password-stdin", "add", "box.7z", "notes.txt", "logs"],
            &new_archive(),
        ),
    );
    assert_eq!(
        ls(&env, "box.7z"),
        ["logs", "logs/old-1.log", "logs/old-2.log", "notes.txt"]
    );

    let dir = PathBuf::from(ok("checkout", env.lokr(&["checkout", "box.7z"], "")).trim());
    fs::remove_dir_all(dir.join("logs")).expect("delete logs");
    let out = ok("plain checkin", env.lokr(&["checkin", "box.7z"], ""));
    assert!(
        out.ends_with("1 deleted in the checkout are still in the archive:\n  logs\nlokr rm ~/work/box.7z logs\n"),
        "{out}"
    );
    assert_eq!(
        ls(&env, "box.7z"),
        ["logs", "logs/old-1.log", "logs/old-2.log", "notes.txt"],
        "a plain checkin never shrinks the archive"
    );

    let dir = PathBuf::from(ok("checkout again", env.lokr(&["checkout", "box.7z"], "")).trim());
    fs::remove_dir_all(dir.join("logs")).expect("delete logs");
    fs::write(dir.join("notes.txt"), b"keep me, edited\n").expect("edit");
    let out = ok("checkin --prune", env.lokr(&["checkin", "--prune", "box.7z"], ""));
    assert!(
        out.ends_with(": 1 file written back\n~/work/box.7z: pruned 3\n  logs\n"),
        "{out}"
    );
    assert_eq!(ls(&env, "box.7z"), ["notes.txt"]);
    let dest = env.work().join("out");
    fs::create_dir(&dest).expect("mkdir out");
    let dest_arg = dest.display().to_string();
    ok("get", env.lokr(&["get", "-o", &dest_arg, "box.7z", "notes.txt"], ""));
    assert_eq!(
        fs::read(dest.join("notes.txt")).expect("read notes.txt"),
        b"keep me, edited\n"
    );
    drop(daemon);
}
