//! `lokr daemon install|uninstall|start|stop|restart|status`: the systemd user unit for
//! `lokr-daemon`, rendered here and pinned to the `lokr-daemon` beside the running `lokr`.
//!
//! Shape: [`render_unit`] is pure; [`install`], [`uninstall`], [`control`] and [`unit_status`] take the unit
//! directory and a [`UserManager`], so tests never reach the live user manager. The `lokr` bin is
//! the thin shell that resolves the real inputs and prints.

use std::fmt;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use eyre::{Context, Result, bail, eyre};

pub const UNIT_NAME: &str = "lokr-daemon.service";
pub const DAEMON_BIN: &str = "lokr-daemon";

/// systemd's prefix for a failed bus connection: "Failed to connect to user scope bus via local
/// transport: ..." (older releases: "Failed to connect to bus: ...").
const BUS_CONNECT_FAILURE: &str = "Failed to connect to";

/// What the installer asks of the systemd user manager. A port so tests can record the calls.
pub trait UserManager {
    /// Run `systemctl --user <args...>`, failing on a non-zero exit.
    fn systemctl(&self, args: &[&str]) -> Result<()>;
    /// `systemctl --user is-active <unit>`: `active`, `inactive`, `failed`, ...
    fn unit_state(&self, unit: &str) -> Result<String>;
}

/// `systemctl --user` could not reach the user manager at all (a bare ssh login, a sandbox, no
/// `XDG_RUNTIME_DIR`). Its own error, not a systemctl dump.
#[derive(Debug)]
pub struct BusUnreachable(pub String);

impl fmt::Display for BusUnreachable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the systemd user bus is unreachable ({}); run this from a login session with a systemd user manager",
            self.0
        )
    }
}

impl std::error::Error for BusUnreachable {}

/// The real `systemctl --user`.
pub struct SystemctlUser;

impl SystemctlUser {
    fn run(args: &[&str]) -> Result<std::process::Output> {
        log::debug!("SystemctlUser::run: args={args:?}");
        let out = Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .context("run `systemctl --user`")?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains(BUS_CONNECT_FAILURE) {
            return Err(BusUnreachable(stderr.trim().to_string()).into());
        }
        Ok(out)
    }
}

impl UserManager for SystemctlUser {
    fn systemctl(&self, args: &[&str]) -> Result<()> {
        let out = Self::run(args)?;
        if !out.status.success() {
            bail!(
                "`systemctl --user {}` exited {}: {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    fn unit_state(&self, unit: &str) -> Result<String> {
        // `is-active` exits non-zero for every state but `active`; the state is on stdout.
        let out = Self::run(&["is-active", unit])?;
        let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if state.is_empty() {
            bail!(
                "`systemctl --user is-active {unit}` printed nothing: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(state)
    }
}

/// The `lokr-daemon` beside `lokr_exe`. The unit runs exactly the daemon that ships with the `lokr`
/// the user ran.
pub fn sibling_daemon(lokr_exe: &Path) -> Result<PathBuf> {
    let daemon = lokr_exe.with_file_name(DAEMON_BIN);
    if !daemon.is_file() {
        bail!(
            "no {DAEMON_BIN} beside {}; install both binaries (`otto install`) and run the installed lokr",
            lokr_exe.display()
        );
    }
    Ok(daemon)
}

/// Refuse a binary under a `target/` directory: a unit pinned to a build dir breaks on the next
/// `cargo clean`.
pub fn refuse_build_dir(exec: &Path) -> Result<()> {
    if exec.components().any(|c| c == Component::Normal("target".as_ref())) {
        bail!(
            "refusing to pin the unit to {}: it is under a `target/` build directory and breaks on the next \
             `cargo clean`. Run the installed binary by its full path, e.g. `~/.cargo/bin/lokr daemon install`; \
             `command -v lokr` may point at this build.",
            exec.display()
        );
    }
    Ok(())
}

/// One `ExecStart` word: `%` and `$` are systemd specifiers, and whitespace or quotes need quoting.
fn exec_word(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| eyre!("{} is not valid UTF-8", path.display()))?;
    let escaped = text.replace('%', "%%").replace('$', "$$");
    if escaped
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '\'')
    {
        Ok(format!("\"{}\"", escaped.replace('\\', "\\\\").replace('"', "\\\"")))
    } else {
        Ok(escaped)
    }
}

/// The unit text. `config`, when given, is passed to the daemon as `--config <config>`, so the
/// service reads the same config file as the `lokr --config` that installed it. No `Environment`
/// line: the unit holds nothing secret. `TimeoutStopSec` widens the window the daemon has to write
/// back edits at stop; it does not close it.
pub fn render_unit(daemon: &Path, config: Option<&Path>) -> Result<String> {
    let exec = match config {
        Some(config) => format!("{} --config {}", exec_word(daemon)?, exec_word(config)?),
        None => exec_word(daemon)?,
    };
    Ok(format!(
        "[Unit]\n\
         Description=lokr encrypted locker daemon\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={}\n\
         Restart=always\n\
         RestartSec=5\n\
         TimeoutStopSec=5min\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        exec
    ))
}

/// Write `contents` to `dest` by temp file + rename in the same directory: a hand-copied unit is
/// swapped, and a symlink is replaced rather than written through.
fn write_atomic(dest: &Path, contents: &str) -> Result<()> {
    let dir = dest
        .parent()
        .ok_or_else(|| eyre!("{} has no parent directory", dest.display()))?;
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let tmp = dir.join(format!(".{UNIT_NAME}.tmp-{}", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp)
            .with_context(|| format!("cannot create {}", tmp.display()))?;
        file.write_all(contents.as_bytes())
            .and_then(|()| file.sync_all())
            .with_context(|| format!("cannot write {}", tmp.display()))?;
        fs::rename(&tmp, dest).with_context(|| format!("cannot replace {}", dest.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Write the unit for the daemon beside `lokr_exe` into `unit_dir`, reload, `enable --now`.
/// `config` is the `--config` the user gave `lokr`, forwarded to the daemon; it must be absolute,
/// since the service runs from another directory. Re-running overwrites whatever unit is there.
/// Returns the unit path.
pub fn install(unit_dir: &Path, lokr_exe: &Path, config: Option<&Path>, manager: &dyn UserManager) -> Result<PathBuf> {
    log::debug!(
        "install: unit_dir={} lokr_exe={} config={:?}",
        unit_dir.display(),
        lokr_exe.display(),
        config
    );
    if let Some(config) = config
        && !config.is_absolute()
    {
        bail!("config path {} is not absolute", config.display());
    }
    refuse_build_dir(lokr_exe)?;
    let daemon = sibling_daemon(lokr_exe)?;
    refuse_build_dir(&daemon)?;
    let unit = unit_dir.join(UNIT_NAME);
    write_atomic(&unit, &render_unit(&daemon, config)?)?;
    manager.systemctl(&["daemon-reload"])?;
    manager.systemctl(&["enable", "--now", UNIT_NAME])?;
    Ok(unit)
}

/// Disable and stop the unit, remove its file, reload. `false` when no unit file was installed.
pub fn uninstall(unit_dir: &Path, manager: &dyn UserManager) -> Result<bool> {
    let unit = unit_dir.join(UNIT_NAME);
    log::debug!("uninstall: unit={}", unit.display());
    if fs::symlink_metadata(&unit).is_err() {
        return Ok(false);
    }
    manager.systemctl(&["disable", UNIT_NAME])?;
    manager.systemctl(&["stop", UNIT_NAME])?;
    fs::remove_file(&unit).with_context(|| format!("cannot remove {}", unit.display()))?;
    manager.systemctl(&["daemon-reload"])?;
    Ok(true)
}

/// What `lokr daemon start|stop|restart` asks of the installed unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Start,
    Stop,
    Restart,
}

impl Control {
    /// The `systemctl` verb.
    pub fn verb(self) -> &'static str {
        match self {
            Control::Start => "start",
            Control::Stop => "stop",
            Control::Restart => "restart",
        }
    }

    /// The past tense for the result line.
    pub fn done(self) -> &'static str {
        match self {
            Control::Start => "started",
            Control::Stop => "stopped",
            Control::Restart => "restarted",
        }
    }

    /// Stopping the daemon ends its process, and the keys it cached in memory go with it.
    pub fn drops_keys(self) -> bool {
        matches!(self, Control::Stop | Control::Restart)
    }
}

/// Start, stop or restart the installed unit. A missing unit file is refused with the install
/// hint, before systemctl runs, so the user never sees systemd's "Unit not found".
pub fn control(unit_dir: &Path, action: Control, manager: &dyn UserManager) -> Result<()> {
    let unit = unit_dir.join(UNIT_NAME);
    log::debug!("control: action={action:?} unit={}", unit.display());
    if fs::symlink_metadata(&unit).is_err() {
        bail!(
            "lokr-daemon is not installed: no {}; run lokr daemon install",
            unit.display()
        );
    }
    manager.systemctl(&[action.verb(), UNIT_NAME])
}

/// The unit's state as systemd reports it.
pub fn unit_status(manager: &dyn UserManager) -> Result<String> {
    manager.unit_state(UNIT_NAME)
}

/// The `status` text: the unit state and whether the socket answers.
pub fn render_status(state: &str, socket: &Path, answers: bool) -> String {
    let socket_line = if answers { "answering" } else { "not answering" };
    format!("unit: {state}\nsocket: {socket_line} ({})\n", socket.display())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Recorder {
        calls: RefCell<Vec<String>>,
        state: String,
    }

    impl UserManager for Recorder {
        fn systemctl(&self, args: &[&str]) -> Result<()> {
            self.calls.borrow_mut().push(args.join(" "));
            Ok(())
        }
        fn unit_state(&self, unit: &str) -> Result<String> {
            self.calls.borrow_mut().push(format!("is-active {unit}"));
            Ok(self.state.clone())
        }
    }

    #[test]
    fn exec_word_escapes_specifiers_and_quotes_whitespace() {
        assert_eq!(exec_word(Path::new("/a/b")).unwrap(), "/a/b");
        assert_eq!(exec_word(Path::new("/a%h/$x")).unwrap(), "/a%%h/$$x");
        assert_eq!(
            exec_word(Path::new("/my bin/lokr-daemon")).unwrap(),
            "\"/my bin/lokr-daemon\""
        );
    }

    #[test]
    fn uninstall_with_no_unit_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Recorder::default();
        assert!(!uninstall(dir.path(), &manager).unwrap());
        assert!(manager.calls.borrow().is_empty());
    }

    #[test]
    fn control_runs_the_verb_on_the_installed_unit() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(UNIT_NAME), "[Unit]\n").unwrap();
        for (action, call) in [
            (Control::Start, "start lokr-daemon.service"),
            (Control::Stop, "stop lokr-daemon.service"),
            (Control::Restart, "restart lokr-daemon.service"),
        ] {
            let manager = Recorder::default();
            control(dir.path(), action, &manager).unwrap();
            assert_eq!(*manager.calls.borrow(), [call]);
        }
    }

    #[test]
    fn control_without_a_unit_is_refused_before_systemctl() {
        let dir = tempfile::tempdir().unwrap();
        for action in [Control::Start, Control::Stop, Control::Restart] {
            let manager = Recorder::default();
            let err = control(dir.path(), action, &manager).unwrap_err().to_string();
            assert!(err.starts_with("lokr-daemon is not installed: no "), "{err}");
            assert!(err.ends_with("; run lokr daemon install"), "{err}");
            assert!(manager.calls.borrow().is_empty());
        }
    }

    #[test]
    fn only_start_keeps_the_keys() {
        assert!(!Control::Start.drops_keys());
        assert!(Control::Stop.drops_keys());
        assert!(Control::Restart.drops_keys());
    }

    #[test]
    fn render_status_names_state_and_socket() {
        assert_eq!(
            render_status("active", Path::new("/run/s"), true),
            "unit: active\nsocket: answering (/run/s)\n"
        );
        assert_eq!(
            render_status("inactive", Path::new("/run/s"), false),
            "unit: inactive\nsocket: not answering (/run/s)\n"
        );
    }

    #[test]
    fn unit_status_asks_the_manager_about_the_unit() {
        let manager = Recorder {
            state: "failed".into(),
            ..Recorder::default()
        };
        assert_eq!(unit_status(&manager).unwrap(), "failed");
        assert_eq!(*manager.calls.borrow(), ["is-active lokr-daemon.service"]);
    }

    #[test]
    fn bus_unreachable_is_named() {
        let msg = BusUnreachable("Failed to connect to bus".into()).to_string();
        assert!(msg.starts_with("the systemd user bus is unreachable"), "{msg}");
    }
}
