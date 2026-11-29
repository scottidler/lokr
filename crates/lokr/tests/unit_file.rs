//! The unit `lokr daemon install` writes, and the install flow over a recording `UserManager`
//! (the real `systemctl --user` is never called). The unit is parsed as plain INI;
//! `systemd-analyze verify` is not used because it fails until the binary is installed.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lokr::service::{self, UserManager};

type Sections = BTreeMap<String, Vec<(String, String)>>;

fn parse(text: &str) -> Sections {
    let mut sections = Sections::new();
    let mut current: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(name.to_string());
            sections.entry(name.to_string()).or_default();
        } else if let (Some(section), Some((key, value))) = (&current, line.split_once('=')) {
            sections
                .get_mut(section)
                .expect("section was inserted when its header was read")
                .push((key.trim().to_string(), value.trim().to_string()));
        } else {
            panic!("unparseable unit line: {line:?}");
        }
    }
    sections
}

fn values<'a>(sections: &'a Sections, section: &str, key: &str) -> Vec<&'a str> {
    sections
        .get(section)
        .map(|entries| {
            entries
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn one<'a>(sections: &'a Sections, section: &str, key: &str) -> &'a str {
    let found = values(sections, section, key);
    assert_eq!(
        found.len(),
        1,
        "[{section}] {key} must appear exactly once, found {found:?}"
    );
    found[0]
}

#[derive(Default)]
struct Recorder {
    calls: RefCell<Vec<String>>,
}

impl UserManager for Recorder {
    fn systemctl(&self, args: &[&str]) -> eyre::Result<()> {
        self.calls.borrow_mut().push(args.join(" "));
        Ok(())
    }
    fn unit_state(&self, _: &str) -> eyre::Result<String> {
        Ok("active".into())
    }
}

/// A `bin/` dir under `root` holding a fake `lokr` and `lokr-daemon`; returns the `lokr` path.
fn fake_install(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("lokr"), b"").unwrap();
    fs::write(bin.join("lokr-daemon"), b"").unwrap();
    bin.join("lokr")
}

#[test]
fn parse_reads_sections_and_keys() {
    let unit = parse("# c\n[A]\nk = v\nk=w\n\n[B]\nz=1\n");
    assert_eq!(values(&unit, "A", "k"), ["v", "w"]);
    assert_eq!(one(&unit, "B", "z"), "1");
    assert!(values(&unit, "B", "missing").is_empty());
}

#[test]
#[should_panic(expected = "unparseable unit line")]
fn parse_rejects_a_line_outside_any_section() {
    parse("Type=simple\n");
}

#[test]
fn rendered_unit_execs_the_sibling_daemon() {
    let root = tempfile::tempdir().unwrap();
    let lokr = fake_install(root.path());
    let units = root.path().join("units");
    let recorder = Recorder::default();

    let path = service::install(&units, &lokr, None, &recorder).unwrap();
    assert_eq!(path, units.join("lokr-daemon.service"));

    let unit = parse(&fs::read_to_string(&path).unwrap());
    assert_eq!(
        one(&unit, "Service", "ExecStart"),
        root.path().join("bin/lokr-daemon").to_str().unwrap()
    );
    assert_eq!(one(&unit, "Service", "Type"), "simple");
    assert_eq!(one(&unit, "Service", "Restart"), "always");
    assert_eq!(one(&unit, "Install", "WantedBy"), "default.target");
    assert_eq!(one(&unit, "Service", "TimeoutStopSec"), "5min");
    for (section, entries) in &unit {
        assert!(
            entries
                .iter()
                .all(|(key, _)| key != "Environment" && key != "EnvironmentFile"),
            "[{section}] must carry no Environment line"
        );
    }
    assert_eq!(
        *recorder.calls.borrow(),
        ["daemon-reload", "enable --now lokr-daemon.service"]
    );
}

/// Implementation audit round 1, W4: `lokr --config X daemon install` forwards X to the daemon, so
/// a watch defined only in X runs under the service. A relative X is refused: the service runs
/// from another directory.
#[test]
fn install_forwards_the_config_path_into_exec_start() {
    let root = tempfile::tempdir().unwrap();
    let lokr = fake_install(root.path());
    let units = root.path().join("units");
    let config = root.path().join("my config/lokr.yml");
    let recorder = Recorder::default();

    let path = service::install(&units, &lokr, Some(&config), &recorder).unwrap();
    let unit = parse(&fs::read_to_string(&path).unwrap());
    assert_eq!(
        one(&unit, "Service", "ExecStart"),
        format!(
            "{} --config \"{}\"",
            root.path().join("bin/lokr-daemon").display(),
            config.display()
        )
    );

    let recorder = Recorder::default();
    let err = service::install(&units, &lokr, Some(Path::new("lokr.yml")), &recorder)
        .unwrap_err()
        .to_string();
    assert!(err.contains("config path lokr.yml is not absolute"), "{err}");
    assert!(recorder.calls.borrow().is_empty());
}

#[test]
fn install_overwrites_a_hand_copied_unit() {
    let root = tempfile::tempdir().unwrap();
    let lokr = fake_install(root.path());
    let units = root.path().join("units");
    fs::create_dir_all(&units).unwrap();
    fs::write(
        units.join("lokr-daemon.service"),
        "[Service]\nExecStart=%h/.cargo/bin/lokr-daemon\n",
    )
    .unwrap();

    let recorder = Recorder::default();
    service::install(&units, &lokr, None, &recorder).unwrap();
    service::install(&units, &lokr, None, &recorder).unwrap();

    let text = fs::read_to_string(units.join("lokr-daemon.service")).unwrap();
    assert!(!text.contains("%h"), "{text}");
    assert!(
        text.contains(root.path().join("bin/lokr-daemon").to_str().unwrap()),
        "{text}"
    );
    let names: Vec<_> = fs::read_dir(&units).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["lokr-daemon.service"], "no temp file is left behind");
}

#[test]
fn install_refuses_a_binary_under_target() {
    let root = tempfile::tempdir().unwrap();
    let lokr = fake_install(&root.path().join("repo/target/debug"));
    let units = root.path().join("units");
    let recorder = Recorder::default();

    let err = service::install(&units, &lokr, None, &recorder)
        .unwrap_err()
        .to_string();
    assert!(err.contains("`target/` build directory"), "{err}");
    assert!(!units.exists(), "nothing is written");
    assert!(recorder.calls.borrow().is_empty(), "the user manager is not touched");
}

#[test]
fn install_with_no_sibling_daemon_is_a_named_error() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("bin")).unwrap();
    fs::write(root.path().join("bin/lokr"), b"").unwrap();
    let recorder = Recorder::default();
    let err = service::install(
        &root.path().join("units"),
        &root.path().join("bin/lokr"),
        None,
        &recorder,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("no lokr-daemon beside"), "{err}");
    assert!(recorder.calls.borrow().is_empty());
}

#[test]
fn uninstall_disables_stops_and_removes() {
    let root = tempfile::tempdir().unwrap();
    let lokr = fake_install(root.path());
    let units = root.path().join("units");
    let recorder = Recorder::default();
    service::install(&units, &lokr, None, &recorder).unwrap();
    recorder.calls.borrow_mut().clear();

    assert!(service::uninstall(&units, &recorder).unwrap());
    assert!(!units.join("lokr-daemon.service").exists());
    assert_eq!(
        *recorder.calls.borrow(),
        [
            "disable lokr-daemon.service",
            "stop lokr-daemon.service",
            "daemon-reload"
        ]
    );
}

/// The real `lokr` binary lives under `target/`, so `lokr daemon install` refuses it before it
/// would call systemctl; an empty PATH makes any such call fail the test loudly.
#[test]
fn cli_install_from_a_build_dir_is_refused_and_writes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lokr"))
        .args(["daemon", "install"])
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .env("XDG_DATA_HOME", root.path().join("data"))
        .env("XDG_RUNTIME_DIR", root.path().join("run"))
        .env("PATH", "")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.starts_with("Error: refusing to pin the unit"), "{err}");
    assert!(!root.path().join("config/systemd").exists());
}

/// A `systemctl` that fails the way an ssh login with no user session does; the CLI names it.
#[test]
fn cli_status_with_an_unreachable_bus_is_a_named_error() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("fakebin");
    fs::create_dir_all(&bin).unwrap();
    let script = bin.join("systemctl");
    fs::write(
        &script,
        "#!/bin/sh\necho 'Failed to connect to user scope bus via local transport: No medium found' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lokr"))
        .args(["daemon", "status"])
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .env("XDG_DATA_HOME", root.path().join("data"))
        .env("XDG_RUNTIME_DIR", root.path().join("run"))
        .env("PATH", &bin)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.starts_with("Error: the systemd user bus is unreachable"), "{err}");
}

/// A `systemctl` that appends its arguments to `calls` and succeeds, on an otherwise empty PATH.
fn recording_systemctl(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join("fakebin");
    fs::create_dir_all(&bin).unwrap();
    let script = bin.join("systemctl");
    let calls = root.join("calls");
    fs::write(&script, format!("#!/bin/sh\necho \"$*\" >> '{}'\n", calls.display())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn lokr_daemon(root: &Path, bin: &Path, action: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lokr"))
        .args(["daemon", action])
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("PATH", bin)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// `lokr daemon start|stop|restart` run the one systemctl verb on the installed unit and say
/// whether the cached keys went with it.
#[test]
fn cli_start_stop_restart_drive_the_installed_unit() {
    let root = tempfile::tempdir().unwrap();
    let units = root.path().join("config/systemd/user");
    fs::create_dir_all(&units).unwrap();
    fs::write(units.join(service::UNIT_NAME), "[Unit]\n").unwrap();
    let bin = recording_systemctl(root.path());
    for (action, line) in [
        ("start", "started lokr-daemon\n"),
        (
            "stop",
            "stopped lokr-daemon; cached keys dropped: run lokr unlock <archive>\n",
        ),
        (
            "restart",
            "restarted lokr-daemon; cached keys dropped: run lokr unlock <archive>\n",
        ),
    ] {
        let out = lokr_daemon(root.path(), &bin, action);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{action}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), line, "{action}");
    }
    assert_eq!(
        fs::read_to_string(root.path().join("calls")).unwrap(),
        "--user start lokr-daemon.service\n--user stop lokr-daemon.service\n--user restart lokr-daemon.service\n"
    );
}

/// With no unit installed, each one is refused with the install hint and systemctl never runs.
#[test]
fn cli_start_stop_restart_without_a_unit_name_the_install() {
    let root = tempfile::tempdir().unwrap();
    let bin = recording_systemctl(root.path());
    for action in ["start", "stop", "restart"] {
        let out = lokr_daemon(root.path(), &bin, action);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{action}: {err}");
        assert!(
            err.starts_with("Error: lokr-daemon is not installed: no "),
            "{action}: {err}"
        );
        assert!(err.trim_end().ends_with("; run lokr daemon install"), "{action}: {err}");
    }
    assert!(!root.path().join("calls").exists(), "systemctl must not run");
}
