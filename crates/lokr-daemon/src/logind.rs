//! Drop every key when the machine sleeps and when the user's screen locks (G2), by watching
//! logind (`org.freedesktop.login1`) on the system bus.
//!
//! - Startup ([`Watch::connect`]): subscribe first, then read `InhibitDelayMaxUSec` and take a
//!   `sleep` delay inhibitor. Any failure is fatal, before the socket binds, so no key is ever
//!   accepted unwatched (D4).
//! - `PrepareForSleep(true)`: save every live checkout on a worker; at the save's end or at the
//!   delay max minus [`FREEZE_MARGIN`], whichever is first, [`KeyStore::freeze`]; wait for the
//!   operations in flight until the delay max minus [`RELEASE_MARGIN`], naming each one still
//!   running at error; then close the inhibitor fd, so the sleep proceeds (D3).
//! - `PrepareForSleep(false)`: [`KeyStore::thaw`] and take the inhibitor again.
//! - A screen lock of a session whose `User` uid is the daemon's: `LockedHint` true in a
//!   `PropertiesChanged`, `LockedHint` invalidated and a `Get` that reads true, or `Session.Lock`.
//!   Save every live checkout, then `lock_all`; no deadline. `User` is read per signal, and the
//!   subscription is a path namespace, so sessions created after startup count. Other uids'
//!   sessions are ignored. A session that cannot be read (no `User`, no `LockedHint`) counts as
//!   ours, at error: a lock the daemon cannot attribute fails closed (D1).
//! - Lost logind: a signal stream ends or errors, a `NameOwnerChanged` body cannot be decoded, or
//!   a `NameOwnerChanged` whose old owner is the resolved logind unique name shows that owner
//!   gone (a restarted logind on a live bus has dropped the inhibitor without ending the stream).
//!   Any other `NameOwnerChanged` is logged at debug and changes nothing. Save, freeze, and
//!   [`Watch::run`] returns the error, which shuts the daemon down with exit 1; `Restart=always`
//!   brings it back once logind answers.
//!
//! Senders: a match rule filters broadcasts only, and any client may send a unicast signal to
//! the daemon's unique name past it. So [`Watch::connect`] resolves logind's unique name
//! (`GetNameOwner`, after subscribing, so a loss of that owner from then on arrives as a
//! `NameOwnerChanged` whose old owner is it, which is fatal), and [`Watch::run`] drops, at warn,
//! any logind-interface signal from another sender and any `NameOwnerChanged` not from the bus
//! itself. A spoofed signal does nothing.
//!
//! Known limit: if logind's connection releases and re-takes the name before `GetNameOwner`
//! answers, the resolved owner is still that connection, so `old == ours` holds on its next loss
//! and the daemon still exits 1 then. A real logind restart gets a new unique name; only the test
//! fake re-takes the name on the same connection.

use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use eyre::{Context, Result, eyre};
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use zbus::message::Type;
use zbus::names::OwnedUniqueName;
use zbus::proxy::CacheProperties;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, Proxy, fdo};

use crate::checkout::Checkouts;
use crate::checkout::expiry::{Pending, save_live, save_live_tracked};
use crate::custody::lock_keys;
use crate::keystore::KeyStore;
use crate::operation;

pub const LOGIN1: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const SESSIONS_NAMESPACE: &str = "/org/freedesktop/login1/session";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const BUS_NAME: &str = "org.freedesktop.DBus";

/// Keys are frozen this long before the delay max at the latest, whatever the save is doing (D3).
pub const FREEZE_MARGIN: Duration = Duration::from_secs(5);
/// The inhibitor is released this long before the delay max at the latest, whatever is still
/// running (D3).
pub const RELEASE_MARGIN: Duration = Duration::from_secs(1);

/// What the inhibitor tells logind.
const WHO: &str = "lokr";
const WHY: &str = "drop cached keys";

/// A live subscription to logind with the sleep delay inhibitor held.
pub struct Watch {
    conn: Connection,
    /// logind's unique name, resolved at connect: the only sender a logind signal is taken from.
    logind: OwnedUniqueName,
    manager: Proxy<'static>,
    uid: u32,
    delay_max: Duration,
    inhibitor: Option<zbus::OwnedFd>,
    sleeps: MessageStream,
    hints: MessageStream,
    locks: MessageStream,
    owners: MessageStream,
}

impl Watch {
    /// Connect to logind for the user `uid`: subscribe, read the delay max, take the inhibitor.
    /// Fatal on any error.
    pub async fn connect(uid: u32) -> Result<Self> {
        log::debug!("logind: connect for uid {uid}");
        let conn = Connection::system()
            .await
            .context("cannot connect to the system bus to reach logind (org.freedesktop.login1)")?;
        let owners = subscribe(
            &conn,
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(BUS_NAME)
                .interface(BUS_NAME)
                .member("NameOwnerChanged")
                .arg(0, LOGIN1),
        )
        .await?;
        let sleeps = subscribe(
            &conn,
            signal_rule()
                .path(MANAGER_PATH)
                .interface(MANAGER_IFACE)
                .member("PrepareForSleep"),
        )
        .await?;
        let hints = subscribe(
            &conn,
            signal_rule()
                .path_namespace(SESSIONS_NAMESPACE)
                .interface(PROPERTIES_IFACE)
                .member("PropertiesChanged"),
        )
        .await?;
        let locks = subscribe(
            &conn,
            signal_rule()
                .path_namespace(SESSIONS_NAMESPACE)
                .interface(SESSION_IFACE)
                .member("Lock"),
        )
        .await?;
        let logind = fdo::DBusProxy::new(&conn)
            .await
            .context("cannot reach the bus driver (org.freedesktop.DBus)")?
            .get_name_owner(LOGIN1.try_into().context("logind's bus name")?)
            .await
            .context("logind (org.freedesktop.login1) has no owner on the system bus")?;
        log::debug!("logind: org.freedesktop.login1 is {logind}");
        let manager = proxy(&conn, MANAGER_PATH.to_string(), MANAGER_IFACE).await?;
        let usec: u64 = manager
            .get_property("InhibitDelayMaxUSec")
            .await
            .context("logind (org.freedesktop.login1) does not answer: cannot read InhibitDelayMaxUSec")?;
        let delay_max = Duration::from_micros(usec);
        let inhibitor = inhibit(&manager).await?;
        log::info!("logind: watching sleep and screen lock for uid {uid}; sleep delay max {delay_max:?}");
        Ok(Self {
            conn,
            logind,
            manager,
            uid,
            delay_max,
            inhibitor: Some(inhibitor),
            sleeps,
            hints,
            locks,
            owners,
        })
    }

    /// logind's `InhibitDelayMaxUSec`, read at startup.
    pub fn delay_max(&self) -> Duration {
        self.delay_max
    }

    /// Handle logind's signals until the connection is lost; then save, freeze, and return why.
    pub async fn run(mut self, keys: Arc<Mutex<KeyStore>>, checkouts: Arc<Checkouts>) -> Result<Infallible> {
        let mut sleeping: Option<JoinHandle<()>> = None;
        let lost = loop {
            tokio::select! {
                next = self.sleeps.next() => match next {
                    Some(Ok(msg)) if !self.sent_by_logind(&msg) => {}
                    Some(Ok(msg)) => match msg.body().deserialize::<(bool,)>() {
                        Ok((true,)) => {
                            if sleeping.as_ref().is_some_and(|task| !task.is_finished()) {
                                log::warn!("logind: PrepareForSleep(true) while a sleep is in progress; ignored");
                                continue;
                            }
                            let fd = self.inhibitor.take();
                            if fd.is_none() {
                                log::error!("logind: PrepareForSleep(true) with no inhibitor held");
                            }
                            sleeping = Some(tokio::spawn(sleep_sequence(
                                Arc::clone(&keys),
                                Arc::clone(&checkouts),
                                fd,
                                self.delay_max,
                            )));
                        }
                        Ok((false,)) => {
                            if let Some(task) = sleeping.take() {
                                task.abort();
                            }
                            keys.lock().unwrap_or_else(PoisonError::into_inner).thaw();
                            log::info!("logind: woke up; taking the sleep inhibitor again");
                            match inhibit(&self.manager).await {
                                Ok(fd) => self.inhibitor = Some(fd),
                                Err(e) => break e,
                            }
                        }
                        Err(e) => log::warn!("logind: a PrepareForSleep signal with a bad body: {e}"),
                    },
                    Some(Err(e)) => break eyre!(e).wrap_err("the logind PrepareForSleep stream failed"),
                    None => break eyre!("the logind PrepareForSleep stream ended"),
                },
                next = self.hints.next() => match next {
                    Some(Ok(msg)) if !self.sent_by_logind(&msg) => {}
                    Some(Ok(msg)) => self.on_properties_changed(&msg, &keys, &checkouts),
                    Some(Err(e)) => break eyre!(e).wrap_err("the logind session property stream failed"),
                    None => break eyre!("the logind session property stream ended"),
                },
                next = self.locks.next() => match next {
                    Some(Ok(msg)) if !self.sent_by_logind(&msg) => {}
                    Some(Ok(msg)) => match msg.header().path() {
                        Some(path) => self.spawn_session_check(path.to_string(), "Lock", false, &keys, &checkouts),
                        None => log::warn!("logind: a Session.Lock signal with no path"),
                    },
                    Some(Err(e)) => break eyre!(e).wrap_err("the logind Session.Lock stream failed"),
                    None => break eyre!("the logind Session.Lock stream ended"),
                },
                next = self.owners.next() => match next {
                    Some(Ok(msg)) if !sent_by(&msg, BUS_NAME) => {}
                    Some(Ok(msg)) => match msg.body().deserialize::<(String, String, String)>() {
                        Ok((name, old, new)) if owner_lost(&old, self.logind.as_str()) => {
                            break eyre!("{name} lost or changed its bus owner ({old} -> {new:?}): logind stopped or restarted");
                        }
                        Ok((name, old, new)) => {
                            log::debug!("logind: NameOwnerChanged for {name} ({old:?} -> {new:?}) is not the loss of {}", self.logind.as_str());
                        }
                        Err(e) => break eyre!(e).wrap_err("the bus NameOwnerChanged signal had a bad body"),
                    },
                    Some(Err(e)) => break eyre!(e).wrap_err("the bus NameOwnerChanged stream failed"),
                    None => break eyre!("the bus NameOwnerChanged stream ended"),
                },
            }
        };
        log::error!("logind: lost: {lost:#}; saving checkouts, dropping every key, shutting down");
        let (save_keys, save_checkouts) = (Arc::clone(&keys), Arc::clone(&checkouts));
        let saved = tokio::task::spawn_blocking(move || {
            save_live(&save_keys, &save_checkouts, "lost logind");
            save_keys.lock().unwrap_or_else(PoisonError::into_inner).freeze();
        })
        .await;
        if let Err(e) = saved {
            log::error!("logind: the save after losing logind failed: {e}");
            keys.lock().unwrap_or_else(PoisonError::into_inner).freeze();
        }
        Err(lost.wrap_err("lost the connection to logind"))
    }

    /// Whether `msg` came from logind's unique name; a signal from any other sender is a spoof,
    /// logged at warn.
    fn sent_by_logind(&self, msg: &Message) -> bool {
        sent_by(msg, self.logind.as_str())
    }

    /// `PropertiesChanged` on a session: a screen lock when `LockedHint` changed to true, or was
    /// invalidated and reads true.
    fn on_properties_changed(&self, msg: &Message, keys: &Arc<Mutex<KeyStore>>, checkouts: &Arc<Checkouts>) {
        let Some(signal) = fdo::PropertiesChanged::from_message(msg.clone()) else {
            return;
        };
        let args = match signal.args() {
            Ok(args) => args,
            Err(e) => {
                log::warn!("logind: a PropertiesChanged signal with a bad body: {e}");
                return;
            }
        };
        if args.interface_name().as_str() != SESSION_IFACE {
            return;
        }
        let Some(path) = msg.header().path().map(ToString::to_string) else {
            return;
        };
        match args.changed_properties().get("LockedHint") {
            Some(value) => match bool::try_from(value) {
                Ok(true) => self.spawn_session_check(path, "LockedHint", false, keys, checkouts),
                Ok(false) => log::debug!("logind: {path} LockedHint false"),
                Err(e) => log::warn!("logind: {path} LockedHint is not a bool: {e}"),
            },
            None if args.invalidated_properties().contains(&"LockedHint") => {
                self.spawn_session_check(path, "LockedHint (invalidated)", true, keys, checkouts);
            }
            None => {}
        }
    }

    /// Check, off the event loop, that the session at `path` is the daemon user's (and, when
    /// `read_hint`, that its `LockedHint` reads true), then save and drop every key.
    fn spawn_session_check(
        &self,
        path: String,
        what: &'static str,
        read_hint: bool,
        keys: &Arc<Mutex<KeyStore>>,
        checkouts: &Arc<Checkouts>,
    ) {
        let (conn, uid) = (self.conn.clone(), self.uid);
        let (keys, checkouts) = (Arc::clone(keys), Arc::clone(checkouts));
        tokio::spawn(async move {
            match session_locked_by(&conn, &path, read_hint).await {
                Ok(None) => log::debug!("logind: {what} on {path}: LockedHint reads false"),
                Ok(Some(owner)) if owner != uid => {
                    log::debug!("logind: {what} on {path} of uid {owner}, not {uid}; ignored");
                }
                Ok(Some(_)) => {
                    log::info!("logind: screen lock ({what} on {path}); saving checkouts, then dropping every key");
                    let done = tokio::task::spawn_blocking(move || screen_lock(&keys, &checkouts)).await;
                    if let Err(e) = done {
                        log::error!("logind: the screen-lock save failed: {e}");
                    }
                }
                Err(e) => {
                    log::error!(
                        "logind: {what} on {path}: cannot read the session: {e:#}; treating it as ours, saving checkouts, then dropping every key"
                    );
                    let done = tokio::task::spawn_blocking(move || screen_lock(&keys, &checkouts)).await;
                    if let Err(e) = done {
                        log::error!("logind: the screen-lock save failed: {e}");
                    }
                }
            }
        });
    }
}

/// Whether `msg`'s header sender is `expected`. Logs a mismatch at warn: the bus stamps the
/// sender, so a mismatch is another client's unicast signal.
fn sent_by(msg: &Message, expected: &str) -> bool {
    let header = msg.header();
    let sender = header.sender().map(|name| name.as_str());
    if sender == Some(expected) {
        return true;
    }
    log::warn!(
        "logind: dropped a spoofed {}.{} from {}, not {expected}",
        header.interface().map_or("?", |iface| iface.as_str()),
        header.member().map_or("?", |member| member.as_str()),
        sender.unwrap_or("no sender")
    );
    false
}

/// A screen lock: save every live checkout, then drop every key. No deadline.
fn screen_lock(keys: &Mutex<KeyStore>, checkouts: &Checkouts) {
    save_live(keys, checkouts, "screen lock");
    match lock_keys(keys) {
        Ok(mut store) => {
            let dropped = store.lock_all();
            log::info!("logind: screen lock dropped {} keys", dropped.len());
        }
        Err(e) => log::error!("logind: screen lock: {e:#}"),
    }
}

/// The uid owning the session at `path`, or `None` when `read_hint` and its `LockedHint` reads
/// false.
async fn session_locked_by(conn: &Connection, path: &str, read_hint: bool) -> Result<Option<u32>> {
    let session = proxy(conn, path.to_string(), SESSION_IFACE).await?;
    if read_hint {
        let locked: bool = session.get_property("LockedHint").await.context("Get LockedHint")?;
        if !locked {
            return Ok(None);
        }
    }
    let (uid, _): (u32, OwnedObjectPath) = session.get_property("User").await.context("Get User")?;
    Ok(Some(uid))
}

/// Before a sleep: save, freeze at the save's end or the freeze deadline, wait for the
/// operations in flight until the release deadline, name each checkout the save has not reached,
/// then release the inhibitor.
async fn sleep_sequence(
    keys: Arc<Mutex<KeyStore>>,
    checkouts: Arc<Checkouts>,
    inhibitor: Option<zbus::OwnedFd>,
    delay_max: Duration,
) {
    let (freeze_after, release_after) = deadlines(delay_max);
    let entered = Instant::now();
    let (freeze_at, release_at) = (entered + freeze_after, entered + release_after);
    log::info!(
        "logind: going to sleep; saving checkouts, keys drop within {freeze_after:?}, the inhibitor goes within {release_after:?}"
    );
    // Filled before the save is spawned: a saturated blocking pool cannot leave it empty.
    let pending = Pending::default();
    let listed = checkouts.live_ids().map(|ids| pending.fill(ids));
    let (save_keys, save_checkouts, save_pending) = (Arc::clone(&keys), Arc::clone(&checkouts), pending.clone());
    let save =
        tokio::task::spawn_blocking(move || save_live_tracked(&save_keys, &save_checkouts, "sleep", &save_pending));
    let freeze = || keys.lock().unwrap_or_else(PoisonError::into_inner).freeze();
    tokio::select! {
        saved = save => {
            match saved {
                Ok(unsaved) if unsaved.is_empty() => log::info!("logind: sleep save done"),
                Ok(unsaved) => log::error!("logind: sleep save done; checkouts with edits on tmpfs only: {}", unsaved.join(", ")),
                Err(e) => log::error!("logind: the sleep save failed: {e}"),
            }
            freeze();
        },
        () = tokio::time::sleep_until(freeze_at.into()) => {
            log::error!("logind: the sleep save is still running after {freeze_after:?}; dropping every key anyway");
            freeze();
            match &listed {
                Ok(()) => log_unsaved(&pending),
                Err(e) => log::error!("logind: unsaved at sleep: unknown (cannot list checkouts: {e:#})"),
            }
        }
    }
    match operation::wait_idle_until(release_at).await {
        operation::WaitOutcome::Idle => log::debug!("logind: no operation in flight"),
        operation::WaitOutcome::Busy(labels) => {
            for label in labels {
                log::error!(
                    "logind: {label} is still running as the machine sleeps; it holds its own key copy into sleep"
                );
            }
        }
        operation::WaitOutcome::Unanswered => {
            log::error!("logind: the operation tracker did not answer by the release deadline");
        }
    }
    log_unsaved(&pending);
    drop(inhibitor);
    log::info!("logind: sleep inhibitor released");
}

/// Name at error each checkout the sleep save has not settled: its edits, if any, stay on tmpfs.
fn log_unsaved(pending: &Pending) {
    for id in pending.left() {
        log::error!("logind: unsaved at sleep: checkout {id}");
    }
}

/// From `PrepareForSleep(true)`: how long until the freeze at the latest, and until the inhibitor
/// is released at the latest. A delay max shorter than a margin makes that step immediate.
pub fn deadlines(delay_max: Duration) -> (Duration, Duration) {
    (
        delay_max.saturating_sub(FREEZE_MARGIN),
        delay_max.saturating_sub(RELEASE_MARGIN),
    )
}

/// Whether a `NameOwnerChanged` whose old owner is `old` is the loss of the resolved logind
/// unique name `ours`. Unique names are never reused on a bus, so every later loss of the resolved
/// owner has `old == ours`; a change from an empty old owner (the name appearing) or from another
/// owner is not ours.
fn owner_lost(old: &str, ours: &str) -> bool {
    old == ours
}

fn signal_rule() -> zbus::match_rule::Builder<'static> {
    MatchRule::builder().msg_type(Type::Signal).sender(LOGIN1)
}

async fn subscribe(conn: &Connection, rule: zbus::match_rule::Builder<'static>) -> Result<MessageStream> {
    let rule = rule.build().context("building a logind match rule")?;
    let shown = rule.to_string();
    MessageStream::for_match_rule(rule, conn, None)
        .await
        .with_context(|| format!("cannot subscribe to logind signals ({shown})"))
}

/// A proxy that reads every property fresh: `LockedHint` and `User` are read per signal.
async fn proxy(conn: &Connection, path: String, iface: &'static str) -> Result<Proxy<'static>> {
    zbus::proxy::Builder::<Proxy<'static>>::new(conn)
        .destination(LOGIN1)
        .path(path.clone())
        .interface(iface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .with_context(|| format!("cannot build a logind proxy for {path}"))
}

async fn inhibit(manager: &Proxy<'static>) -> Result<zbus::OwnedFd> {
    let fd: zbus::OwnedFd = manager
        .call("Inhibit", &("sleep", WHO, WHY, "delay"))
        .await
        .context("logind refused the sleep delay inhibitor (Manager.Inhibit)")?;
    log::debug!("logind: sleep delay inhibitor taken");
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_resolved_owner_going_away_is_a_loss() {
        assert!(owner_lost(":1.42", ":1.42"));
    }

    #[test]
    fn another_owner_changing_is_not_a_loss() {
        assert!(!owner_lost(":1.7", ":1.42"));
    }

    #[test]
    fn the_name_appearing_from_no_owner_is_not_a_loss() {
        assert!(!owner_lost("", ":1.42"));
    }

    #[test]
    fn deadlines_are_the_delay_max_minus_five_and_one_seconds() {
        assert_eq!(
            deadlines(Duration::from_secs(30)),
            (Duration::from_secs(25), Duration::from_secs(29))
        );
    }

    #[test]
    fn a_delay_max_shorter_than_a_margin_makes_that_step_immediate() {
        assert_eq!(
            deadlines(Duration::from_secs(3)),
            (Duration::ZERO, Duration::from_secs(2))
        );
        assert_eq!(deadlines(Duration::ZERO), (Duration::ZERO, Duration::ZERO));
    }
}
