//! The expiry scheduler and the live save (shutdown, screen lock, sleep).
//!
//! One task ticks at most every [`TICK`] (sooner when the next deadline is nearer, and at once
//! when a checkout is added) and compares the clock with
//! each manifest's `expires-at`. Wall-clock time, not a monotonic timer: a deadline that passed
//! during suspend fires right after resume. Each due checkout expires on a blocking worker.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
    Operation::run(format!("expiry of checkout {id}"), || {
        expire_in_operation(keys, checkouts, id)
    });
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
    if let Some(hook) = &checkouts.seams.before_expiry_key {
        hook(&archive)?;
    }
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

/// The checkout ids a live save has not settled yet: shared between the save and whoever must
/// name what it left behind (the sleep path, before it releases its inhibitor).
#[derive(Clone, Default)]
pub struct Pending(Arc<Mutex<BTreeSet<String>>>);

impl Pending {
    /// Make the set exactly `ids`.
    pub fn fill(&self, ids: impl IntoIterator<Item = String>) {
        *self.lock() = ids.into_iter().collect();
    }

    /// The ids not settled yet, in order.
    pub fn left(&self) -> Vec<String> {
        self.lock().iter().cloned().collect()
    }

    fn settle(&self, id: &str) {
        self.lock().remove(id);
    }

    fn lock(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Write back each live checkout's edited and new files with the keys in hand, and keep the
/// checkout: on SIGTERM, a screen lock, a sleep, or a lost logind (`why` names which, for the log).
/// Never prunes ([`SettleMode::SaveOnly`]). Best effort: a checkout whose key is not cached (a
/// frozen store has none) keeps its edits on tmpfs only. Returns the ids of the checkouts whose
/// edits were not saved, each logged at error.
pub fn save_live(keys: &Mutex<KeyStore>, checkouts: &Checkouts, why: &str) -> Vec<String> {
    save_live_tracked(keys, checkouts, why, &Pending::default())
}

/// [`save_live`], keeping `pending` to the ids it has not settled yet: set to the live ids when
/// the save lists them, and each id removed once its save returns (saved, unsaved or failed). A
/// save that cannot list the checkouts leaves `pending` as the caller filled it.
pub fn save_live_tracked(keys: &Mutex<KeyStore>, checkouts: &Checkouts, why: &str, pending: &Pending) -> Vec<String> {
    Operation::run(format!("save_live ({why})"), || {
        save_in_operation(keys, checkouts, why, pending)
    })
}

fn save_in_operation(keys: &Mutex<KeyStore>, checkouts: &Checkouts, why: &str, pending: &Pending) -> Vec<String> {
    let ids = match checkouts.live_ids() {
        Ok(ids) => ids,
        Err(e) => {
            log::error!("save_live ({why}): {e:#}");
            return Vec::new();
        }
    };
    pending.fill(ids.iter().cloned());
    log::info!("save_live ({why}): {} checkouts", ids.len());
    let mut unsaved = Vec::new();
    for id in ids {
        let saved = save_one(keys, checkouts, &id, why);
        pending.settle(&id);
        match saved {
            Ok(true) => {}
            Ok(false) => unsaved.push(id),
            Err(e) => {
                log::error!("save_live ({why}): checkout {id}: edits not saved: {e:#}");
                unsaved.push(id);
            }
        }
    }
    unsaved
}

/// Save checkout `id`; false when it holds edits that stay on tmpfs only.
fn save_one(keys: &Mutex<KeyStore>, checkouts: &Checkouts, id: &str, why: &str) -> Result<bool> {
    let super::Lookup::Live { archive } = checkouts.lookup(id)? else {
        return Ok(true);
    };
    let label = format!("save_live ({why}): checkout {id} ({})", archive.display());
    Operation::run(label, || save_live_one(keys, checkouts, id, &archive, why))
}

fn save_live_one(keys: &Mutex<KeyStore>, checkouts: &Checkouts, id: &str, archive: &Path, why: &str) -> Result<bool> {
    let key = match custody::resolve_key(keys, archive)? {
        KeyResolution::Ready(key) => Some(key),
        KeyResolution::NeedPassword { .. } => None,
    };
    match checkouts.settle(id, key.as_ref(), SettleMode::SaveOnly)? {
        Settled::NoKey { unsaved } => {
            log::error!(
                "save_live ({why}): checkout {id}: no key for {}; {unsaved} edited or new files stay on tmpfs only, and are deleted at expiry unless the key is cached by then",
                archive.display()
            );
            Ok(false)
        }
        Settled::Saved { written } => {
            log::info!("save_live ({why}): checkout {id}: {written} files written back");
            Ok(true)
        }
        Settled::CheckedIn { .. } | Settled::Gone => Ok(true),
    }
}
