//! Phase 3 end to end: a real `lokr-daemon` against a temp `XDG_RUNTIME_DIR`, `XDG_CONFIG_HOME`
//! and `XDG_DATA_HOME`, driven by `lokr --password-stdin`. Every spawned daemon is owned by a
//! [`Daemon`] guard that kills it on drop, panics included.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use lokr_core::engine::{self, ArchiveKey, EntrySource, NewEntry, WriteHooks};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tempfile::TempDir;

const PASSWORD: &str = "Zebra-Quartz-9931-custody";
const NO_DAEMON: &str = "lokr-daemon is not running: systemctl --user start lokr-daemon";
const STARTUP: Duration = Duration::from_secs(20);

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = Self { dir };
        for sub in ["run", "config", "data", "work"] {
            fs::create_dir_all(env.root().join(sub)).expect("mkdir");
        }
        fs::set_permissions(env.root().join("run"), fs::Permissions::from_mode(0o700)).expect("chmod");
        env
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().expect("canonicalize")
    }

    fn work(&self) -> PathBuf {
        self.root().join("work")
    }

    fn socket(&self) -> PathBuf {
        self.root().join("run").join("lokr").join("daemon.sock")
    }

    fn daemon_stderr(&self) -> PathBuf {
        self.root().join("daemon.stderr")
    }

    fn command(&self, bin: &str) -> Command {
        let mut command = Command::new(bin);
        command
            .env("XDG_RUNTIME_DIR", self.root().join("run"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("RUST_LOG", "trace")
            .current_dir(self.work());
        command
    }

    fn spawn_daemon_process(&self) -> Child {
        let stderr = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.daemon_stderr())
            .expect("stderr file");
        self.command(env!("CARGO_BIN_EXE_lokr-daemon"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .expect("spawn lokr-daemon")
    }

    /// Start a daemon and wait until its socket answers.
    fn start_daemon(&self) -> Daemon {
        let mut daemon = Daemon {
            child: Some(self.spawn_daemon_process()),
        };
        let deadline = Instant::now() + STARTUP;
        while UnixStream::connect(self.socket()).is_err() {
            if let Some(status) = daemon.try_wait() {
                panic!(
                    "lokr-daemon exited during startup ({status}): {}",
                    fs::read_to_string(self.daemon_stderr()).unwrap_or_default()
                );
            }
            assert!(Instant::now() < deadline, "lokr-daemon did not open its socket");
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon
    }

    fn lokr(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_lokr"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn lokr");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("wait lokr")
    }

    /// Every log file under the temp data dir, plus the daemon's stderr.
    fn all_logs(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut logs = Vec::new();
        let log_dir = self.root().join("data").join("lokr").join("logs");
        for entry in fs::read_dir(&log_dir).expect("log dir") {
            let path = entry.expect("entry").path();
            logs.push((path.clone(), fs::read(&path).expect("read log")));
        }
        logs.push((self.daemon_stderr(), fs::read(self.daemon_stderr()).unwrap_or_default()));
        logs
    }

    fn make_archive(&self, name: &str, password: &str) -> PathBuf {
        let path = self.work().join(name);
        let entry = NewEntry::File {
            name: "statement.pdf".to_string(),
            source: EntrySource::Bytes(b"%PDF-1.7 not really".to_vec()),
        };
        engine::add(
            &path,
            &ArchiveKey::new(password).expect("key"),
            vec![entry],
            &WriteHooks::none(),
        )
        .expect("make archive");
        path
    }
}

/// Owns a spawned `lokr-daemon`; killed and reaped on drop.
struct Daemon {
    child: Option<Child>,
}

impl Daemon {
    fn pid(&self) -> Pid {
        Pid::from_raw(i32::try_from(self.child.as_ref().expect("child").id()).expect("pid"))
    }

    fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.as_mut().expect("child").try_wait().expect("try_wait")
    }

    /// SIGTERM, then wait for a clean exit.
    fn terminate(mut self) -> ExitStatus {
        kill(self.pid(), Signal::SIGTERM).expect("SIGTERM");
        let status = wait_exit(self.child.as_mut().expect("child"), STARTUP);
        self.child = None;
        status
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("process did not exit within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn password_never_logged() {
    let env = Env::new();
    let existing = env.make_archive("box.7z", PASSWORD);
    let daemon = env.start_daemon();

    let out = env.lokr(&["--password-stdin", "unlock", "box.7z"], &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "unlock existing: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("unlocked {}\n", existing.display()));

    let fresh = env.work().join("new.7z");
    let out = env.lokr(&["--password-stdin", "unlock", "new.7z"], &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "unlock new: {}", text(&out.stderr));

    let status = env.lokr(&["status"], "");
    assert!(status.status.success(), "status: {}", text(&status.stderr));
    let shown = text(&status.stdout);
    assert!(shown.contains(&existing.display().to_string()), "{shown}");
    assert!(shown.contains(&fresh.display().to_string()), "{shown}");
    assert!(!shown.contains(PASSWORD), "{shown}");

    assert!(daemon.terminate().success());

    let utf16: Vec<u8> = PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let logs = env.all_logs();
    for (path, bytes) in &logs {
        assert!(!contains(bytes, PASSWORD.as_bytes()), "password in {}", path.display());
        assert!(!contains(bytes, &utf16), "UTF-16 password in {}", path.display());
    }
    // The redacted request lines are in both logs, so logging really ran at this level.
    for (name, line) in [("lokr-daemon.log", "request: Unlock"), ("lokr.log", "send: Unlock")] {
        let (_, bytes) = logs
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .unwrap_or_else(|| panic!("no {name}"));
        assert!(
            contains(bytes, line.as_bytes()) && contains(bytes, b"<redacted>"),
            "{name} has no redacted {line:?}:\n{}",
            text(bytes)
        );
    }
}

#[test]
fn no_daemon_exits_1_with_hint() {
    let env = Env::new();
    for args in [&["status"][..], &["--password-stdin", "unlock", "box.7z"][..]] {
        let out = env.lokr(args, &format!("{PASSWORD}\n"));
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = text(&out.stderr);
        assert!(err.contains(NO_DAEMON), "{args:?}: {err}");
    }
}

#[test]
fn second_daemon_exits_1_and_keeps_socket() {
    let env = Env::new();
    let first = env.start_daemon();
    let inode = fs::metadata(env.socket()).expect("socket").ino();

    let mut second = env.spawn_daemon_process();
    let status = wait_exit(&mut second, STARTUP);
    assert_eq!(status.code(), Some(1));
    let err = fs::read_to_string(env.daemon_stderr()).expect("stderr");
    assert!(err.contains("another lokr-daemon is running"), "{err}");

    assert_eq!(fs::metadata(env.socket()).expect("socket kept").ino(), inode);
    let out = env.lokr(&["status"], "");
    assert!(
        out.status.success(),
        "first daemon stopped answering: {}",
        text(&out.stderr)
    );
    drop(first);
}

#[test]
fn stale_socket_is_replaced_by_lock_holder() {
    let env = Env::new();
    let lokr_dir = env.root().join("run").join("lokr");
    fs::create_dir_all(&lokr_dir).expect("mkdir");
    fs::set_permissions(&lokr_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    drop(UnixListener::bind(env.socket()).expect("stale socket"));

    let out = env.lokr(&["status"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains(NO_DAEMON), "{}", text(&out.stderr));

    let daemon = env.start_daemon();
    let out = env.lokr(&["status"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    drop(daemon);
}

#[test]
fn unlock_wrong_password_exits_1_and_caches_nothing() {
    let env = Env::new();
    env.make_archive("box.7z", PASSWORD);
    let daemon = env.start_daemon();

    let out = env.lokr(
        &["--password-stdin", "unlock", "box.7z"],
        "not-the-password\nsecond-line\n",
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("wrong password"), "{}", text(&out.stderr));

    let status = env.lokr(&["status"], "");
    assert!(
        text(&status.stdout).contains("unlocked: none"),
        "{}",
        text(&status.stdout)
    );
    drop(daemon);
}

#[test]
fn sigterm_removes_socket_and_exits_0() {
    let env = Env::new();
    let daemon = env.start_daemon();
    assert!(daemon.terminate().success());
    assert!(!env.socket().exists());
    assert!(env.root().join("run").join("lokr").join("daemon.lock").exists());
}

#[test]
fn runtime_dir_and_socket_are_private() {
    let env = Env::new();
    let daemon = env.start_daemon();
    let mode = |path: &Path| fs::symlink_metadata(path).expect("stat").mode() & 0o777;
    assert_eq!(mode(&env.root().join("run").join("lokr")), 0o700);
    assert_eq!(mode(&env.socket()), 0o600);
    drop(daemon);
}
