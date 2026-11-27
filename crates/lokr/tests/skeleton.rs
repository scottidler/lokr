//! Phase 1 skeleton: the CLI surface exists and every subcommand is an honest stub.

use std::process::{Command, Output};

fn run(bin: &str, args: &[&str], home: &std::path::Path) -> Output {
    Command::new(bin)
        .args(args)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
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
fn every_subcommand_stub_exits_1_not_implemented() {
    let home = scratch("stubs");
    let cases: [&[&str]; 6] = [
        &["add", "a.7z", "f"],
        &["checkout", "a.7z", "--for", "5m"],
        &["checkin", "abc"],
        &["merge", "s.7z", "d.7z"],
        &["unlock", "a.7z"],
        &["status"],
    ];
    for args in cases {
        let out = run(env!("CARGO_BIN_EXE_lokr"), args, &home);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(out.stderr).expect("utf8");
        assert!(err.contains("not implemented"), "{args:?}: {err}");
    }
}

#[test]
fn daemon_stub_exits_1_not_implemented() {
    let home = scratch("daemon");
    let out = run(env!("CARGO_BIN_EXE_lokr-daemon"), &[], &home);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stderr).expect("utf8").contains("not implemented"));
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
