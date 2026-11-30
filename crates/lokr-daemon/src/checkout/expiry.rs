//! The expiry scheduler and the shutdown save.
//!
//! One task ticks at most every [`TICK`] (sooner when the next deadline is nearer, and at once
//! when a checkout is added) and compares the clock with
//! each manifest's `expires-at`. Wall-clock time, not a monotonic timer: a deadline that passed
//! during suspend fires right after resume. Each due checkout expires on a blocking worker.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use eyre::Result;

use super::{Attempt, Checkouts, ERROR_RETRY, SettleMode, Settled};
use crate::custody::{self, KeyResolution};
use crate::keystore::KeyStore;
use crate::operation::Operation;

/// The longest the scheduler sleeps while checkouts exist.
pub const TICK: Duration = Duration::from_secs(1);

/// Run expiries until the task is aborted.
pub async fn run_scheduler(keys: Arc<Mutex<KeyStore>>, checkouts: Arc<Checkouts>) {
    log::debug!("run_scheduler: started");
    loop {
        let (due, next) = match checkouts.take_due() {
            Ok(found) => found,
            Err(e) => {
                log::error!("run_scheduler: {e:#}");
                (Vec::new(), None)
            }
        };
        for id in due {
            let keys = Arc::clone(&keys);
            let checkouts = Arc::clone(&checkouts);
            tokio::task::spawn_blocking(move || expire(&keys, &checkouts, &id));
        }
        let idle = checkouts.is_empty().unwrap_or(false);
        let wait = next
            .and_then(|at| at.duration_since(checkouts.now()).ok())
            .map_or(TICK, |left| left.min(TICK));
        if idle {
            checkouts.woken().notified().await;
        } else {
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = checkouts.woken().notified() => {}
            }
        }
    }
}

/// Expire checkout `id`: with a key, write back and remove it. With no key cached, or a settle
/// that fails, discard it: the dir goes, edits included, and an error names how many were lost.
/// No plaintext outlives its expiry. Expiry never prunes ([`SettleMode::Finish`]): what the
/// checkout lost stays in the archive. A discard that fails is retried after [`ERROR_RETRY`].
pub fn expire(keys: &Mutex<KeyStore>, checkouts: &Checkouts, id: &str) {
    Operation::run(|| expire_in_operation(keys, checkouts, id));
}

fn expire_in_operation(keys: &Mutex<KeyStore>, checkouts: &Checkouts, id: &str) {
    let attempt = match expire_once(keys, checkouts, id) {
        Ok(()) => Attempt::Done,
        Err(e) => {
            log::error!("expire: checkout {id} is kept and its discard retries in {ERROR_RETRY:?}: {e:#}");
            Attempt::Failed
        }
    };
    if let Err(e) = checkouts.attempt_done(id, attempt) {
        log::error!("expire: checkout {id}: {e:#}");
    }
}

fn expire_once(keys: &Mutex<KeyStore>, checkouts: &Checkouts, id: &str) -> Result<()> {
    let super::Lookup::Live { archive } = checkouts.lookup(id)? else {
        return Ok(());
    };
    log::info!("expire: checkout {id} of {}", archive.display());
    let why = match custody::resolve_key(keys, &archive) {
        Ok(KeyResolution::Ready(key)) => match checkouts.settle(id, Some(&key), SettleMode::Finish) {
            Ok(Settled::CheckedIn {
                written,
                saved_as,
                deleted,
                deleted_unknown,
                ..
            }) => {
                log::info!(
                    "expire: checkout {id} done, {written} files written back, {} kept both, {} deleted in the checkout kept in the archive{}",
                    saved_as.len(),
                    deleted.len(),
                    if deleted_unknown {
                        " (lokr removed files from it itself, so it named none)"
                    } else {
                        ""
                    }
                );
                return Ok(());
            }
            Ok(Settled::Gone | Settled::Saved { .. }) => return Ok(()),
            Ok(Settled::NoKey { .. }) => "no key".to_string(),
            Err(e) => format!("{e:#}"),
        },
        Ok(KeyResolution::NeedPassword { .. }) => format!("no key for {}", archive.display()),
        Err(e) => format!("{e:#}"),
    };
    let lost = checkouts.discard(id)?;
    log::error!(
        "expire: checkout {id} of {} could not be written back ({why}); deleted it, {lost} edited or new files lost",
        archive.display()
    );
    Ok(())
}

/// SIGTERM: write back each checkout's edited and new files with the keys in hand, and keep the
/// checkout. Never prunes ([`SettleMode::SaveOnly`]). Best effort: a checkout whose key is not cached keeps its edits on tmpfs only.
pub fn save_on_shutdown(keys: &Mutex<KeyStore>, checkouts: &Checkouts) {
    Operation::run(|| save_in_operation(keys, checkouts));
}

fn save_in_operation(keys: &Mutex<KeyStore>, checkouts: &Checkouts) {
    let ids = match checkouts.live_ids() {
        Ok(ids) => ids,
        Err(e) => {
            log::error!("save_on_shutdown: {e:#}");
            return;
        }
    };
    log::info!("save_on_shutdown: {} checkouts", ids.len());
    for id in ids {
        if let Err(e) = save_one(keys, checkouts, &id) {
            log::error!("save_on_shutdown: checkout {id}: edits not saved: {e:#}");
        }
    }
}

fn save_one(keys: &Mutex<KeyStore>, checkouts: &Checkouts, id: &str) -> Result<()> {
    let super::Lookup::Live { archive } = checkouts.lookup(id)? else {
        return Ok(());
    };
    let key = match custody::resolve_key(keys, &archive)? {
        KeyResolution::Ready(key) => Some(key),
        KeyResolution::NeedPassword { .. } => None,
    };
    match checkouts.settle(id, key.as_ref(), SettleMode::SaveOnly)? {
        Settled::NoKey { unsaved } => log::error!(
            "save_on_shutdown: checkout {id}: no key for {}; {unsaved} edited or new files stay on tmpfs only, and are deleted at expiry unless the key is cached by then",
            archive.display()
        ),
        Settled::Saved { written } => log::info!("save_on_shutdown: checkout {id}: {written} files written back"),
        Settled::CheckedIn { .. } | Settled::Gone => {}
    }
    Ok(())
}
