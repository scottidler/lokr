//! Idle expiry of cached keys. One task checks every [`TICK`] and drops each key unused for the
//! configured `keys.idle-timeout`. A key whose archive has a live checkout is kept: the checkout's
//! write-back at checkin or expiry needs it, and without it the expiry would delete the edits.
//! Wall-clock time, like checkout expiry, so the end-to-end tests can move it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eyre::Result;

use crate::checkout::Checkouts;
use crate::custody::lock_keys;
use crate::keystore::KeyStore;

/// How often the task looks for idle keys.
pub const TICK: Duration = Duration::from_secs(1);

/// Drop every idle key once. Returns the dropped identities.
pub fn expire_once(keys: &Mutex<KeyStore>, checkouts: &Checkouts, idle_timeout: Duration) -> Result<Vec<PathBuf>> {
    expire_once_with(keys, checkouts, idle_timeout, &|| {})
}

/// [`expire_once`] with a test seam: `before_lock` runs immediately before the key lock is taken.
/// The pin set is read under that lock, so a checkout that registers before the lock pins its key.
pub fn expire_once_with(
    keys: &Mutex<KeyStore>,
    checkouts: &Checkouts,
    idle_timeout: Duration,
    before_lock: &dyn Fn(),
) -> Result<Vec<PathBuf>> {
    before_lock();
    let mut store = lock_keys(keys)?;
    let pinned = checkouts.live_archives()?;
    let dropped = store.expire_idle(idle_timeout, &pinned);
    drop(store);
    for archive in &dropped {
        log::info!(
            "idle: dropped the key for {} after {} unused",
            archive.display(),
            humantime::format_duration(idle_timeout)
        );
    }
    Ok(dropped)
}

/// Run idle expiry until the task is aborted.
pub async fn run(keys: Arc<Mutex<KeyStore>>, checkouts: Arc<Checkouts>, idle_timeout: Duration) {
    log::debug!("idle::run: started, timeout {idle_timeout:?}");
    loop {
        if let Err(e) = expire_once(&keys, &checkouts, idle_timeout) {
            log::error!("idle: {e:#}");
        }
        tokio::time::sleep(TICK).await;
    }
}

#[cfg(test)]
mod tests;
