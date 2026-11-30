//! Shared end-to-end harness: a real `lokr-daemon` against a temp `XDG_RUNTIME_DIR`,
//! `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, driven by `lokr --password-stdin`. Every spawned daemon
//! is owned by a [`Daemon`] guard that kills and reaps it on drop, panics included. Every command
//! an [`Env`] builds talks to that env's own [`FakeLogind`] on a private bus, never the host's.
// Each test binary uses a different subset of the harness.
#![allow(dead_code)]

pub mod corpus;
pub mod logind;
pub mod stress;

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, LockDir, NewEntry, WriteHooks};
use nix::sys::resource::{Resource, getrlimit, rlim_t, setrlimit};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tempfile::TempDir;

use self::logind::FakeLogind;

pub const STARTUP: Duration = Duration::from_secs(20);

/// A resource limit set in a spawned daemon before exec: `(resource, soft, hard)`.
type Limit = (Resource, rlim_t, rlim_t);

pub struct Env {
    logind: FakeLogind,
    dir: TempDir,
}

impl Env {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let logind = FakeLogind::start().expect("start the fake logind");
        let env = Self { logind, dir };
        for sub in ["run", "config", "data", "work"] {
            fs::create_dir_all(env.root().join(sub)).expect("mkdir");
        }
        fs::set_permissions(env.root().join("run"), fs::Permissions::from_mode(0o700)).expect("chmod");
        env
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().expect("canonicalize")
    }

    /// `path` as lokr prints it on a human line under this env's `HOME`: `~/...` under the test
    /// root, as is anywhere else.
    pub fn shown(&self, path: impl AsRef<Path>) -> String {
        let path = path.as_ref();
        match path.strip_prefix(self.root()) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }

    /// This env's fake logind: the system bus of every command [`Env::command`] builds.
    pub fn logind(&self) -> &FakeLogind {
        &self.logind
    }

    /// [`Env::logind`], mutable, e.g. to kill its bus.
    pub fn logind_mut(&mut self) -> &mut FakeLogind {
        &mut self.logind
    }

    pub fn work(&self) -> PathBuf {
        self.root().join("work")
    }

    pub fn socket(&self) -> PathBuf {
        self.root().join("run").join("lokr").join("daemon.sock")
    }

    /// The daemon's lock dir, `$XDG_RUNTIME_DIR/lokr/locks`, created 0700 as the daemon makes it:
    /// a fixture archive written straight through the engine takes the same lock the daemon does.
    pub fn locks(&self) -> LockDir {
        let dir = self.root().join("run").join("lokr").join("locks");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .expect("mkdir locks");
        LockDir::new(dir)
    }

    pub fn daemon_stderr(&self) -> PathBuf {
        self.root().join("daemon.stderr")
    }

    /// `HOME` is the test root, so every path under it reads `~/...` on a human line whatever
    /// the tempdir is: see [`Env::shown`]. The system bus is this env's fake logind's.
    pub fn command(&self, bin: &str) -> Command {
        let mut command = Command::new(bin);
        command
            .env("HOME", self.root())
            .env("XDG_RUNTIME_DIR", self.root().join("run"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("RUST_LOG", "trace")
            .env("DBUS_SYSTEM_BUS_ADDRESS", self.logind.address())
            .current_dir(self.work());
        command
    }

    pub fn spawn_daemon_process(&self) -> Child {
        self.spawn_daemon_process_with(&[])
    }

    /// Spawn `lokr-daemon` with extra environment, e.g. a test seam.
    pub fn spawn_daemon_process_with(&self, envs: &[(&str, &OsStr)]) -> Child {
        self.spawn_daemon_process_custom(envs, &[], &[])
    }

    /// Spawn `lokr-daemon` with extra environment, with the variables in `removed` unset, and
    /// with each `(resource, soft, hard)` in `limits` set in the child before exec.
    fn spawn_daemon_process_custom(&self, envs: &[(&str, &OsStr)], removed: &[&str], limits: &[Limit]) -> Child {
        let stderr = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.daemon_stderr())
            .expect("stderr file");
        let mut command = self.command(env!("CARGO_BIN_EXE_lokr-daemon"));
        for name in removed {
            command.env_remove(name);
        }
        for &(resource, soft, hard) in limits {
            // SAFETY: the closure runs in the forked child before exec and calls only setrlimit(2),
            // which is async-signal-safe; it touches no lock and allocates nothing.
            unsafe {
                command.pre_exec(move || setrlimit(resource, soft, hard).map_err(std::io::Error::from));
            }
        }
        command
            .envs(envs.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .expect("spawn lokr-daemon")
    }

    /// Start a daemon and wait until its socket answers.
    pub fn start_daemon(&self) -> Daemon {
        self.start_daemon_with(&[])
    }

    /// [`Env::start_daemon`] with extra environment for the daemon.
    pub fn start_daemon_with(&self, envs: &[(&str, &OsStr)]) -> Daemon {
        self.start_daemon_custom(envs, &[], &[])
    }

    /// [`Env::start_daemon`] with `RUST_LOG` unset, as the systemd unit runs it.
    pub fn start_daemon_without_log_filter(&self) -> Daemon {
        self.start_daemon_custom(&[], &["RUST_LOG"], &[])
    }

    /// [`Env::start_daemon`] under an open-file limit of `soft` and `hard`, e.g. the systemd user
    /// manager's 1024 and 524288. `hard` is capped by [`hard_limit_cap`]; read the daemon's
    /// effective hard limit from that function.
    pub fn start_daemon_with_nofile(&self, soft: rlim_t, hard: rlim_t) -> Daemon {
        let hard = hard_limit_cap(Resource::RLIMIT_NOFILE, hard);
        self.start_daemon_custom(&[], &[], &[(Resource::RLIMIT_NOFILE, soft.min(hard), hard)])
    }

    /// [`Env::start_daemon`] under a locked-memory limit of `soft` and `hard`, so a test fixes
    /// what `lokr status` reports as `memory` instead of inheriting the runner's limit.
    pub fn start_daemon_with_memlock(&self, soft: rlim_t, hard: rlim_t) -> Daemon {
        self.start_daemon_custom(&[], &[], &[(Resource::RLIMIT_MEMLOCK, soft, hard)])
    }

    fn start_daemon_custom(&self, envs: &[(&str, &OsStr)], removed: &[&str], limits: &[Limit]) -> Daemon {
        let mut daemon = Daemon {
            child: Some(self.spawn_daemon_process_custom(envs, removed, limits)),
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

    pub fn lokr(&self, args: &[&str], stdin: &str) -> Output {
        self.lokr_env(args, stdin, &[])
    }

    /// [`Env::lokr`] with extra variables set, e.g. a pinned `TZ`.
    pub fn lokr_env(&self, args: &[&str], stdin: &str, vars: &[(&str, &str)]) -> Output {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_lokr"))
            .envs(vars.iter().copied())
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
    pub fn all_logs(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut logs = Vec::new();
        let log_dir = self.root().join("data").join("lokr").join("logs");
        for entry in fs::read_dir(&log_dir).expect("log dir") {
            let path = entry.expect("entry").path();
            logs.push((path.clone(), fs::read(&path).expect("read log")));
        }
        logs.push((self.daemon_stderr(), fs::read(self.daemon_stderr()).unwrap_or_default()));
        logs
    }

    pub fn make_archive(&self, name: &str, password: &str) -> PathBuf {
        let path = self.work().join(name);
        let entry = NewEntry::File {
            name: "statement.pdf".to_string(),
            source: EntrySource::Bytes(b"%PDF-1.7 not really".to_vec()),
        };
        engine::add(
            &path,
            &ArchiveKey::new(password).expect("key"),
            vec![entry],
            ClashRule::Replace,
            &self.locks(),
            &WriteHooks::none(),
        )
        .expect("make archive");
        path
    }
}

/// Owns a spawned `lokr-daemon`; killed and reaped on drop.
pub struct Daemon {
    child: Option<Child>,
}

impl Daemon {
    /// Own a daemon spawned directly, so it is killed and reaped on drop.
    pub fn adopt(child: Child) -> Self {
        Self { child: Some(child) }
    }

    pub fn pid(&self) -> Pid {
        Pid::from_raw(i32::try_from(self.child.as_ref().expect("child").id()).expect("pid"))
    }

    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.as_mut().expect("child").try_wait().expect("try_wait")
    }

    /// SIGTERM, then wait for a clean exit.
    pub fn terminate(mut self) -> ExitStatus {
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

/// `want`, or this process's hard limit for `resource` when that is lower. An unprivileged process
/// can lower a hard limit but never raise it: asking for systemd's 524288 open files on a CI
/// runner whose hard limit is lower fails the daemon's spawn with EPERM.
pub fn hard_limit_cap(resource: Resource, want: rlim_t) -> rlim_t {
    let (_, hard) = getrlimit(resource).expect("getrlimit");
    want.min(hard)
}

pub fn wait_exit(child: &mut Child, limit: Duration) -> ExitStatus {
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

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The first line of `lokr add`'s stdout: `<archive>: added N, replaced N, unchanged N`.
pub fn counts_line(stdout: &str) -> &str {
    stdout.lines().next().unwrap_or_default()
}

/// The entry names `lokr add` listed under its counts line, in order, without the `... and M more`
/// line or a kept-both note.
pub fn added_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .skip(1)
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|line| !line.starts_with("... and "))
        .map(|line| line.split("  (kept both: ").next().unwrap_or(line).to_string())
        .collect()
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}
