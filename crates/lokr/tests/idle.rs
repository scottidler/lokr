//! Idle key expiry end to end: a real `lokr-daemon` on the movable test clock (`LOKR_TEST_CLOCK`,
//! compiled in through this package's `test-seams` dev-dependency), driven by the `lokr` binary.
//! Every spawned daemon is owned by a `Daemon` guard that kills it on drop.

mod common;

use std::fs;
use std::time::{Duration, Instant};

use common::{Daemon, Env, text};

const PASSWORD: &str = "Wren-Granite-4418-idle";
const OTHER: &str = "Lynx-Cobalt-9032-idle";
const CLOCK_ENV: &str = "LOKR_TEST_CLOCK";
const WAIT: Duration = Duration::from_secs(20);

fn start(env: &Env) -> Daemon {
    env.start_daemon_with(&[(CLOCK_ENV, env.root().join("clock").as_os_str())])
}

fn set_clock(env: &Env, minutes: u64) {
    fs::write(env.root().join("clock"), (minutes * 60).to_string()).expect("write clock");
}

fn unlock(env: &Env, archive: &str, password: &str) {
    let out = env.lokr(&["--password-stdin", "unlock", archive], &format!("{password}\n"));
    assert!(out.status.success(), "unlock {archive}: {}", text(&out.stderr));
}

fn unlocked(env: &Env) -> Vec<String> {
    let out = env.lokr(&["status", "--format", "json"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("status json");
    report["unlocked"]
        .as_array()
        .expect("unlocked")
        .iter()
        .map(|p| p.as_str().expect("path").to_string())
        .collect()
}

fn wait_for_unlocked(env: &Env, want: &[String]) {
    let deadline = Instant::now() + WAIT;
    loop {
        let now = unlocked(env);
        if now == want {
            return;
        }
        assert!(Instant::now() < deadline, "unlocked {now:?}, waited for {want:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// With the default 60m timeout, a key unused for an hour is dropped and the next command asks
/// for its password again; a key used in between lives on.
#[test]
fn an_unused_key_is_dropped_after_the_default_hour() {
    let env = Env::new();
    let a = env.make_archive("a.7z", PASSWORD);
    let b = env.make_archive("b.7z", OTHER);
    let daemon = start(&env);
    unlock(&env, "a.7z", PASSWORD);
    unlock(&env, "b.7z", OTHER);
    let (a, b) = (a.display().to_string(), b.display().to_string());

    set_clock(&env, 59);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(unlocked(&env), [a.clone(), b.clone()], "not idle at 59m");
    let out = env.lokr(&["--password-stdin", "ls", "b.7z"], "");
    assert!(out.status.success(), "ls b.7z uses its key: {}", text(&out.stderr));

    set_clock(&env, 61);
    wait_for_unlocked(&env, std::slice::from_ref(&b));
    let out = env.lokr(&["--password-stdin", "ls", "a.7z"], "");
    assert_eq!(out.status.code(), Some(1), "a.7z needs its password again");
    assert!(
        text(&out.stderr).contains("--password-stdin: no password for"),
        "{}",
        text(&out.stderr)
    );
    let log = fs::read_to_string(env.root().join("data/lokr/logs/lokr-daemon.log")).expect("log");
    assert!(log.contains("idle: dropped the key for"), "{log}");
    drop(daemon);
}

/// `keys.idle-timeout` in the config file overrides the hour.
#[test]
fn the_config_file_sets_the_idle_timeout() {
    let env = Env::new();
    env.make_archive("a.7z", PASSWORD);
    let dir = env.root().join("config/lokr");
    fs::create_dir_all(&dir).expect("mkdir config");
    fs::write(dir.join("lokr.yml"), "keys:\n  idle-timeout: 5m\n").expect("write config");
    let daemon = start(&env);
    unlock(&env, "a.7z", PASSWORD);

    set_clock(&env, 4);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(unlocked(&env).len(), 1, "not idle at 4m");
    set_clock(&env, 6);
    wait_for_unlocked(&env, &[]);
    drop(daemon);
}
