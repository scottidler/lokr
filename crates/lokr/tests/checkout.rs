//! Phase 5 end to end: `lokr checkout`, `lokr checkin` and expiry against a real `lokr-daemon`.
//! Expiry is driven by the daemon's test clock (`LOKR_TEST_CLOCK`, compiled in only through this
//! package's `test-seams` dev-dependency): a test moves time forward by writing an offset in
//! seconds, and the scheduler notices within its tick. Every daemon is reaped on drop.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use common::{Daemon, Env, contains, text};
use lokr_core::collision::{SuffixForm, conflict_name};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};

const PASSWORD: &str = "Quarry-Ember-7183-checkout";
const CLOCK_ENV: &str = "LOKR_TEST_CLOCK";
const SEAM_HOOK_ENV: &str = "LOKR_TEST_SEAM_HOOK";
const WAIT: Duration = Duration::from_secs(20);
/// Past any default or `--for` duration the tests use.
const LATER: u64 = 3 * 3600;

fn stdin() -> String {
    format!("{PASSWORD}\n")
}

fn key() -> ArchiveKey {
    ArchiveKey::new(PASSWORD).expect("key")
}

fn sha(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::of(bytes)
}

fn clock_file(env: &Env) -> PathBuf {
    env.root().join("clock")
}

/// Move the daemon's clock to `secs` past the real time.
fn set_clock(env: &Env, secs: u64) {
    fs::write(clock_file(env), format!("{secs}\n")).expect("write clock");
}

fn start(env: &Env) -> Daemon {
    let clock = clock_file(env);
    env.start_daemon_with(&[(CLOCK_ENV, clock.as_os_str())])
}

/// `box.7z` in the work dir holding `a.txt`, `dir/b.txt`, an empty file and an empty dir.
fn make_box(env: &Env) -> PathBuf {
    let archive = env.work().join("box.7z");
    let file = |name: &str, bytes: &[u8]| NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    };
    let entries = vec![
        file("a.txt", b"alpha"),
        file("dir/b.txt", b"bravo"),
        file("dir/empty.dat", b""),
        NewEntry::Dir { name: "hollow".into() },
    ];
    engine::add(
        &archive,
        &key(),
        entries,
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("make box");
    archive
}

/// Every file entry of `archive` with the SHA-256 of its content.
fn archived(archive: &Path) -> BTreeMap<String, Sha256Digest> {
    let mut open = engine::open(archive, &key()).expect("open archive");
    let names = open.entries().into_iter().map(|e| e.name).collect();
    open.hash_entries(&names).expect("hash entries").digests
}

fn expected(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Sha256Digest> {
    pairs.iter().map(|(n, b)| (n.to_string(), sha(b))).collect()
}

/// `lokr checkout`; returns the checkout dir, which is also `<checkouts>/<id>`.
fn checkout(env: &Env, args: &[&str]) -> PathBuf {
    let mut all = vec!["--password-stdin", "checkout"];
    all.extend_from_slice(args);
    let out = env.lokr(&all, &stdin());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    assert!(dir.is_dir(), "{} is not a dir", dir.display());
    dir
}

fn id_of(dir: &Path) -> String {
    dir.file_name().expect("id").to_string_lossy().into_owned()
}

fn manifest_of(dir: &Path) -> PathBuf {
    dir.with_extension("json")
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The daemon speaks UTC; the CLI shows local time with a zone abbreviation. `PST8` is the POSIX
/// spelling of a zone that is always `PST`, so the expected abbreviation does not move with the
/// season. The archive is typed with a `..` and shown without it.
#[test]
fn checkout_prints_local_time_and_a_clean_path() {
    let env = Env::new();
    let archive = make_box(&env);
    fs::create_dir(env.work().join("sub")).expect("mkdir sub");
    let daemon = start(&env);

    let out = env.lokr_env(
        &["--password-stdin", "checkout", "sub/../box.7z", "--for", "10m"],
        &stdin(),
        &[("TZ", "PST8")],
    );
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let stderr = text(&out.stderr);
    let line = stderr.lines().find(|l| l.contains(" expires ")).expect("expiry line");
    assert!(!line.contains(".."), "{line}");
    let (head, expiry) = line.split_once(" expires ").expect("split");
    assert!(head.ends_with(&format!("of {}", env.shown(&archive))), "{line}");
    let shape: Vec<char> = expiry.chars().collect();
    // 2026-11-28 17:07 PST
    assert_eq!(shape.len(), 20, "{expiry}");
    for (at, want) in [(4, '-'), (7, '-'), (10, ' '), (13, ':'), (16, ' ')] {
        assert_eq!(shape[at], want, "{expiry}");
    }
    assert!(expiry.ends_with(" PST"), "{expiry}");

    let status = env.lokr_env(&["status"], "", &[("TZ", "PST8")]);
    assert!(
        text(&status.stdout).contains(&format!("\"expires\":\"{expiry}\"")),
        "{}",
        text(&status.stdout)
    );
    drop(daemon);
}

fn daemon_log(env: &Env) -> Vec<u8> {
    fs::read(env.root().join("data/lokr/logs/lokr-daemon.log")).unwrap_or_default()
}

fn status(env: &Env) -> String {
    let out = env.lokr(&["status"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    text(&out.stdout)
}

#[test]
fn checkout_extracts_to_runtime_dir_and_prints_the_durability_boundary() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);

    let out = env.lokr(&["--password-stdin", "checkout", "box.7z", "--for", "10m"], &stdin());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    let id = id_of(&dir);
    assert_eq!(dir.parent(), Some(env.root().join("run/lokr/checkouts").as_path()));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "edits are saved only by `lokr checkin {}` or at expiry; until then they live on tmpfs and are lost on reboot, crash or power loss",
            env.shown(&archive)
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("checkout {id} of {} expires ", env.shown(&archive))),
        "{stderr}"
    );

    assert_eq!(fs::read(dir.join("a.txt")).expect("a.txt"), b"alpha");
    assert_eq!(fs::read(dir.join("dir/b.txt")).expect("b.txt"), b"bravo");
    assert_eq!(fs::read(dir.join("dir/empty.dat")).expect("empty"), b"");
    assert!(dir.join("hollow").is_dir());
    assert_eq!(fs::metadata(&dir).expect("dir").permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(dir.join("a.txt")).expect("a").permissions().mode() & 0o777,
        0o600
    );
    let manifest = fs::read_to_string(manifest_of(&dir)).expect("manifest");
    assert!(manifest.contains(&format!("\"id\": \"{id}\"")), "{manifest}");
    assert!(
        manifest.contains(&format!("\"a.txt\": \"{}\"", sha(b"alpha"))),
        "{manifest}"
    );
    assert!(manifest.contains("\"expires-at\""), "{manifest}");
    drop(daemon);
}

#[test]
fn expiry_unlinks_unchanged() {
    let env = Env::new();
    let archive = make_box(&env);
    let before = fs::read(&archive).expect("archive");
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);

    set_clock(&env, LATER);
    wait_until("the checkout to expire", || {
        !dir.exists() && !manifest_of(&dir).exists()
    });

    assert_eq!(fs::read(&archive).expect("archive"), before, "nothing to write back");
    assert!(status(&env).contains("\"checkouts\":[]"));
    drop(daemon);
}

#[test]
fn expiry_writes_back_edited_and_new() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);

    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");
    fs::write(dir.join("new.txt"), b"brand new").expect("new");
    fs::create_dir(dir.join("fresh")).expect("mkdir");
    fs::write(dir.join("fresh/deep.txt"), b"deep new").expect("new deep");
    fs::remove_file(dir.join("dir/b.txt")).expect("delete");

    set_clock(&env, LATER);
    wait_until("the checkout to expire", || {
        !dir.exists() && !manifest_of(&dir).exists()
    });

    assert_eq!(
        archived(&archive),
        expected(&[
            ("a.txt", b"alpha edited"),
            ("dir/b.txt", b"bravo"),
            ("dir/empty.dat", b""),
            ("fresh/deep.txt", b"deep new"),
            ("new.txt", b"brand new"),
        ]),
        "edits and new files written back; the deleted file stays in the archive"
    );
    drop(daemon);
}

#[test]
fn expiry_without_key_keeps_edits() {
    let env = Env::new();
    let archive = make_box(&env);
    let first = start(&env);
    let dir = checkout(&env, &["box.7z"]);
    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");
    fs::write(dir.join("new.txt"), b"brand new").expect("new");
    // Killed, not stopped: no shutdown save, and the next daemon holds no key.
    drop(first);
    let before = fs::read(&archive).expect("archive");

    set_clock(&env, LATER);
    let second = start(&env);
    wait_until("the unchanged files to go", || !dir.join("dir/b.txt").exists());

    assert_eq!(fs::read(dir.join("a.txt")).expect("edit kept"), b"alpha edited");
    assert_eq!(fs::read(dir.join("new.txt")).expect("new kept"), b"brand new");
    assert!(!dir.join("dir/empty.dat").exists(), "unchanged empty file unlinked");
    assert!(manifest_of(&dir).exists(), "manifest kept for the retry");
    assert_eq!(
        fs::read(&archive).expect("archive"),
        before,
        "nothing written without a key"
    );
    wait_until("the error in the log", || {
        contains(
            &daemon_log(&env),
            format!("checkout {}: no key for", id_of(&dir)).as_bytes(),
        )
    });
    assert!(status(&env).contains("\"unsaved-edits\":true"));

    let out = env.lokr(&["--password-stdin", "unlock", "box.7z"], &stdin());
    assert!(out.status.success(), "unlock: {}", text(&out.stderr));
    wait_until("the retry after unlock", || {
        !dir.exists() && !manifest_of(&dir).exists()
    });
    assert_eq!(
        archived(&archive),
        expected(&[
            ("a.txt", b"alpha edited"),
            ("dir/b.txt", b"bravo"),
            ("dir/empty.dat", b""),
            ("new.txt", b"brand new"),
        ])
    );
    drop(second);
}

#[test]
fn sigterm_writes_back_and_keeps_checkout() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);
    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");
    fs::write(dir.join("new.txt"), b"brand new").expect("new");

    let exit = daemon.terminate();
    assert!(exit.success(), "daemon exit {exit}");

    assert_eq!(
        archived(&archive),
        expected(&[
            ("a.txt", b"alpha edited"),
            ("dir/b.txt", b"bravo"),
            ("dir/empty.dat", b""),
            ("new.txt", b"brand new"),
        ])
    );
    assert_eq!(fs::read(dir.join("a.txt")).expect("kept"), b"alpha edited");
    assert_eq!(fs::read(dir.join("dir/b.txt")).expect("kept"), b"bravo");
    let manifest = fs::read_to_string(manifest_of(&dir)).expect("manifest kept");
    assert!(
        manifest.contains(&format!("\"a.txt\": \"{}\"", sha(b"alpha edited"))),
        "the manifest records what was saved: {manifest}"
    );

    // A restarted daemon picks the checkout up, with nothing left unsaved.
    let again = start(&env);
    let report = status(&env);
    assert!(report.contains(&id_of(&dir)), "{report}");
    assert!(!report.contains("\"unsaved-edits\":true"), "{report}");
    drop(again);
}

#[test]
fn concurrent_change_keeps_both() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);

    // Another writer replaces a.txt in the archive while it is checked out.
    fs::write(env.work().join("a.txt"), b"theirs").expect("theirs");
    let out = env.lokr(&["--password-stdin", "add", "--replace", "box.7z", "a.txt"], &stdin());
    assert!(out.status.success(), "add: {}", text(&out.stderr));
    // And a.txt is edited in the checkout.
    fs::write(dir.join("a.txt"), b"mine").expect("mine");

    let id = id_of(&dir);
    let out = env.lokr(&["--password-stdin", "checkin", &id], &stdin());
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    let saved_as = conflict_name("a.txt", &sha(b"mine"), SuffixForm::Short);
    assert_eq!(
        text(&out.stdout),
        format!(
            "checked in {id}: 1 file written back\n  a.txt changed in the archive since checkout; your version is saved as {saved_as}\n"
        )
    );

    let entries = archived(&archive);
    assert_eq!(entries["a.txt"], sha(b"theirs"), "the other writer's change survives");
    assert_eq!(entries[&saved_as], sha(b"mine"), "the checked-out edit is kept too");
    assert!(!dir.exists() && !manifest_of(&dir).exists());
    drop(daemon);
}

#[test]
fn status_lists_unsaved_edits() {
    let env = Env::new();
    make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);
    let id = id_of(&dir);

    let clean = status(&env);
    assert!(clean.contains(&id), "{clean}");
    assert!(clean.contains("\"unsaved-edits\":false"), "{clean}");

    fs::write(dir.join("dir/b.txt"), b"bravo edited").expect("edit");
    let edited = status(&env);
    assert!(edited.contains(&id), "{edited}");
    assert!(edited.contains("\"unsaved-edits\":true"), "{edited}");

    let out = env.lokr(&["--password-stdin", "checkin", &id], &stdin());
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    assert!(status(&env).contains("\"checkouts\":[]"));
    drop(daemon);
}

#[test]
fn failed_extract_removes_partial_dir() {
    let env = Env::new();
    make_box(&env);
    let script = env.root().join("seam.sh");
    // The second file written fails, as a full tmpfs would.
    let count = env.root().join("count");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n[ \"$1\" = extract-entry ] || exit 0\necho x >> '{}'\n[ $(wc -l < '{}') -lt 2 ]\n",
            count.display(),
            count.display()
        ),
    )
    .expect("seam");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
    let clock = clock_file(&env);
    let daemon = env.start_daemon_with(&[(CLOCK_ENV, clock.as_os_str()), (SEAM_HOOK_ENV, script.as_os_str())]);

    let out = env.lokr(&["--password-stdin", "checkout", "box.7z"], &stdin());
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("nothing was left behind"), "{stderr}");
    assert!(stderr.contains("seam extract-entry exited"), "{stderr}");
    let checkouts = env.root().join("run/lokr/checkouts");
    let left: Vec<_> = fs::read_dir(&checkouts).expect("checkouts").collect();
    assert!(left.is_empty(), "a half checkout was left: {left:?}");
    assert!(status(&env).contains("\"checkouts\":[]"));
    drop(daemon);
}

/// `--for` overrides the configured default, and a second checkout of the archive reuses the
/// first and extends its expiry to the later of the two (it was: a shorter second checkout got
/// its own dir with the shorter deadline).
#[test]
fn for_overrides_the_default_and_a_reuse_extends_to_the_later_deadline() {
    let env = Env::new();
    make_box(&env);
    let config = env.root().join("config/lokr");
    fs::create_dir_all(&config).expect("mkdir");
    fs::write(config.join("lokr.yml"), "checkout:\n  default-duration: 2h\n").expect("config");
    let daemon = start(&env);

    let expires = |dir: &Path| -> Duration {
        let manifest = fs::read_to_string(manifest_of(dir)).expect("manifest");
        let at = manifest
            .split("\"expires-at\": \"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("expires-at");
        let at = humantime::parse_rfc3339(at).expect("rfc3339");
        at.duration_since(SystemTime::now()).expect("in the future")
    };
    let dir = checkout(&env, &["box.7z", "--for", "5m"]);
    let short = expires(&dir);
    // The deadline is rounded up to whole seconds: never earlier than asked, at most 1s later.
    assert!(
        short > Duration::from_secs(200) && short <= Duration::from_secs(301),
        "{short:?}"
    );
    assert_eq!(checkout(&env, &["box.7z"]), dir, "the second checkout reuses the first");
    let default = expires(&dir);
    assert!(
        default > Duration::from_secs(7100) && default <= Duration::from_secs(7201),
        "extended to the 2h default: {default:?}"
    );
    assert_eq!(checkout(&env, &["box.7z", "--for", "5m"]), dir);
    let kept = expires(&dir);
    assert!(
        kept > Duration::from_secs(7000),
        "a shorter --for never shortens it: {kept:?}"
    );

    let out = env.lokr(&["--password-stdin", "checkout", "box.7z", "--for", "0s"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("longer than zero"), "{}", text(&out.stderr));
    drop(daemon);
}

/// G5: a second `lokr checkout` of an archive prints the same dir and id, the edit made in it
/// intact, and makes no second plaintext copy.
#[test]
fn second_checkout_returns_the_same_dir() {
    let env = Env::new();
    make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);
    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");

    let out = env.lokr(&["--password-stdin", "checkout", "box.7z"], &stdin());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    assert_eq!(PathBuf::from(text(&out.stdout).trim()), dir);
    assert!(
        text(&out.stderr).contains(&format!("checkout {} of ", id_of(&dir))),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(fs::read(dir.join("a.txt")).expect("a.txt"), b"alpha edited");
    let checkouts: Vec<_> = fs::read_dir(env.root().join("run/lokr/checkouts"))
        .expect("checkouts")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(checkouts.len(), 2, "one dir and its manifest: {checkouts:?}");
    drop(daemon);
}

/// Implementation audit round 1, M2 (probe P-1): after the checkout dir is moved away, a second
/// checkout makes a fresh dir that exists, instead of printing the missing one.
#[test]
fn a_checkout_whose_dir_was_moved_away_is_not_reused() {
    let env = Env::new();
    make_box(&env);
    let daemon = start(&env);
    let dir = checkout(&env, &["--for", "1h", "box.7z"]);
    let saved = dir.with_file_name(format!("{}.saved", id_of(&dir)));
    fs::rename(&dir, &saved).expect("move the checkout dir away");

    let again = checkout(&env, &["--for", "1m", "box.7z"]);
    assert_ne!(again, dir, "the moved-away checkout was handed out");
    assert!(again.is_dir(), "{} does not exist", again.display());
    assert_eq!(fs::read(again.join("a.txt")).expect("a.txt"), b"alpha");
    drop(daemon);
}

/// Implementation audit round 1 follow-up: a checkout whose dir was moved away does not make
/// `checkin <archive>` ambiguous; it checks in the fresh checkout beside it.
#[test]
fn checkin_by_archive_ignores_a_checkout_whose_dir_was_moved_away() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let gone = checkout(&env, &["--for", "1h", "box.7z"]);
    fs::rename(&gone, gone.with_file_name(format!("{}.saved", id_of(&gone)))).expect("move away");
    let fresh = checkout(&env, &["--for", "1h", "box.7z"]);
    assert_ne!(fresh, gone);
    fs::write(fresh.join("a.txt"), b"alpha edited").expect("edit");

    let out = env.lokr(&["--password-stdin", "checkin", "box.7z"], &stdin());
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("checked in {}: 1 file written back\n", id_of(&fresh))
    );
    assert!(!fresh.exists() && !manifest_of(&fresh).exists());
    assert_eq!(archived(&archive)["a.txt"], sha(b"alpha edited"));
    drop(daemon);
}

/// G5: `lokr checkin <archive>` checks in the archive's one checkout, from any spelling of its
/// path.
#[test]
fn checkin_by_archive_path() {
    let env = Env::new();
    let archive = make_box(&env);
    fs::create_dir(env.work().join("sub")).expect("mkdir sub");
    let daemon = start(&env);
    let dir = checkout(&env, &["box.7z"]);
    fs::write(dir.join("a.txt"), b"alpha edited").expect("edit");

    let out = env.lokr(&["--password-stdin", "checkin", "sub/../box.7z"], &stdin());
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("checked in {}: 1 file written back\n", id_of(&dir))
    );
    assert!(!dir.exists() && !manifest_of(&dir).exists());
    assert_eq!(archived(&archive)["a.txt"], sha(b"alpha edited"));
    drop(daemon);
}

/// G5: an archive with no checkout is a named error that says how to make one; an argument that
/// names no file is still taken as an id.
#[test]
fn checkin_by_archive_with_no_checkout_is_a_named_error() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = start(&env);
    let out = env.lokr(&["checkin", "box.7z"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        format!(
            "Error: {} has no checkout; run lokr checkout {} to make one\n",
            env.shown(&archive),
            env.shown(&archive)
        )
    );
    let out = env.lokr(&["checkin", "nothere.7z"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("no archive at"), "{}", text(&out.stderr));
    drop(daemon);
}

#[test]
fn checkin_of_an_unknown_or_malformed_id_is_an_error() {
    let env = Env::new();
    let daemon = start(&env);
    let out = env.lokr(&["checkin", "0123abcd"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no checkout 0123abcd"),
        "{}",
        text(&out.stderr)
    );
    let out = env.lokr(&["checkin", "../../etc"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("no archive at"), "{}", text(&out.stderr));
    drop(daemon);
}

#[test]
fn checkin_without_edits_needs_no_password() {
    let env = Env::new();
    let archive = make_box(&env);
    let before = fs::read(&archive).expect("archive");
    let first = start(&env);
    let dir = checkout(&env, &["box.7z"]);
    drop(first);
    // A fresh daemon holds no key; an unedited checkout is checked in without one.
    let second = start(&env);
    let out = env.lokr(&["checkin", &id_of(&dir)], "");
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    assert!(!dir.exists());
    assert_eq!(fs::read(&archive).expect("archive"), before);
    drop(second);
}

/// C7: a `--for` humantime cannot parse is refused by the CLI, naming the accepted form, before
/// anything reaches the daemon.
#[test]
fn a_bad_for_names_the_accepted_form() {
    let env = Env::new();
    let out = env.lokr(&["checkout", "box.7z", "--for", "banana"], "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("bad duration \"banana\": use a number and a unit, like 30m, 2h or 1h 30m\n"),
        "{stderr}"
    );
    assert!(!stderr.contains("Location:"), "{stderr}");
    assert!(!stderr.contains("expected number"), "humantime text leaked: {stderr}");
}

/// C6: `--password-stdin` belongs before the subcommand; after it, clap refuses with a usage
/// error (exit 2) instead of accepting a flag the subcommand's help never listed.
#[test]
fn password_stdin_after_the_subcommand_is_a_usage_error() {
    let env = Env::new();
    let out = env.lokr(&["add", "--password-stdin", "box.7z", "x.txt"], "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("unexpected argument '--password-stdin'"), "{stderr}");
}
