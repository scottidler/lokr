//! The fake logind every test daemon talks to (`common/logind.rs`, D7): it answers on its private
//! bus, records an inhibitor's release, delivers `LockedHint` changes and the other controls as
//! the signals Phase 4's daemon will read, and a bogus `DBUS_SYSTEM_BUS_ADDRESS` never reaches the
//! host's bus.

mod common;

use std::process::Command;
use std::time::Duration;

use common::logind::{
    DEFAULT_INHIBIT_DELAY_MAX, FakeLogind, LOGIN1, MANAGER_IFACE, MANAGER_PATH, OTHER_SESSION, OWN_SESSION,
    SESSION_IFACE, session_path, user_path,
};
use common::{Env, text};
use futures_util::StreamExt;
use zbus::names::InterfaceName;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, connection, fdo};

const SIGNAL: Duration = Duration::from_secs(5);

/// A client of the fake's private bus, as the daemon will be.
fn client(fake: &FakeLogind) -> Connection {
    fake.block_on(async {
        connection::Builder::address(fake.address())
            .build()
            .await
            .expect("connect to the private bus")
    })
}

fn manager(fake: &FakeLogind, conn: &Connection) -> Proxy<'static> {
    fake.block_on(Proxy::new(conn, LOGIN1, MANAGER_PATH, MANAGER_IFACE))
        .expect("manager proxy")
}

fn session(fake: &FakeLogind, conn: &Connection, id: &str) -> Proxy<'static> {
    fake.block_on(Proxy::new(conn, LOGIN1, session_path(id), SESSION_IFACE))
        .expect("session proxy")
}

fn properties(fake: &FakeLogind, conn: &Connection, id: &str) -> fdo::PropertiesProxy<'static> {
    fake.block_on(async {
        fdo::PropertiesProxy::builder(conn)
            .destination(LOGIN1)
            .path(session_path(id))
            .build()
            .await
            .expect("properties proxy")
    })
}

/// The next item of `stream`, or a panic naming `what` after [`SIGNAL`].
fn next<S: futures_util::Stream + Unpin>(fake: &FakeLogind, stream: &mut S, what: &str) -> S::Item {
    fake.block_on(async { tokio::time::timeout(SIGNAL, stream.next()).await })
        .unwrap_or_else(|_| panic!("no {what} within {SIGNAL:?}"))
        .unwrap_or_else(|| panic!("the {what} stream ended"))
}

#[test]
fn a_method_call_round_trips_to_the_private_login1() {
    let fake = FakeLogind::start().expect("fake");
    let conn = client(&fake);
    let manager = manager(&fake, &conn);

    let delay: u64 = fake
        .block_on(manager.get_property("InhibitDelayMaxUSec"))
        .expect("InhibitDelayMaxUSec");
    assert_eq!(u128::from(delay), DEFAULT_INHIBIT_DELAY_MAX.as_micros());

    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> =
        fake.block_on(manager.call("ListSessions", &())).expect("ListSessions");
    let listed: Vec<(String, u32, String)> = sessions
        .into_iter()
        .map(|(id, uid, _, _, path)| (id, uid, path.to_string()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                OWN_SESSION.to_string(),
                fake.uid(),
                "/org/freedesktop/login1/session/_31".to_string()
            ),
            (
                OTHER_SESSION.to_string(),
                fake.uid() + 1,
                "/org/freedesktop/login1/session/_32".to_string()
            ),
        ]
    );

    for (id, uid) in [(OWN_SESSION, fake.uid()), (OTHER_SESSION, fake.uid() + 1)] {
        let user: (u32, OwnedObjectPath) = fake
            .block_on(session(&fake, &conn, id).get_property("User"))
            .expect("User");
        assert_eq!((user.0, user.1.to_string()), (uid, user_path(uid)), "session {id}");
    }

    let unknown = fake.block_on(manager.call::<_, _, OwnedObjectPath>("GetSession", &("nope",)));
    assert!(unknown.is_err(), "GetSession of an unknown id: {unknown:?}");
}

#[test]
fn an_inhibitor_fd_is_recorded_held_then_released() {
    let fake = FakeLogind::start().expect("fake");
    let conn = client(&fake);
    let manager = manager(&fake, &conn);
    assert_eq!(fake.sleep_delays_held(), 0);

    let fd: zbus::OwnedFd = fake
        .block_on(manager.call("Inhibit", &("sleep", "lokr", "drop cached keys", "delay")))
        .expect("Inhibit");
    assert!(
        fake.wait_sleep_delays_held(1, SIGNAL),
        "the fake does not see the fd held"
    );
    let taken = fake.inhibitors();
    assert_eq!(taken.len(), 1);
    assert_eq!(
        (
            taken[0].what.as_str(),
            taken[0].who.as_str(),
            taken[0].why.as_str(),
            taken[0].mode.as_str()
        ),
        ("sleep", "lokr", "drop cached keys", "delay")
    );
    assert!(taken[0].held);

    drop(fd);
    assert!(
        fake.wait_sleep_delays_held(0, SIGNAL),
        "the fake does not see the fd released"
    );
    assert!(!fake.inhibitors()[0].held);

    let refused = fake.block_on(manager.call::<_, _, zbus::OwnedFd>("Inhibit", &("sleep", "lokr", "x", "sometimes")));
    assert!(refused.is_err(), "an unknown mode is refused: {refused:?}");
}

#[test]
fn sleep_and_wake_waits_for_the_delay_inhibitor() {
    let fake = FakeLogind::start().expect("fake");
    let conn = client(&fake);
    let manager = manager(&fake, &conn);
    let mut sleeps = fake
        .block_on(manager.receive_signal("PrepareForSleep"))
        .expect("subscribe PrepareForSleep");
    let fd: zbus::OwnedFd = fake
        .block_on(manager.call("Inhibit", &("sleep", "lokr", "drop cached keys", "delay")))
        .expect("Inhibit");
    assert!(fake.wait_sleep_delays_held(1, SIGNAL));

    std::thread::scope(|scope| {
        let sleeper = scope.spawn(|| fake.sleep_and_wake().expect("sleep and wake"));
        let start: (bool,) = next(&fake, &mut sleeps, "PrepareForSleep(true)")
            .body()
            .deserialize()
            .expect("body");
        assert_eq!(start, (true,));
        assert!(!sleeper.is_finished(), "the fake woke while the inhibitor was held");
        drop(fd);
        let end: (bool,) = next(&fake, &mut sleeps, "PrepareForSleep(false)")
            .body()
            .deserialize()
            .expect("body");
        assert_eq!(end, (false,));
        assert!(sleeper.join().expect("sleeper"), "released before the delay max");
    });
}

#[test]
fn a_locked_hint_change_arrives_as_properties_changed() {
    let fake = FakeLogind::start().expect("fake");
    let conn = client(&fake);
    let own = properties(&fake, &conn, OWN_SESSION);
    let mut changes = fake
        .block_on(own.receive_properties_changed())
        .expect("subscribe PropertiesChanged");

    fake.set_locked_hint(OWN_SESSION, true).expect("set LockedHint");
    let signal = next(&fake, &mut changes, "PropertiesChanged");
    let args = signal.args().expect("args");
    assert_eq!(args.interface_name().as_str(), SESSION_IFACE);
    assert_eq!(args.changed_properties().get("LockedHint"), Some(&true.into()));
    assert!(args.invalidated_properties().is_empty());

    fake.invalidate_locked_hint(OWN_SESSION, false)
        .expect("invalidate LockedHint");
    let signal = next(&fake, &mut changes, "PropertiesChanged (invalidated)");
    let args = signal.args().expect("args");
    assert!(args.changed_properties().is_empty());
    assert_eq!(args.invalidated_properties().as_ref(), ["LockedHint"]);
    let iface = InterfaceName::try_from(SESSION_IFACE).expect("iface");
    let value: OwnedVariant = fake.block_on(own.get(iface, "LockedHint")).expect("Get LockedHint");
    assert!(!bool::try_from(value).expect("bool"));

    // A screen lock on an already-locked session is a fresh false -> true edge.
    fake.set_locked_hint(OWN_SESSION, true).expect("lock");
    next(&fake, &mut changes, "PropertiesChanged (lock)");
    fake.screen_lock(OWN_SESSION).expect("screen lock");
    let hints: Vec<Option<bool>> = (0..2)
        .map(|_| {
            let signal = next(&fake, &mut changes, "PropertiesChanged (screen lock)");
            let args = signal.args().expect("args");
            args.changed_properties()
                .get("LockedHint")
                .map(|value| bool::try_from(value.clone()).expect("bool"))
        })
        .collect();
    assert_eq!(hints, [Some(false), Some(true)]);
}

#[test]
fn lock_signals_and_late_sessions_are_independent_controls() {
    let fake = FakeLogind::start().expect("fake");
    let conn = client(&fake);
    let manager = manager(&fake, &conn);
    let mut new_sessions = fake
        .block_on(manager.receive_signal("SessionNew"))
        .expect("subscribe SessionNew");
    let mut other_locks = fake
        .block_on(session(&fake, &conn, OTHER_SESSION).receive_signal("Lock"))
        .expect("subscribe Lock");

    fake.lock_signal(OTHER_SESSION).expect("Lock");
    next(&fake, &mut other_locks, "Lock on the other uid's session");
    assert!(!fake.locked_hint(OTHER_SESSION), "Lock leaves LockedHint alone");

    let late = fake.add_session(fake.uid()).expect("add a session");
    let announced: (String, OwnedObjectPath) = next(&fake, &mut new_sessions, "SessionNew")
        .body()
        .deserialize()
        .expect("body");
    assert_eq!(
        (announced.0.as_str(), announced.1.to_string()),
        (late.as_str(), session_path(&late))
    );
    let user: (u32, OwnedObjectPath) = fake
        .block_on(session(&fake, &conn, &late).get_property("User"))
        .expect("User of the late session");
    assert_eq!(user.0, fake.uid());
    let mut late_locks = fake
        .block_on(session(&fake, &conn, &late).receive_signal("Lock"))
        .expect("subscribe Lock");
    fake.lock_signal(&late).expect("Lock the late session");
    next(&fake, &mut late_locks, "Lock on the late session");
}

#[test]
fn the_name_is_released_and_taken_with_the_bus_alive_and_the_bus_can_die() {
    let mut fake = FakeLogind::start().expect("fake");
    let conn = client(&fake);
    let bus = fake.block_on(fdo::DBusProxy::new(&conn)).expect("bus proxy");
    let mut owners = fake
        .block_on(bus.receive_name_owner_changed_with_args(&[(0, LOGIN1)]))
        .expect("subscribe NameOwnerChanged");

    fake.release_name().expect("release");
    let lost = next(&fake, &mut owners, "NameOwnerChanged (lost)");
    let args = lost.args().expect("args");
    assert!(args.new_owner().is_none(), "released: {:?}", args.new_owner());
    let gone = fake.block_on(Proxy::new(&conn, LOGIN1, MANAGER_PATH, MANAGER_IFACE));
    let no_owner = fake.block_on(gone.expect("proxy").get_property::<u64>("InhibitDelayMaxUSec"));
    assert!(no_owner.is_err(), "no one owns login1 now: {no_owner:?}");

    fake.take_name().expect("take");
    let back = next(&fake, &mut owners, "NameOwnerChanged (taken)");
    assert!(back.args().expect("args").new_owner().is_some());
    let delay: u64 = fake
        .block_on(manager(&fake, &conn).get_property("InhibitDelayMaxUSec"))
        .expect("answers again");
    assert!(delay > 0);

    let address = fake.address().to_string();
    fake.kill_bus();
    let dead = fake.block_on(async { connection::Builder::address(address.as_str()).build().await });
    assert!(dead.is_err(), "a killed bus takes no connection");
}

#[test]
fn every_env_command_points_the_system_bus_at_its_fake() {
    let env = Env::new();
    let out = env
        .command("printenv")
        .arg("DBUS_SYSTEM_BUS_ADDRESS")
        .output()
        .expect("printenv");
    assert!(out.status.success());
    assert_eq!(text(&out.stdout).trim(), env.logind().address());
    assert!(
        env.logind().address().starts_with("unix:path="),
        "{}",
        env.logind().address()
    );
}

/// Run [`system_bus_probe`] in a child of this test binary with `DBUS_SYSTEM_BUS_ADDRESS` set to
/// `address`, so the variable is read the way the daemon reads it (`Connection::system`) without
/// changing this process's environment.
fn probe(address: &str) -> (bool, String) {
    let out = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "system_bus_probe",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("DBUS_SYSTEM_BUS_ADDRESS", address)
        .output()
        .expect("spawn the probe");
    (
        out.status.success(),
        format!("{}{}", text(&out.stdout), text(&out.stderr)),
    )
}

#[test]
fn a_bogus_system_bus_address_fails_to_connect_instead_of_reaching_the_host_bus() {
    let fake = FakeLogind::start().expect("fake");
    let (ok, output) = probe(fake.address());
    assert!(ok, "the probe could not reach the fake: {output}");
    let want = format!("probe: InhibitDelayMaxUSec {}", DEFAULT_INHIBIT_DELAY_MAX.as_micros());
    assert!(output.contains(&want), "{output}");

    let dir = tempfile::tempdir().expect("tempdir");
    let bogus = format!("unix:path={}", dir.path().join("no-such-bus").display());
    let (ok, output) = probe(&bogus);
    assert!(!ok, "a bogus address connected somewhere: {output}");
    assert!(output.contains("probe: no connection:"), "{output}");
    assert!(!output.contains("probe: InhibitDelayMaxUSec"), "{output}");
}

/// Not a test of its own: [`probe`] runs it in a child process with `DBUS_SYSTEM_BUS_ADDRESS` set.
#[test]
#[ignore = "run in a child process by a_bogus_system_bus_address_fails_to_connect_instead_of_reaching_the_host_bus"]
fn system_bus_probe() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let conn = match Connection::system().await {
            Ok(conn) => conn,
            Err(err) => panic!("probe: no connection: {err}"),
        };
        let manager = Proxy::new(&conn, LOGIN1, MANAGER_PATH, MANAGER_IFACE)
            .await
            .expect("manager proxy");
        let delay: u64 = manager.get_property("InhibitDelayMaxUSec").await.expect("property");
        println!("probe: InhibitDelayMaxUSec {delay}");
    });
}
