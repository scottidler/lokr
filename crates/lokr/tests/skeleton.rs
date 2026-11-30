//! Phase 1 skeleton: the CLI surface exists; since Phase 6 no subcommand is a stub any more.

use std::path::Path;
use std::process::{Command, Output};

/// A system bus address that connects nowhere: these tests spawn `lokr-daemon` without `Env` and
/// its fake logind, and must never reach the host's bus, whatever the daemon's startup order.
fn bogus_system_bus(home: &Path) -> String {
    format!("unix:path={}", home.join("no-such-bus").display())
}

fn run(bin: &str, args: &[&str], home: &Path) -> Output {
    Command::new(bin)
        .args(args)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("DBUS_SYSTEM_BUS_ADDRESS", bogus_system_bus(home))
        .current_dir(home)
        .output()
        .expect("spawn")
}

/// A scratch home that deletes itself when the test ends, panics included.
fn scratch(name: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("lokr-skeleton-{name}-"))
        .tempdir()
        .expect("mkdir")
}

#[test]
fn help_lists_every_subcommand() {
    let dir = scratch("help");
    let home = dir.path();
    let out = run(env!("CARGO_BIN_EXE_lokr"), &["--help"], home);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).expect("utf8");
    for sub in [
        "add", "checkout", "checkin", "merge", "rm", "ls", "get", "unlock", "status",
    ] {
        assert!(text.contains(&format!("\n  {sub} ")), "--help missing {sub}:\n{text}");
    }
    assert!(text.contains("--password-stdin"));
}

/// Phase 1 pinned every subcommand but `--help` as a stub; Phases 3-6 built them all (Phase 6
/// retired `unbuilt_subcommands_exit_1_not_implemented`, whose last case was `merge`). With no
/// daemon they now fail on the connection, not as stubs.
#[test]
fn built_subcommands_are_no_longer_stubs() {
    let dir = scratch("built");
    let home = dir.path();
    for args in [
        &["status"][..],
        &["unlock", "a.7z"][..],
        &["add", "a.7z", "f"][..],
        &["checkout", "a.7z", "--for", "5m"][..],
        &["checkin", "0123abcd"][..],
        &["merge", "s.7z", "d.7z"][..],
        &["rm", "a.7z", "f"][..],
        &["rm", "--glob", "a.7z", "*.pdf"][..],
        &["get", "a.7z", "f"][..],
    ] {
        let out = run(env!("CARGO_BIN_EXE_lokr"), args, home);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(out.stderr).expect("utf8");
        assert!(!err.contains("not implemented"), "{args:?}: {err}");
        assert!(
            err.contains("no lokr daemon at ") && err.contains("; run lokr daemon install, or lokr daemon start"),
            "{args:?}: {err}"
        );
    }
}

/// Phase 1 pinned the daemon as a stub; Phase 3 built it. Without `XDG_RUNTIME_DIR` it refuses
/// to start.
#[test]
fn daemon_without_runtime_dir_exits_1() {
    let dir = scratch("daemon");
    let home = dir.path();
    let out = Command::new(env!("CARGO_BIN_EXE_lokr-daemon"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env_remove("XDG_RUNTIME_DIR")
        .env("DBUS_SYSTEM_BUS_ADDRESS", bogus_system_bus(home))
        .current_dir(home)
        .output()
        .expect("spawn");
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr).expect("utf8");
    assert!(err.contains("XDG_RUNTIME_DIR is not set"), "{err}");
    assert!(!err.contains("not implemented"), "{err}");
}

#[test]
fn malformed_config_is_loud_in_both_bins() {
    let dir = scratch("badcfg");
    let home = dir.path();
    let cfg_dir = home.join("config").join("lokr");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir");
    std::fs::write(cfg_dir.join("lokr.yml"), "watch: [unterminated\n").expect("write");
    for (bin, args) in [
        (env!("CARGO_BIN_EXE_lokr"), vec!["status"]),
        (env!("CARGO_BIN_EXE_lokr-daemon"), vec![]),
    ] {
        let out = run(bin, &args, home);
        assert_eq!(out.status.code(), Some(1));
        let err = String::from_utf8(out.stderr).expect("utf8");
        assert!(err.contains("Failed to load configuration"), "{bin}: {err}");
        assert!(
            !err.contains("not implemented"),
            "{bin} fell through to the stub: {err}"
        );
    }
}

#[test]
fn missing_subcommand_is_a_usage_error() {
    let dir = scratch("nosub");
    let home = dir.path();
    let out = run(env!("CARGO_BIN_EXE_lokr"), &[], home);
    assert_eq!(out.status.code(), Some(2));
}
