//! lokr-daemon: socket server, KeyStore, hardening (Phase 3), `add` (Phase 4), checkouts and
//! their expiry (Phase 5), `merge` (Phase 6), the folder watchers (Phase 7), and the operand
//! matching `rm` and `get` share.

#![deny(clippy::unwrap_used)]

pub mod add;
pub mod checkout;
pub mod custody;
pub mod destination;
pub mod get;
pub mod harden;
pub mod idle;
pub mod instance;
pub mod keystore;
pub mod logind;
pub mod merge;
pub mod mv;
pub mod operation;
pub mod peer;
pub mod remove;
pub mod seams;
pub mod select;
pub mod server;
pub mod watch;
pub mod wipe;

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use eyre::{Context, Result};
use lokr_core::Config;
use lokr_ipc::IO_TIMEOUT;
use tokio::signal::unix::{SignalKind, signal};

use crate::checkout::Checkouts;
use crate::checkout::expiry;
use crate::instance::InstanceLock;
use crate::keystore::KeyStore;
use crate::peer::SoPeerCred;
use crate::seams::{AddSeams, WatchSeams};
use crate::server::{CHECKOUTS_DIR, Daemon};
use crate::watch::{WatchContext, Watchers};

/// How long shutdown waits, after its save, for the operations in flight before it freezes the
/// store. Well inside the unit's `TimeoutStopSec`.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(30);

/// Wait up to [`SHUTDOWN_DRAIN`] for the operations in flight. An expiry the scheduler already
/// dispatched registers its operation before it resolves its key; freezing under it would find no
/// key and discard the checkout, edits included. One that already holds its key copy is fine
/// either way, so a wait that ends busy only names it.
async fn drain_before_freeze() {
    log::debug!("run: waiting up to {SHUTDOWN_DRAIN:?} for the operations in flight before the freeze");
    match operation::wait_idle_until(Instant::now() + SHUTDOWN_DRAIN).await {
        operation::WaitOutcome::Idle => log::debug!("run: no operation in flight at shutdown"),
        operation::WaitOutcome::Busy(labels) => {
            for label in labels {
                log::warn!("run: {label} is still running at shutdown; it holds its own key copy");
            }
        }
        operation::WaitOutcome::Unanswered => {
            log::error!("run: the operation tracker did not answer by the shutdown drain deadline");
        }
    }
}

/// Run the daemon until SIGTERM, SIGINT or a lost logind. Order matters: harden and lock memory
/// before anything else, then the runtime dir, then the single-instance lock, and only then touch
/// the checkouts, the watchers, logind and the socket. The watchers start before the socket is
/// bound, so once a client can connect, every watch is registered and its startup scan done.
/// logind is connected (and the sleep inhibitor taken) before the socket is bound, and a failure
/// there is fatal, so no key is ever accepted unwatched. On SIGTERM or SIGINT the expiry scheduler
/// stops, the watchers stop (a batch in progress finishes), each checkout's edits are written back
/// with the keys in hand (best effort; the checkouts stay), the operations in flight get up to
/// [`SHUTDOWN_DRAIN`] to end, the store is frozen, and the socket is removed. A lost
/// logind takes the same path after its own save and freeze, and `run` returns its error, so the
/// process exits 1.
pub fn run(config: &Config) -> Result<()> {
    log::debug!("run: {} watch entries", config.watch.len());
    harden::harden()?;
    let memory = harden::lock_memory()?;
    let runtime_dir = lokr_core::runtime::runtime_dir()?;
    lokr_core::runtime::check_socket_len(&runtime_dir)?;
    let uid = nix::unistd::getuid().as_raw();
    instance::prepare_runtime_dir(&runtime_dir, uid)?;
    let instance = InstanceLock::acquire(&runtime_dir)?;
    instance::prepare_lock_dir(&runtime_dir, uid)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    let runtime_dir = runtime_dir
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", runtime_dir.display()))?;
    let clock = seams::clock_for_daemon();
    let checkouts = Checkouts::new(
        runtime_dir.join(CHECKOUTS_DIR),
        runtime_dir.clone(),
        uid,
        Arc::clone(&clock),
        config.checkout.default_duration,
    )
    .with_seams(seams::checkout_seams_for_daemon());
    let recovered = checkouts.recover()?;
    log::info!("run: {recovered} checkouts picked up from an earlier daemon");
    let cleared = merge::clear_stale_staging(&runtime_dir, uid)?;
    log::info!("run: {cleared} stale merge staging entries removed");
    let daemon = Daemon::new(
        KeyStore::default().with_clock(clock),
        uid,
        Box::new(SoPeerCred),
        IO_TIMEOUT,
        runtime_dir.clone(),
        memory,
    )
    .with_add_seams(AddSeams::for_daemon())
    .with_unlock_seam(seams::unlock_seam_for_daemon())
    .with_checkouts(checkouts);
    // Every watch is registered and scanned before the socket answers.
    let watchers = Watchers::start(
        &config.watch,
        &WatchContext {
            keys: Arc::clone(daemon.keys()),
            runtime_dir,
            add_seams: Arc::new(AddSeams::for_daemon()),
            seams: WatchSeams::for_daemon(),
        },
    );
    let daemon = Arc::new(daemon.with_watchers(watchers));
    let watch = runtime
        .block_on(logind::Watch::connect(uid))
        .context("lokr-daemon does not start without logind: it drops every key on sleep and screen lock")?;
    let listener = instance.bind_socket()?;
    listener
        .set_nonblocking(true)
        .context("cannot make the socket non-blocking")?;
    let served = runtime.block_on(async {
        let scheduler = tokio::spawn(expiry::run_scheduler(
            Arc::clone(daemon.keys()),
            Arc::clone(daemon.checkouts()),
        ));
        let idle = tokio::spawn(idle::run(
            Arc::clone(daemon.keys()),
            Arc::clone(daemon.checkouts()),
            config.keys.idle_timeout,
        ));
        let listener = tokio::net::UnixListener::from_std(listener).context("cannot register the socket")?;
        let mut term = signal(SignalKind::terminate()).context("cannot install the SIGTERM handler")?;
        let mut int = signal(SignalKind::interrupt()).context("cannot install the SIGINT handler")?;
        let mut logind = tokio::spawn(watch.run(Arc::clone(daemon.keys()), Arc::clone(daemon.checkouts())));
        let shutdown = async {
            tokio::select! {
                _ = term.recv() => {
                    log::info!("run: SIGTERM");
                    None
                }
                _ = int.recv() => {
                    log::info!("run: SIGINT");
                    None
                }
                lost = &mut logind => Some(match lost {
                    Ok(Err(e)) => e,
                    Ok(Ok(never)) => match never {},
                    Err(e) => eyre::eyre!("the logind task failed: {e}"),
                }),
            }
        };
        let served = server::serve(Arc::clone(&daemon), listener, shutdown).await;
        scheduler.abort();
        idle.abort();
        let watchers = Arc::clone(daemon.watchers());
        if let Err(e) = tokio::task::spawn_blocking(move || watchers.shutdown()).await {
            log::error!("run: stopping the watchers failed: {e}");
        }
        let (keys, checkouts) = (Arc::clone(daemon.keys()), Arc::clone(daemon.checkouts()));
        if let Err(e) = tokio::task::spawn_blocking(move || expiry::save_live(&keys, &checkouts, "shutdown")).await {
            log::error!("run: the shutdown save failed: {e}");
        }
        drain_before_freeze().await;
        // The sleep watch stays up through the save, so a sleep during it still freezes the store.
        // `Watch::run` moved the inhibitor fd into a spawned sleep task that `abort()` only
        // detaches: freeze first so no key is in the store when that fd can close.
        daemon.keys().lock().unwrap_or_else(PoisonError::into_inner).freeze();
        logind.abort();
        match served {
            Ok(None) => Ok(()),
            Ok(Some(lost)) => Err(lost),
            Err(e) => Err(e),
        }
    });
    let removed = instance.remove_socket();
    served.and(removed)
}
