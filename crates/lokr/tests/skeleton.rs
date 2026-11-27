//! Phase 1 skeleton: the CLI surface exists and every subcommand not built yet is an honest stub.

use std::process::{Command, Output};

fn run(bin: &str, args: &[&str], home: &std::path::Path) -> Output {
    Command::new(bin)
        .args(args)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .current_dir(home)
        .output()
        .expect("spawn")
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lokr-skeleton-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

#[test]
fn help_lists_every_subcommand() {
    let home = scratch("help");
    let out = run(env!("CARGO_BIN_EXE_lokr"), &["--help"], &home);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).expect("utf8");
    for sub in ["add", "checkout", "checkin", "merge", "unlock", "status"] {
        assert!(text.contains(&format!("\n  {sub} ")), "--help missing {sub}:\n{text}");
    }
    assert!(text.contains("--password-stdin"));
}

#[test]
fn unbuilt_subcommands_exit_1_not_implemented() {
    let home = scratch("stubs");
    let cases: [&[&str]; 1] = [&["merge", "s.7z", "d.7z"]];
    for args in cases {
        let out = run(env!("CARGO_BIN_EXE_lokr"), args, &home);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(out.stderr).expect("utf8");
        assert!(err.contains("not implemented"), "{args:?}: {err}");
    }
}

/// Phase 1 pinned `unlock`, `status`, `add`, `checkout` and `checkin` as stubs; Phases 3-5 built
/// them. With no daemon they now fail on the connection, not as stubs.
#[test]
fn built_subcommands_are_no_longer_stubs() {
    let home = scratch("built");
    for args in [
        &["status"][..],
        &["unlock", "a.7z"][..],
        &["add", "a.7z", "f"][..],
        &["checkout", "a.7z", "--for", "5m"][..],
        &["checkin", "0123abcd"][..],
    ] {
        let out = run(env!("CARGO_BIN_EXE_lokr"), args, &home);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(out.stderr).expect("utf8");
        assert!(!err.contains("not implemented"), "{args:?}: {err}");
        assert!(err.contains("lokr-daemon is not running"), "{args:?}: {err}");
    }
}

/// Phase 1 pinned the daemon as a stub; Phase 3 built it. Without `XDG_RUNTIME_DIR` it refuses
/// to start.
#[test]
fn daemon_without_runtime_dir_exits_1() {
    let home = scratch("daemon");
    let out = Command::new(env!("CARGO_BIN_EXE_lokr-daemon"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env_remove("XDG_RUNTIME_DIR")
        .current_dir(&home)
        .output()
        .expect("spawn");
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr).expect("utf8");
    assert!(err.contains("XDG_RUNTIME_DIR is not set"), "{err}");
    assert!(!err.contains("not implemented"), "{err}");
}

#[test]
fn malformed_config_is_loud_in_both_bins() {
    let home = scratch("badcfg");
    let cfg_dir = home.join("config").join("lokr");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir");
    std::fs::write(cfg_dir.join("lokr.yml"), "watch: [unterminated\n").expect("write");
    for (bin, args) in [
        (env!("CARGO_BIN_EXE_lokr"), vec!["status"]),
        (env!("CARGO_BIN_EXE_lokr-daemon"), vec![]),
    ] {
        let out = run(bin, &args, &home);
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
    let home = scratch("nosub");
    let out = run(env!("CARGO_BIN_EXE_lokr"), &[], &home);
    assert_eq!(out.status.code(), Some(2));
}
