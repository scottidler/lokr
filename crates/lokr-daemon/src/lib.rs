//! lokr-daemon: socket server, KeyStore, hardening (Phase 3), `add` (Phase 4); checkouts and
//! watchers come in Phases 5 and 7.

#![deny(clippy::unwrap_used)]

pub mod add;
pub mod custody;
pub mod harden;
pub mod instance;
pub mod keystore;
pub mod peer;
pub mod seams;
pub mod server;

use std::sync::Arc;

use eyre::{Context, Result};
use lokr_core::Config;
use lokr_ipc::IO_TIMEOUT;
use tokio::signal::unix::{SignalKind, signal};

use crate::instance::InstanceLock;
use crate::keystore::KeyStore;
use crate::peer::SoPeerCred;
use crate::seams::AddSeams;
use crate::server::Daemon;

/// Run the daemon until SIGTERM or SIGINT. Order matters: harden before anything else, then the
/// runtime dir, then the single-instance lock, and only then touch the socket.
pub fn run(config: &Config) -> Result<()> {
    log::debug!("run: {} watch entries", config.watch.len());
    harden::harden()?;
    let runtime_dir = lokr_core::runtime::runtime_dir()?;
    let uid = nix::unistd::getuid().as_raw();
    instance::prepare_runtime_dir(&runtime_dir, uid)?;
    let instance = InstanceLock::acquire(&runtime_dir)?;
    let listener = instance.bind_socket()?;
    listener
        .set_nonblocking(true)
        .context("cannot make the socket non-blocking")?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    let runtime_dir = runtime_dir
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", runtime_dir.display()))?;
    let daemon = Daemon::new(KeyStore::default(), uid, Box::new(SoPeerCred), IO_TIMEOUT, runtime_dir)
        .with_add_seams(AddSeams::for_daemon());
    let daemon = Arc::new(daemon);
    let served = runtime.block_on(async {
        let listener = tokio::net::UnixListener::from_std(listener).context("cannot register the socket")?;
        let mut term = signal(SignalKind::terminate()).context("cannot install the SIGTERM handler")?;
        let mut int = signal(SignalKind::interrupt()).context("cannot install the SIGINT handler")?;
        let shutdown = async move {
            tokio::select! {
                _ = term.recv() => log::info!("run: SIGTERM"),
                _ = int.recv() => log::info!("run: SIGINT"),
            }
        };
        server::serve(daemon, listener, shutdown).await
    });
    let removed = instance.remove_socket();
    served.and(removed)
}
