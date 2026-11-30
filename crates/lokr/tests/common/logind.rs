//! A fake logind on a private `dbus-daemon`, so no test daemon ever talks to the host's logind: a
//! screen lock during `otto ci` must not drop the test daemons' keys (D7).
//!
//! [`FakeLogind::start`] runs `dbus-daemon --session` on a socket in its own temp dir, owns
//! `org.freedesktop.login1` there, and serves the documented logind subset the daemon calls:
//! `Manager.Inhibit` (a pipe whose read end the fake keeps, so it can see the fd's release),
//! `Manager.PrepareForSleep`, the `InhibitDelayMaxUSec` property, and `Session` objects with `Id`,
//! `User (uo)` and `LockedHint`, plus the `Lock` and `Unlock` signals. Every control is a blocking
//! call, so a test and the `fake-logind` example drive it without a runtime of their own.
//!
//! Shared by the e2e harness (`common/mod.rs`) and `examples/fake-logind.rs` (`#[path]`).
// Each test binary, and the example, uses a different subset of the controls.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{BufRead, BufReader};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eyre::{Result, WrapErr, bail, eyre};
use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::sys::signal::{SigSet, SigmaskHow, Signal, sigprocmask};
use nix::unistd::{getuid, pipe2, read};
use tempfile::TempDir;
use zbus::{Connection, OwnedObjectPath, Variant, connection, fdo, interface};

pub const LOGIN1: &str = "org.freedesktop.login1";
pub const MANAGER_PATH: &str = "/org/freedesktop/login1";
pub const MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
pub const SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";

/// logind's own default `InhibitDelayMaxUSec` is 5s and this machine's is 30s; the fake's is
/// short so a test that holds its inhibitor to the end does not wait long, and long enough that
/// the daemon's deadlines (the delay max minus a margin) stay positive.
pub const DEFAULT_INHIBIT_DELAY_MAX: Duration = Duration::from_secs(12);

/// The session id of the test uid's session, and of the other uid's.
pub const OWN_SESSION: &str = "1";
pub const OTHER_SESSION: &str = "2";

const POLL: Duration = Duration::from_millis(20);
const BUS_STARTUP: Duration = Duration::from_secs(10);

/// One `Manager.Inhibit` call as the fake received it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inhibitor {
    pub what: String,
    pub who: String,
    pub why: String,
    pub mode: String,
    /// The caller still holds the fd it was handed.
    pub held: bool,
}

struct Taken {
    what: String,
    who: String,
    why: String,
    mode: String,
    /// The read end of the pipe whose write end went to the caller: a read returns 0 once every
    /// copy of the write end is closed, and `EAGAIN` while one is open.
    read_end: OwnedFd,
}

impl Taken {
    fn held(&self) -> bool {
        let mut byte = [0u8; 1];
        match read(&self.read_end, &mut byte) {
            Ok(0) => false,
            Err(Errno::EAGAIN) => true,
            Ok(_) => true,
            Err(err) => panic!("fake logind: reading an inhibitor pipe failed: {err}"),
        }
    }

    fn report(&self) -> Inhibitor {
        Inhibitor {
            what: self.what.clone(),
            who: self.who.clone(),
            why: self.why.clone(),
            mode: self.mode.clone(),
            held: self.held(),
        }
    }

    /// A delay inhibitor that holds sleep, as logind counts it.
    fn delays_sleep(&self) -> bool {
        self.mode == "delay" && self.what.split(':').any(|what| what == "sleep")
    }
}

struct SessionState {
    uid: u32,
    locked: bool,
}

struct State {
    delay_max: Duration,
    inhibitors: Vec<Taken>,
    sessions: BTreeMap<String, SessionState>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().expect("fake logind state")
}

/// logind's object path for a session id: every byte that is not ASCII alphanumeric, and a
/// leading digit, becomes `_xx` (systemd's `bus_label_escape`).
pub fn session_path(id: &str) -> String {
    let mut label = String::new();
    for (index, byte) in id.bytes().enumerate() {
        if byte.is_ascii_alphabetic() || (byte.is_ascii_digit() && index > 0) {
            label.push(char::from(byte));
        } else {
            label.push_str(&format!("_{byte:02x}"));
        }
    }
    format!("{MANAGER_PATH}/session/{label}")
}

/// logind's object path for a user.
pub fn user_path(uid: u32) -> String {
    format!("{MANAGER_PATH}/user/_{uid}")
}

fn object_path(path: String) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path).expect("a valid object path")
}

struct Manager {
    state: Shared,
}

#[interface(name = "org.freedesktop.login1.Manager")]
impl Manager {
    /// `Inhibit(what, who, why, mode) -> h`. The fake keeps the read end of a fresh pipe and
    /// hands out the write end; the caller's close is visible as EOF on the read end.
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> fdo::Result<zbus::OwnedFd> {
        if what.is_empty() || !matches!(mode, "block" | "delay" | "block-weak") {
            return Err(fdo::Error::InvalidArgs(format!(
                "invalid inhibitor: what {what:?}, mode {mode:?}"
            )));
        }
        let (read_end, write_end) =
            pipe2(OFlag::O_CLOEXEC | OFlag::O_NONBLOCK).map_err(|err| fdo::Error::Failed(format!("pipe2: {err}")))?;
        lock(&self.state).inhibitors.push(Taken {
            what: what.to_string(),
            who: who.to_string(),
            why: why.to_string(),
            mode: mode.to_string(),
            read_end,
        });
        Ok(zbus::OwnedFd::from(write_end))
    }

    /// `ListSessions() -> a(susso)`: id, uid, user name, seat, object path.
    fn list_sessions(&self) -> Vec<(String, u32, String, String, OwnedObjectPath)> {
        lock(&self.state)
            .sessions
            .iter()
            .map(|(id, session)| {
                (
                    id.clone(),
                    session.uid,
                    format!("user{}", session.uid),
                    "seat0".to_string(),
                    object_path(session_path(id)),
                )
            })
            .collect()
    }

    /// `GetSession(id) -> o`.
    fn get_session(&self, id: &str) -> fdo::Result<OwnedObjectPath> {
        if lock(&self.state).sessions.contains_key(id) {
            Ok(object_path(session_path(id)))
        } else {
            Err(fdo::Error::Failed(format!("No session '{id}' known")))
        }
    }

    #[zbus(property(emits_changed_signal = "const"), name = "InhibitDelayMaxUSec")]
    fn inhibit_delay_max_usec(&self) -> u64 {
        u64::try_from(lock(&self.state).delay_max.as_micros()).expect("delay max fits in u64")
    }
}

struct Session {
    id: String,
    state: Shared,
}

impl Session {
    fn read<T>(&self, field: impl Fn(&SessionState) -> T) -> fdo::Result<T> {
        lock(&self.state)
            .sessions
            .get(&self.id)
            .map(field)
            .ok_or_else(|| fdo::Error::UnknownObject(format!("session {} is gone", self.id)))
    }
}

#[interface(name = "org.freedesktop.login1.Session")]
impl Session {
    #[zbus(property(emits_changed_signal = "const"))]
    fn id(&self) -> String {
        self.id.clone()
    }

    /// `User (uo)`: the session owner's uid and user object.
    #[zbus(property(emits_changed_signal = "const"))]
    fn user(&self) -> fdo::Result<(u32, OwnedObjectPath)> {
        self.read(|session| (session.uid, object_path(user_path(session.uid))))
    }

    /// The fake emits this property's changes itself (changed or invalidated, per control).
    #[zbus(property(emits_changed_signal = "false"))]
    fn locked_hint(&self) -> fdo::Result<bool> {
        self.read(|session| session.locked)
    }
}

/// A private bus with a fake `org.freedesktop.login1` on it. Dropping it kills the bus.
pub struct FakeLogind {
    state: Shared,
    uid: u32,
    address: String,
    /// `None` once the connection is closed on drop, so it goes before the runtime.
    connection: Option<Connection>,
    runtime: tokio::runtime::Runtime,
    bus: Child,
    /// Kept open: `dbus-daemon` printed its address here and must not see a closed pipe.
    bus_stdout: ChildStdout,
    dir: TempDir,
}

impl FakeLogind {
    /// Start a bus and the fake with [`DEFAULT_INHIBIT_DELAY_MAX`].
    pub fn start() -> Result<Self> {
        Self::start_with(DEFAULT_INHIBIT_DELAY_MAX)
    }

    /// Start a bus and the fake with `delay_max` as `InhibitDelayMaxUSec`. Sessions
    /// [`OWN_SESSION`] (this process's uid) and [`OTHER_SESSION`] (uid + 1) exist, unlocked.
    pub fn start_with(delay_max: Duration) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("lokr-logind-")
            .tempdir()
            .wrap_err("creating the fake logind's temp dir")?;
        let socket = dir.path().join("bus");
        let mut command = Command::new("dbus-daemon");
        command
            .arg("--session")
            .arg("--nofork")
            .arg("--nopidfile")
            .arg(format!("--address=unix:path={}", socket.display()))
            .arg("--print-address")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // The bus dies with its parent, and starts with no signal blocked: the `fake-logind`
        // example blocks its control signals before it starts the bus.
        // SAFETY: the closure runs in the forked child before exec and calls only prctl(2) and
        // sigprocmask(2), both async-signal-safe; it touches no lock and allocates nothing.
        unsafe {
            command.pre_exec(|| {
                nix::sys::prctl::set_pdeathsig(Signal::SIGKILL).map_err(std::io::Error::from)?;
                sigprocmask(SigmaskHow::SIG_SETMASK, Some(&SigSet::empty()), None).map_err(std::io::Error::from)
            });
        }
        let mut bus = command
            .spawn()
            .wrap_err("starting dbus-daemon for the fake logind (is the dbus package installed?)")?;
        let mut bus_stdout = bus.stdout.take().ok_or_else(|| eyre!("dbus-daemon has no stdout"))?;
        let address = match read_address(&mut bus_stdout) {
            Ok(address) => address,
            Err(err) => {
                stop(&mut bus);
                return Err(err);
            }
        };

        let uid = getuid().as_raw();
        let mut sessions = BTreeMap::new();
        sessions.insert(OWN_SESSION.to_string(), SessionState { uid, locked: false });
        sessions.insert(
            OTHER_SESSION.to_string(),
            SessionState {
                uid: uid + 1,
                locked: false,
            },
        );
        let state: Shared = Arc::new(Mutex::new(State {
            delay_max,
            inhibitors: Vec::new(),
            sessions,
        }));
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                stop(&mut bus);
                return Err(err).wrap_err("building the fake logind's runtime");
            }
        };
        let built = runtime.block_on(serve(&address, &state));
        let connection = match built {
            Ok(connection) => connection,
            Err(err) => {
                stop(&mut bus);
                return Err(err);
            }
        };
        Ok(Self {
            state,
            uid,
            address,
            connection: Some(connection),
            runtime,
            bus,
            bus_stdout,
            dir,
        })
    }

    /// The private bus's address: the value of `DBUS_SYSTEM_BUS_ADDRESS` for a test daemon.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The uid that owns [`OWN_SESSION`].
    pub fn uid(&self) -> u32 {
        self.uid
    }

    pub fn delay_max(&self) -> Duration {
        lock(&self.state).delay_max
    }

    /// Run a future on the fake's runtime, e.g. a test's own client of the private bus.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    fn connection(&self) -> &Connection {
        self.connection.as_ref().expect("the fake logind's connection is open")
    }

    /// Every `Inhibit` call so far, in order, with whether its fd is still held.
    pub fn inhibitors(&self) -> Vec<Inhibitor> {
        lock(&self.state).inhibitors.iter().map(Taken::report).collect()
    }

    /// Delay inhibitors on `sleep` whose fd is still held.
    pub fn sleep_delays_held(&self) -> usize {
        lock(&self.state)
            .inhibitors
            .iter()
            .filter(|taken| taken.delays_sleep() && taken.held())
            .count()
    }

    /// Wait until exactly `count` sleep delay inhibitors are held; false at the timeout.
    pub fn wait_sleep_delays_held(&self, count: usize, timeout: Duration) -> bool {
        wait_until(timeout, || self.sleep_delays_held() == count)
    }

    /// Emit `Manager.PrepareForSleep(start)`.
    pub fn prepare_for_sleep(&self, start: bool) -> Result<()> {
        self.emit(MANAGER_PATH, MANAGER_IFACE, "PrepareForSleep", &(start,))
    }

    /// Sleep and wake as logind does: `PrepareForSleep(true)`, wait until no sleep delay
    /// inhibitor is held or the delay max passes, then `PrepareForSleep(false)`. True when every
    /// delay inhibitor was released before the delay max.
    pub fn sleep_and_wake(&self) -> Result<bool> {
        self.prepare_for_sleep(true)?;
        let released = self.wait_sleep_delays_held(0, self.delay_max());
        self.prepare_for_sleep(false)?;
        Ok(released)
    }

    /// Add a session owned by `uid` after startup, announced with `Manager.SessionNew`. Returns
    /// its id.
    pub fn add_session(&self, uid: u32) -> Result<String> {
        let id = {
            let mut state = lock(&self.state);
            let id = format!("c{}", state.sessions.len() + 1);
            state.sessions.insert(id.clone(), SessionState { uid, locked: false });
            id
        };
        let path = session_path(&id);
        let session = Session {
            id: id.clone(),
            state: Arc::clone(&self.state),
        };
        self.block_on(self.connection().object_server().at(path.as_str(), session))
            .wrap_err_with(|| format!("serving session {id}"))?;
        self.emit(
            MANAGER_PATH,
            MANAGER_IFACE,
            "SessionNew",
            &(id.as_str(), object_path(path.clone())),
        )?;
        Ok(id)
    }

    /// The session's `LockedHint` as the fake holds it.
    pub fn locked_hint(&self, id: &str) -> bool {
        lock(&self.state)
            .sessions
            .get(id)
            .map(|session| session.locked)
            .unwrap_or_else(|| {
                panic!("fake logind: no session {id}");
            })
    }

    /// Set `LockedHint` and emit `PropertiesChanged` carrying the new value, as logind does when
    /// GNOME Shell calls `SetLockedHint`.
    pub fn set_locked_hint(&self, id: &str, locked: bool) -> Result<()> {
        self.store_locked_hint(id, locked)?;
        let changed = HashMap::from([("LockedHint", Variant::from(locked))]);
        let invalidated: Vec<&str> = Vec::new();
        self.emit(
            &session_path(id),
            PROPERTIES_IFACE,
            "PropertiesChanged",
            &(SESSION_IFACE, changed, invalidated),
        )
    }

    /// Set `LockedHint` and emit `PropertiesChanged` naming it in the invalidated list only, so a
    /// listener has to `Get` the value.
    pub fn invalidate_locked_hint(&self, id: &str, locked: bool) -> Result<()> {
        self.store_locked_hint(id, locked)?;
        let changed: HashMap<&str, Variant<'_>> = HashMap::new();
        self.emit(
            &session_path(id),
            PROPERTIES_IFACE,
            "PropertiesChanged",
            &(SESSION_IFACE, changed, vec!["LockedHint"]),
        )
    }

    /// A screen lock as GNOME Shell does it: `LockedHint` goes to true. A session already locked
    /// is first unlocked, so every call is a fresh lock edge.
    pub fn screen_lock(&self, id: &str) -> Result<()> {
        if self.locked_hint(id) {
            self.set_locked_hint(id, false)?;
        }
        self.set_locked_hint(id, true)
    }

    /// Emit `Session.Lock` (what `loginctl lock-session` asks for), leaving `LockedHint` alone.
    pub fn lock_signal(&self, id: &str) -> Result<()> {
        self.emit(&session_path(id), SESSION_IFACE, "Lock", &())
    }

    /// Emit `Session.Unlock`, leaving `LockedHint` alone.
    pub fn unlock_signal(&self, id: &str) -> Result<()> {
        self.emit(&session_path(id), SESSION_IFACE, "Unlock", &())
    }

    /// Release `org.freedesktop.login1` with the bus alive, as a stopping logind does.
    pub fn release_name(&self) -> Result<()> {
        let released = self
            .block_on(self.connection().release_name(LOGIN1))
            .wrap_err("releasing org.freedesktop.login1")?;
        if !released {
            bail!("the fake logind did not own org.freedesktop.login1");
        }
        Ok(())
    }

    /// Take `org.freedesktop.login1` again, as a restarted logind does.
    pub fn take_name(&self) -> Result<()> {
        self.block_on(self.connection().request_name(LOGIN1))
            .wrap_err("taking org.freedesktop.login1 again")
    }

    /// From a second client on the private bus, not logind, send the signal `iface.member` on
    /// `path` straight to the connection of the process `pid` (a unicast signal, which the bus
    /// routes past every match rule), as any local uid may on the system bus.
    pub fn spoof_to<B>(&self, pid: u32, path: &str, iface: &str, member: &str, body: &B) -> Result<()>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        self.block_on(async {
            let spoofer = connection::Builder::address(self.address.as_str())
                .build()
                .await
                .wrap_err("connecting the spoofer to the private bus")?;
            let own = spoofer.unique_name().map(|name| name.to_string());
            let driver = fdo::DBusProxy::new(&spoofer).await?;
            let mut target = None;
            for name in driver.list_names().await? {
                if !name.starts_with(':') || own.as_deref() == Some(name.as_str()) {
                    continue;
                }
                if driver.get_connection_unix_process_id(name.as_ref()).await? == pid {
                    target = Some(name.to_string());
                    break;
                }
            }
            let target = target.ok_or_else(|| eyre!("no connection of process {pid} on the private bus"))?;
            spoofer
                .emit_signal(Some(target.as_str()), path, iface, member, body)
                .await
                .wrap_err_with(|| format!("spoofing {iface}.{member} to {target}"))
        })
    }

    /// [`FakeLogind::spoof_to`] a `Manager.PrepareForSleep(start)`.
    pub fn spoof_prepare_for_sleep(&self, pid: u32, start: bool) -> Result<()> {
        self.spoof_to(pid, MANAGER_PATH, MANAGER_IFACE, "PrepareForSleep", &(start,))
    }

    /// [`FakeLogind::spoof_to`] a bus `NameOwnerChanged` saying logind lost its name.
    pub fn spoof_logind_name_lost(&self, pid: u32) -> Result<()> {
        self.spoof_to(
            pid,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(LOGIN1, ":1.0", ""),
        )
    }

    /// Kill the bus, as a dead system bus looks to every client on it.
    pub fn kill_bus(&mut self) {
        stop(&mut self.bus);
    }

    fn store_locked_hint(&self, id: &str, locked: bool) -> Result<()> {
        let mut state = lock(&self.state);
        let session = state
            .sessions
            .get_mut(id)
            .ok_or_else(|| eyre!("fake logind: no session {id}"))?;
        session.locked = locked;
        Ok(())
    }

    fn emit<B>(&self, path: &str, iface: &str, member: &str, body: &B) -> Result<()>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        self.block_on(self.connection().emit_signal(None::<&str>, path, iface, member, body))
            .wrap_err_with(|| format!("emitting {iface}.{member} on {path}"))
    }
}

impl Drop for FakeLogind {
    fn drop(&mut self) {
        stop(&mut self.bus);
        if let Some(connection) = self.connection.take() {
            let entered = self.runtime.enter();
            drop(connection);
            drop(entered);
        }
    }
}

/// Connect to the private bus, serve the manager and the startup sessions, and own the name.
async fn serve(address: &str, state: &Shared) -> Result<Connection> {
    let mut builder = connection::Builder::address(address).serve_at(
        MANAGER_PATH,
        Manager {
            state: Arc::clone(state),
        },
    );
    let ids: Vec<String> = lock(state).sessions.keys().cloned().collect();
    for id in ids {
        builder = builder.serve_at(
            session_path(&id),
            Session {
                id: id.clone(),
                state: Arc::clone(state),
            },
        );
    }
    builder
        .name(LOGIN1)
        .build()
        .await
        .wrap_err_with(|| format!("serving the fake logind on {address}"))
}

/// The first line `dbus-daemon --print-address` writes, once it listens.
fn read_address(stdout: &mut ChildStdout) -> Result<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let pipe = stdout
        .as_fd()
        .try_clone_to_owned()
        .wrap_err("duplicating dbus-daemon's stdout")?;
    std::thread::spawn(move || {
        let mut line = String::new();
        let outcome = BufReader::new(std::fs::File::from(pipe))
            .read_line(&mut line)
            .map(|count| (count, line));
        // The receiver is gone only when startup already timed out.
        sender.send(outcome).ok();
    });
    match receiver.recv_timeout(BUS_STARTUP) {
        Ok(Ok((0, _))) => bail!("dbus-daemon exited before printing its address"),
        Ok(Ok((_, line))) => Ok(line.trim().to_string()),
        Ok(Err(err)) => Err(err).wrap_err("reading dbus-daemon's address"),
        Err(_) => bail!("dbus-daemon printed no address within {BUS_STARTUP:?}"),
    }
}

fn stop(bus: &mut Child) {
    if bus.try_wait().ok().flatten().is_none() {
        // Already gone between the check and the kill is the only failure; the wait reaps either way.
        bus.kill().ok();
    }
    bus.wait().ok();
}

/// Poll `done` until it is true or `timeout` passes.
pub fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL);
    }
}
