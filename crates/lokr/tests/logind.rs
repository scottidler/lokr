//! Key custody hardening G2 end to end: a real `lokr-daemon` against this env's fake logind
//! (`common/logind.rs`). Sleep and a screen lock of the user's own session drop every key; another
//! uid's does not; a lost logind saves, drops keys and exits 1; no logind at startup is fatal;
//! a unicast signal spoofed by another client on the bus does nothing.
//! Checkout write-backs, expiries and unlocks are held with the `LOKR_TEST_SEAM_HOOK` script, and
//! expiry is driven by the `LOKR_TEST_CLOCK` clock (both compiled in through this package's
//! `test-seams` dev-dependency). Every daemon is reaped on drop.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use common::logind::{OTHER_SESSION, OWN_SESSION};
use common::{Daemon, Env, STARTUP, text, wait_exit};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};

const PASSWORD: &str = "Osprey-Garnet-5521-logind";
const OTHER: &str = "Marten-Basalt-8064-logind";
const SEAM_HOOK_ENV: &str = "LOKR_TEST_SEAM_HOOK";
const CLOCK_ENV: &str = "LOKR_TEST_CLOCK";
/// Seconds the test clock moves past a default-duration checkout's expiry.
const PAST_EXPIRY: u64 = 3 * 3600;
const WAIT: Duration = Duration::from_secs(20);

fn stdin(password: &str) -> String {
    format!("{password}\n")
}

fn log(env: &Env) -> String {
    fs::read_to_string(env.root().join("data/lokr/logs/lokr-daemon.log")).unwrap_or_default()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn unlock(env: &Env, archive: &str, password: &str) {
    let out = env.lokr(&["--password-stdin", "unlock", archive], &stdin(password));
    assert!(out.status.success(), "unlock {archive}: {}", text(&out.stderr));
}

fn status_json(env: &Env) -> serde_json::Value {
    let out = env.lokr(&["status", "--format", "json"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("status json")
}

fn unlocked(env: &Env) -> Vec<String> {
    status_json(env)["unlocked"]
        .as_array()
        .expect("unlocked")
        .iter()
        .map(|p| p.as_str().expect("path").to_string())
        .collect()
}

fn wait_for_no_keys(env: &Env) {
    wait_until("every key dropped", || unlocked(env).is_empty());
}

/// A daemon started, its inhibitor taken, with `a.7z` unlocked. Returns `a.7z`'s path.
fn keyed(env: &Env, daemon_envs: &[(&str, &std::ffi::OsStr)]) -> (Daemon, String) {
    let archive = env.make_archive("a.7z", PASSWORD);
    let daemon = env.start_daemon_with(daemon_envs);
    assert!(
        env.logind().wait_sleep_delays_held(1, WAIT),
        "the daemon took no sleep delay inhibitor"
    );
    unlock(env, "a.7z", PASSWORD);
    let archive = archive.display().to_string();
    assert_eq!(unlocked(env), std::slice::from_ref(&archive));
    (daemon, archive)
}

fn key() -> ArchiveKey {
    ArchiveKey::new(PASSWORD).expect("key")
}

/// `box.7z` in the work dir holding `a.txt`.
fn make_box(env: &Env) -> PathBuf {
    make_box_named(env, "box.7z")
}

/// `name` in the work dir holding `a.txt`.
fn make_box_named(env: &Env, name: &str) -> PathBuf {
    let archive = env.work().join(name);
    let entry = NewEntry::File {
        name: "a.txt".to_string(),
        source: EntrySource::Bytes(b"alpha".to_vec()),
    };
    engine::add(
        &archive,
        &key(),
        vec![entry],
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("make box");
    archive
}

fn archived(archive: &Path) -> BTreeMap<String, Sha256Digest> {
    let mut open = engine::open(archive, &key()).expect("open archive");
    let names = open.entries().into_iter().map(|e| e.name).collect();
    open.hash_entries(&names).expect("hash entries").digests
}

/// `lokr checkout box.7z`; returns the checkout dir.
fn checkout(env: &Env) -> PathBuf {
    checkout_of(env, "box.7z")
}

/// `lokr checkout <archive>`; returns the checkout dir.
fn checkout_of(env: &Env, archive: &str) -> PathBuf {
    let out = env.lokr(&["--password-stdin", "checkout", archive], &stdin(PASSWORD));
    assert!(out.status.success(), "checkout {archive}: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    assert!(dir.is_dir(), "{} is not a dir", dir.display());
    dir
}

/// A seam script that, at `point` for a path ending in `suffix`, touches `<root>/paused` and
/// waits for `<root>/resume`. Returns the script and the two marker paths.
fn pausing_seam(env: &Env, point: &str, suffix: &str) -> (PathBuf, PathBuf, PathBuf) {
    let (paused, resume) = (env.root().join("paused"), env.root().join("resume"));
    let script = env.root().join("seam.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1:$2\" in\n  {point}:*{suffix})\n    : > '{}'\n    while [ ! -e '{}' ]; do sleep 0.05; done\n    ;;\nesac\nexit 0\n",
            paused.display(),
            resume.display()
        ),
    )
    .expect("write seam");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod seam");
    (script, paused, resume)
}

fn spawn_lokr(env: &Env, args: &[&str], input: &str) -> Child {
    let mut child = env
        .command(env!("CARGO_BIN_EXE_lokr"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lokr");
    use std::io::Write;
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child
}

fn wait_daemon_exit(daemon: &mut Daemon) -> ExitStatus {
    let deadline = Instant::now() + STARTUP;
    loop {
        if let Some(status) = daemon.try_wait() {
            return status;
        }
        assert!(Instant::now() < deadline, "lokr-daemon did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Sleep drops every key and releases the inhibitor before the delay max; wake thaws the store
/// and takes a new inhibitor, and an unlock caches again.
#[test]
fn sleep_drops_keys_and_releases_then_retakes_the_inhibitor() {
    let env = Env::new();
    let (daemon, archive) = keyed(&env, &[]);

    assert!(
        env.logind().sleep_and_wake().expect("sleep and wake"),
        "the inhibitor was still held at the delay max"
    );
    assert!(
        env.logind().wait_sleep_delays_held(1, WAIT),
        "no inhibitor taken after wake"
    );
    let taken = env.logind().inhibitors();
    assert_eq!(taken.len(), 2, "{taken:?}");
    assert!(!taken[0].held && taken[1].held, "{taken:?}");
    assert_eq!(
        (taken[1].what.as_str(), taken[1].who.as_str(), taken[1].mode.as_str()),
        ("sleep", "lokr", "delay")
    );
    assert!(unlocked(&env).is_empty(), "a key crossed the sleep");
    assert!(log(&env).contains("keystore: frozen, 1 keys dropped"), "{}", log(&env));

    unlock(&env, "a.7z", PASSWORD);
    assert_eq!(unlocked(&env), [archive], "the store thawed at wake");
    assert!(daemon.terminate().success());
}

/// GNOME's screen lock: `LockedHint` true on the user's own session drops every key; the daemon
/// keeps running.
#[test]
fn own_session_locked_hint_drops_keys() {
    let env = Env::new();
    let (mut daemon, _) = keyed(&env, &[]);
    env.logind().screen_lock(OWN_SESSION).expect("screen lock");
    wait_for_no_keys(&env);
    assert!(daemon.try_wait().is_none(), "the daemon exited on a screen lock");
    assert!(daemon.terminate().success());
}

/// `Session.Lock` alone (no `LockedHint`) on the user's own session drops every key.
#[test]
fn own_session_lock_signal_drops_keys() {
    let env = Env::new();
    let (daemon, _) = keyed(&env, &[]);
    env.logind().lock_signal(OWN_SESSION).expect("Lock");
    wait_for_no_keys(&env);
    assert!(!env.logind().locked_hint(OWN_SESSION));
    assert!(daemon.terminate().success());
}

/// `LockedHint` named only in the invalidated list is read with `Get` and counts.
#[test]
fn locked_hint_delivered_as_an_invalidated_property_counts() {
    let env = Env::new();
    let (daemon, _) = keyed(&env, &[]);
    env.logind()
        .invalidate_locked_hint(OWN_SESSION, true)
        .expect("invalidate");
    wait_for_no_keys(&env);
    assert!(daemon.terminate().success());
}

/// A session the user opens after the daemon started counts like one that existed.
#[test]
fn a_session_created_after_startup_counts() {
    let env = Env::new();
    let (daemon, _) = keyed(&env, &[]);
    let late = env.logind().add_session(env.logind().uid()).expect("add session");
    env.logind().screen_lock(&late).expect("screen lock");
    wait_for_no_keys(&env);
    assert!(daemon.terminate().success());
}

/// Another uid's session locking, by `LockedHint`, invalidation or `Lock`, drops nothing.
#[test]
fn another_uids_session_lock_does_not_drop_keys() {
    let env = Env::new();
    let (daemon, archive) = keyed(&env, &[]);
    let logind = env.logind();
    logind.screen_lock(OTHER_SESSION).expect("screen lock");
    logind.lock_signal(OTHER_SESSION).expect("Lock");
    logind.invalidate_locked_hint(OTHER_SESSION, true).expect("invalidate");
    // Wait until the daemon decided on all three, whichever way, then give a drop time to land.
    let ignored = format!("of uid {}, not {}; ignored", logind.uid() + 1, logind.uid());
    wait_until("three lock decisions", || {
        let log_now = log(&env);
        log_now.matches(&ignored).count() + log_now.matches("logind: screen lock (").count() == 3
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(unlocked(&env), [archive], "another uid's lock dropped keys");
    assert_eq!(log(&env).matches(&ignored).count(), 3, "{}", log(&env));
    assert!(daemon.terminate().success());
}

/// A lock on a session the daemon cannot read fails closed: it counts as ours.
#[test]
fn a_lock_on_an_unreadable_session_drops_keys() {
    let env = Env::new();
    let (daemon, _) = keyed(&env, &[]);
    env.logind().lock_signal("nope").expect("Lock");
    wait_for_no_keys(&env);
    assert!(log(&env).contains("cannot read the session"), "{}", log(&env));
    assert!(daemon.terminate().success());
}

/// An edit in a checkout before the machine sleeps is written back before the keys go.
#[test]
fn a_checkout_edit_made_before_sleep_is_in_the_archive_after_it() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = env.start_daemon();
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let dir = checkout(&env);
    fs::write(dir.join("a.txt"), b"edited before sleep").expect("edit");

    assert!(env.logind().sleep_and_wake().expect("sleep and wake"));
    assert_eq!(
        archived(&archive)["a.txt"],
        Sha256Digest::of(b"edited before sleep"),
        "the edit is not in the archive"
    );
    assert!(unlocked(&env).is_empty());
    assert!(dir.join("a.txt").exists(), "a sleep save keeps the checkout");
    assert!(daemon.terminate().success());
}

/// A sleep save held past the freeze deadline: the keys go at the deadline anyway, the
/// inhibitor is released before the delay max, and the still-running save is named at error.
#[test]
fn a_save_held_past_the_deadline_still_drops_keys_and_releases_the_inhibitor() {
    let env = Env::new();
    make_box(&env);
    let (script, paused, resume) = pausing_seam(&env, "write-back", "");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let dir = checkout(&env);
    fs::write(dir.join("a.txt"), b"held edit").expect("edit");
    let archive = env.work().join("box.7z").display().to_string();
    assert_eq!(unlocked(&env), [archive]);

    let started = Instant::now();
    let released = env.logind().sleep_and_wake().expect("sleep and wake");
    let took = started.elapsed();
    assert!(paused.exists(), "the sleep save never reached the write-back");
    assert!(released, "the inhibitor was still held at the delay max ({took:?})");
    assert!(unlocked(&env).is_empty(), "a key crossed the sleep");
    let log_now = log(&env);
    assert!(log_now.contains("the sleep save is still running after"), "{log_now}");
    assert!(
        log_now.contains("save_live (sleep) is still running as the machine sleeps"),
        "{log_now}"
    );
    fs::write(&resume, b"").expect("resume");
    assert!(daemon.terminate().success());
}

/// Audit round 3, item 6: two checkouts, the sleep save held in the first one's write-back past
/// the deadline. Before the inhibitor goes, the log names the second (not reached) as unsaved at
/// sleep, and the straggler line names the first checkout and its archive.
#[test]
fn two_checkouts_held_past_the_deadline_are_named_before_the_inhibitor_goes() {
    let env = Env::new();
    let boxes = [make_box_named(&env, "one.7z"), make_box_named(&env, "two.7z")];
    let (script, paused, resume) = pausing_seam(&env, "write-back", "");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let mut held: Vec<(String, String)> = boxes
        .iter()
        .map(|archive| {
            let name = archive.file_name().expect("name").to_str().expect("utf-8");
            let dir = checkout_of(&env, name);
            fs::write(dir.join("a.txt"), b"held edit").expect("edit");
            let id = dir.file_name().expect("id").to_string_lossy().into_owned();
            let identity = fs::canonicalize(archive).expect("canonical archive");
            (id, identity.display().to_string())
        })
        .collect();
    // The save walks the checkouts in id order, so the first id is the one the seam holds.
    held.sort();
    let [(first, first_archive), (second, _)] = <[_; 2]>::try_from(held).expect("two checkouts");

    let released = env.logind().sleep_and_wake().expect("sleep and wake");
    assert!(paused.exists(), "the sleep save never reached the write-back");
    assert!(released, "the inhibitor was still held at the delay max");
    let log_now = log(&env);
    // Every line naming it, the last included, comes before the release.
    let unsaved_at = log_now
        .rfind(&format!("logind: unsaved at sleep: checkout {second}"))
        .unwrap_or_else(|| panic!("the checkout the save never reached is not named: {log_now}"));
    let released_at = log_now
        .find("logind: sleep inhibitor released")
        .unwrap_or_else(|| panic!("the inhibitor release is not logged: {log_now}"));
    assert!(
        unsaved_at < released_at,
        "{second} is named only after the inhibitor went: {log_now}"
    );
    let straggler = format!("checkout {first} ({first_archive})");
    assert!(
        log_now
            .lines()
            .any(|line| line.contains("is still running as the machine sleeps") && line.contains(&straggler)),
        "no straggler line names {straggler}: {log_now}"
    );
    fs::write(&resume, b"").expect("resume");
    assert!(daemon.terminate().success());
}

/// An unlock that began before `PrepareForSleep(true)` and reaches its insert after the freeze
/// is refused and caches nothing, so no key crosses the sleep.
#[test]
fn an_unlock_paused_across_prepare_for_sleep_is_refused_and_leaves_no_key() {
    let env = Env::new();
    env.make_archive("a.7z", PASSWORD);
    let other = env.make_archive("b.7z", OTHER);
    let (script, paused, resume) = pausing_seam(&env, "before-unlock", "/a.7z");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    unlock(&env, "b.7z", OTHER);
    assert_eq!(unlocked(&env), [other.display().to_string()]);

    let paused_unlock = spawn_lokr(&env, &["--password-stdin", "unlock", "a.7z"], &stdin(PASSWORD));
    wait_until("the unlock's pause", || paused.exists());
    std::thread::scope(|scope| {
        let sleeper = scope.spawn(|| env.logind().sleep_and_wake().expect("sleep and wake"));
        wait_for_no_keys(&env);
        assert!(
            !sleeper.is_finished(),
            "the inhibitor went while the unlock was running"
        );
        fs::write(&resume, b"").expect("resume");
        let out = paused_unlock.wait_with_output().expect("wait unlock");
        assert_eq!(out.status.code(), Some(1), "the paused unlock succeeded");
        assert!(
            text(&out.stderr).contains("the machine is going to sleep"),
            "{}",
            text(&out.stderr)
        );
        assert!(sleeper.join().expect("sleeper"), "released before the delay max");
    });
    assert!(unlocked(&env).is_empty(), "a key was cached across the sleep");
    assert!(daemon.terminate().success());
}

/// SIGTERM with a write-back held, once the shutdown save has reached it. The sleep watch and its
/// inhibitor must still be up. Returns the daemon and the seam's resume marker.
fn in_the_shutdown_save_window(env: &Env) -> (Daemon, PathBuf) {
    make_box(env);
    let (script, paused, resume) = pausing_seam(env, "write-back", "");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let dir = checkout(env);
    fs::write(dir.join("a.txt"), b"edit before shutdown").expect("edit");
    // Not `Daemon::terminate`: it waits for the exit, and the save is held.
    nix::sys::signal::kill(daemon.pid(), nix::sys::signal::Signal::SIGTERM).expect("SIGTERM");
    wait_until("the shutdown save's pause", || paused.exists());
    (daemon, resume)
}

/// Audit deferral 1: the sleep watch and its inhibitor outlive the shutdown save, so a sleep that
/// arrives while the save is held still freezes the store.
#[test]
fn a_sleep_during_the_shutdown_save_still_freezes() {
    let env = Env::new();
    let (mut daemon, resume) = in_the_shutdown_save_window(&env);
    assert_eq!(
        env.logind().sleep_delays_held(),
        1,
        "the inhibitor went before the shutdown save ended"
    );
    assert!(
        env.logind().sleep_and_wake().expect("sleep and wake"),
        "the inhibitor was still held at the delay max"
    );
    assert!(log(&env).contains("keystore: frozen"), "{}", log(&env));
    fs::write(&resume, b"").expect("resume");
    assert!(wait_daemon_exit(&mut daemon).success());
}

/// Audit deferral 1: a sleep still pending when the shutdown save ends has the store frozen
/// before the inhibitor's fd can close with the runtime.
#[test]
fn shutdown_ending_with_a_sleep_pending_freezes_before_the_inhibitor_closes() {
    let env = Env::new();
    let (mut daemon, resume) = in_the_shutdown_save_window(&env);
    env.logind().prepare_for_sleep(true).expect("PrepareForSleep(true)");
    fs::write(&resume, b"").expect("resume");
    wait_until("the inhibitor released", || env.logind().sleep_delays_held() == 0);
    assert!(
        log(&env).contains("keystore: frozen"),
        "the inhibitor closed with no frozen store: {}",
        log(&env)
    );
    assert!(wait_daemon_exit(&mut daemon).success());
}

/// Implementation audit round 2, item 4: an expiry the scheduler dispatched before SIGTERM, held
/// before it resolves its key until after the shutdown save. Shutdown waits for it before the
/// freeze, so it still finds the key and writes the checkout back instead of discarding it.
#[test]
fn an_expiry_dispatched_before_shutdown_writes_back_before_the_freeze() {
    let env = Env::new();
    make_box(&env);
    let (script, paused, resume) = pausing_seam(&env, "before-expiry-key", "");
    let clock = env.root().join("clock");
    let mut daemon = env.start_daemon_with(&[(CLOCK_ENV, clock.as_os_str()), (SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let dir = checkout(&env);
    let id = dir.file_name().expect("id").to_string_lossy().into_owned();
    fs::write(dir.join("a.txt"), b"edit before expiry").expect("edit");

    fs::write(&clock, format!("{PAST_EXPIRY}\n")).expect("advance the clock");
    wait_until("the expiry's pause before its key", || paused.exists());
    // Not `Daemon::terminate`: it waits for the exit, and the expiry is held.
    nix::sys::signal::kill(daemon.pid(), nix::sys::signal::Signal::SIGTERM).expect("SIGTERM");
    wait_for_either(
        &env,
        "the end of the shutdown save",
        "run: waiting up to",
        "keystore: frozen",
    );
    // With the drain the freeze waits for the expiry; a freeze that does not wait lands in this beat.
    std::thread::sleep(Duration::from_millis(300));
    fs::write(&resume, b"").expect("resume");
    assert!(wait_daemon_exit(&mut daemon).success());
    let log_now = log(&env);
    assert!(
        log_now.contains(&format!("expire: checkout {id} done")),
        "the expiry did not write the checkout back: {log_now}"
    );
    assert!(
        !log_now.contains("could not be written back"),
        "the expiry discarded the checkout after the freeze: {log_now}"
    );
    assert!(!dir.exists(), "the expired checkout is still there");
}

/// A sleep that arrives while a screen-lock save is held freezes the store at its deadline and
/// releases the inhibitor, whatever the screen-lock save is doing.
#[test]
fn a_sleep_during_a_screen_lock_save_freezes() {
    let env = Env::new();
    make_box(&env);
    let (script, paused, resume) = pausing_seam(&env, "write-back", "");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let dir = checkout(&env);
    fs::write(dir.join("a.txt"), b"screen lock edit").expect("edit");

    env.logind().screen_lock(OWN_SESSION).expect("screen lock");
    wait_until("the screen-lock save's pause", || paused.exists());
    assert_eq!(
        unlocked(&env).len(),
        1,
        "the screen lock drops keys only after its save"
    );
    assert!(
        env.logind().sleep_and_wake().expect("sleep and wake"),
        "the inhibitor was still held at the delay max"
    );
    assert!(unlocked(&env).is_empty(), "a key crossed the sleep");
    assert!(log(&env).contains("keystore: frozen"), "{}", log(&env));
    fs::write(&resume, b"").expect("resume");
    assert!(daemon.terminate().success());
}

/// logind releasing its name with the bus alive (a logind restart) kills the inhibitor: the
/// daemon saves, drops every key and exits 1.
#[test]
fn logind_releasing_and_retaking_its_name_drops_keys_and_exits_1() {
    let env = Env::new();
    let (mut daemon, _) = keyed(&env, &[]);
    env.logind().release_name().expect("release");
    env.logind().take_name().expect("take");
    let status = wait_daemon_exit(&mut daemon);
    assert_eq!(status.code(), Some(1), "{status}");
    let log_now = log(&env);
    assert!(log_now.contains("keystore: frozen, 1 keys dropped"), "{log_now}");
    assert!(log_now.contains("lost or changed its bus owner"), "{log_now}");
    let stderr = fs::read_to_string(env.daemon_stderr()).expect("stderr");
    assert!(stderr.contains("Error: lost the connection to logind"), "{stderr}");
    assert!(!env.socket().exists(), "the socket was left behind");
}

/// A dead system bus: the daemon saves, drops every key and exits 1.
#[test]
fn killing_the_bus_drops_keys_and_exits_1() {
    let mut env = Env::new();
    let (mut daemon, _) = keyed(&env, &[]);
    env.logind_mut().kill_bus();
    let status = wait_daemon_exit(&mut daemon);
    assert_eq!(status.code(), Some(1), "{status}");
    let log_now = log(&env);
    assert!(log_now.contains("keystore: frozen, 1 keys dropped"), "{log_now}");
    let stderr = fs::read_to_string(env.daemon_stderr()).expect("stderr");
    assert!(stderr.contains("Error: lost the connection to logind"), "{stderr}");
}

/// No system bus at startup: the daemon exits 1 naming logind, before its socket exists.
#[test]
fn no_bus_at_startup_exits_1_naming_logind() {
    let env = Env::new();
    let bogus = format!("unix:path={}", env.root().join("no-such-bus").display());
    let mut child = env.spawn_daemon_process_with(&[("DBUS_SYSTEM_BUS_ADDRESS", bogus.as_ref())]);
    let status = wait_exit(&mut child, STARTUP);
    assert_eq!(status.code(), Some(1), "{status}");
    let stderr = fs::read_to_string(env.daemon_stderr()).expect("stderr");
    assert!(
        stderr.contains("lokr-daemon does not start without logind")
            && stderr.contains("cannot connect to the system bus to reach logind"),
        "{stderr}"
    );
    assert!(!env.socket().exists(), "the socket was bound without logind");
}

/// After a screen lock drops the key, `status` gives the checkout the `lokr unlock` fix: its
/// edits would be deleted at expiry without one.
#[test]
fn after_a_screen_lock_status_shows_the_checkouts_unlock_fix() {
    let env = Env::new();
    let archive = make_box(&env);
    let daemon = env.start_daemon();
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    checkout(&env);
    assert!(
        status_json(&env)["checkouts"][0].get("fix").is_none(),
        "a keyed checkout has no fix"
    );

    env.logind().screen_lock(OWN_SESSION).expect("screen lock");
    wait_for_no_keys(&env);
    assert_eq!(
        status_json(&env)["checkouts"][0]["fix"],
        format!("lokr unlock {}", archive.display())
    );
    let out = env.lokr(&["status", "--format", "yaml"], "");
    let yaml = text(&out.stdout);
    assert!(
        yaml.contains(&format!("  fix: lokr unlock {}\n", env.shown(&archive))),
        "{yaml}"
    );
    assert!(daemon.terminate().success());
}

/// The daemon's process id, as the bus reports it for the daemon's connection.
fn pid_of(daemon: &Daemon) -> u32 {
    u32::try_from(daemon.pid().as_raw()).expect("pid")
}

/// Wait until the daemon logged either line, whichever way it decided.
fn wait_for_either(env: &Env, what: &str, one: &str, other: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let log_now = log(env);
        if log_now.contains(one) || log_now.contains(other) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {log_now}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A checkout with an edit, its write-back held at the seam, and a real `PrepareForSleep(true)`
/// whose save reached that write-back: the sleep save window. Returns the daemon and the seam's
/// resume marker.
fn in_the_sleep_save_window(env: &Env) -> (Daemon, PathBuf) {
    make_box(env);
    let (script, paused, resume) = pausing_seam(env, "write-back", "");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    assert!(env.logind().wait_sleep_delays_held(1, WAIT));
    let dir = checkout(env);
    fs::write(dir.join("a.txt"), b"edit before a spoof").expect("edit");
    env.logind().prepare_for_sleep(true).expect("PrepareForSleep(true)");
    wait_until("the sleep save's pause", || paused.exists());
    assert_eq!(unlocked(env).len(), 1, "the keys went before the save");
    (daemon, resume)
}

/// The rest of the sleep after a spoof in its save window: let the save finish; the store freezes
/// and the inhibitor goes before the delay max, then logind wakes the machine.
fn finish_the_sleep(env: &Env, resume: &Path) {
    fs::write(resume, b"").expect("resume");
    assert!(
        env.logind().wait_sleep_delays_held(0, env.logind().delay_max()),
        "the inhibitor was still held at the delay max"
    );
    assert!(unlocked(env).is_empty(), "a key crossed the sleep");
    assert!(log(env).contains("keystore: frozen, 1 keys dropped"), "{}", log(env));
    env.logind().prepare_for_sleep(false).expect("PrepareForSleep(false)");
}

/// Audit round 3, item 1: another client's unicast `PrepareForSleep(false)` in the sleep save
/// window is dropped at warn; the sleep still freezes the store and drops every key.
#[test]
fn a_spoofed_wake_in_the_sleep_save_window_does_not_cancel_the_freeze() {
    let env = Env::new();
    let (daemon, resume) = in_the_sleep_save_window(&env);
    env.logind()
        .spoof_prepare_for_sleep(pid_of(&daemon), false)
        .expect("spoof PrepareForSleep(false)");
    wait_for_either(
        &env,
        "the daemon's decision on the spoof",
        "dropped a spoofed org.freedesktop.login1.Manager.PrepareForSleep",
        "logind: woke up",
    );
    finish_the_sleep(&env, &resume);
    assert!(daemon.terminate().success());
}

/// Audit round 3, item 1: another client's unicast `PrepareForSleep(true)` is dropped: no sleep
/// starts, the key stays cached and the inhibitor stays held.
#[test]
fn a_spoofed_prepare_for_sleep_does_not_start_a_sleep() {
    let env = Env::new();
    let (daemon, archive) = keyed(&env, &[]);
    env.logind()
        .spoof_prepare_for_sleep(pid_of(&daemon), true)
        .expect("spoof PrepareForSleep(true)");
    wait_for_either(
        &env,
        "the daemon's decision on the spoof",
        "dropped a spoofed org.freedesktop.login1.Manager.PrepareForSleep",
        "logind: going to sleep",
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(unlocked(&env), [archive], "a spoofed sleep dropped the key");
    assert_eq!(
        env.logind().sleep_delays_held(),
        1,
        "a spoofed sleep released the inhibitor"
    );
    assert!(!log(&env).contains("logind: going to sleep"), "{}", log(&env));
    assert!(daemon.terminate().success());
}

/// Audit round 3, item 1: another client's unicast `NameOwnerChanged` saying logind is gone, in
/// the sleep save window, is dropped: the daemon does not exit, and the sleep still freezes.
/// zbus already drops it locally (it parses `org.freedesktop.DBus` as a unique name, so the
/// owners rule's sender is compared exactly), so there is no drop line to wait for: the test
/// gives a shutdown time to land instead.
#[test]
fn a_spoofed_name_owner_changed_in_the_sleep_save_window_does_not_exit() {
    let env = Env::new();
    let (mut daemon, resume) = in_the_sleep_save_window(&env);
    env.logind()
        .spoof_logind_name_lost(pid_of(&daemon))
        .expect("spoof NameOwnerChanged");
    std::thread::sleep(Duration::from_millis(500));
    finish_the_sleep(&env, &resume);
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        daemon.try_wait().is_none(),
        "a spoofed NameOwnerChanged shut the daemon down: {}",
        log(&env)
    );
    assert!(!log(&env).contains("lost or changed its bus owner"), "{}", log(&env));
    assert!(daemon.terminate().success());
}
