//! Derived-key lifetime. sevenz-rust2 derives an archive's AES key outside its cache mutex and
//! stores the result in a private static afterwards, so forgetting that cache when a password is
//! dropped is undone by any operation still running. Instead every unit of keyed work holds an
//! [`Operation`] guard; when the last guard drops, the cache is overwritten
//! ([`lokr_core::engine::forget_derived_key`]). Each operation's stores happen before its own
//! guard drops, so once the count reaches 0 the last forget ran after every store.
//!
//! The count and the forget share one mutex: a drop runs the forget before it subtracts, so
//! [`wait_idle`] seeing 0 means the last forget has finished. Create the guard inside the blocking
//! closure that does the work, never around an `.await`: a dropped waiter would drop the guard
//! while the worker still runs.
//!
//! Each operation carries a label (its kind and archive, or checkout id), so the sleep path can
//! name every operation still running when its wait ends ([`in_flight_labels`]).
//!
//! A forget that fails or panics is logged at error and the guard still leaves the count, so the
//! next operation to end last tries again.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use lokr_core::engine::forget_derived_key;

/// The operations in flight, by a per-guard id, each with its label.
#[derive(Default)]
struct InFlight {
    next: u64,
    labels: BTreeMap<u64, String>,
}

/// The in-flight operations and what runs when their count returns to 0.
pub(crate) struct Tracker {
    in_flight: Mutex<InFlight>,
    idle: Condvar,
    forget: fn() -> io::Result<()>,
}

impl Tracker {
    pub(crate) fn new(forget: fn() -> io::Result<()>) -> Arc<Self> {
        Arc::new(Self {
            in_flight: Mutex::new(InFlight::default()),
            idle: Condvar::new(),
            forget,
        })
    }

    fn state(&self) -> MutexGuard<'_, InFlight> {
        self.in_flight.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(self: &Arc<Self>, label: impl Into<String>) -> Operation {
        let mut state = self.state();
        let id = state.next;
        state.next = state.next.wrapping_add(1);
        state.labels.insert(id, label.into());
        log::trace!("operation: begin, {} in flight", state.labels.len());
        Operation {
            tracker: Arc::clone(self),
            id,
        }
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.state().labels.len()
    }

    pub(crate) fn in_flight_labels(&self) -> Vec<String> {
        self.state().labels.values().cloned().collect()
    }

    /// Wait until no operation is in flight and the last forget finished, or `deadline` passes.
    pub(crate) fn wait_idle(&self, deadline: Instant) -> bool {
        let mut state = self.state();
        while !state.labels.is_empty() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            state = self
                .idle
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// One unit of keyed work in flight. Dropping the last one overwrites the cached derived key.
pub struct Operation {
    tracker: Arc<Tracker>,
    id: u64,
}

impl Operation {
    /// Count one more operation in flight, named `label` (kind and archive), until the guard drops.
    pub fn begin(label: impl Into<String>) -> Self {
        global().begin(label)
    }

    /// Run `work` as one operation named `label`: the guard drops when it returns, on every path.
    pub fn run<T>(label: impl Into<String>, work: impl FnOnce() -> T) -> T {
        let operation = Self::begin(label);
        let out = work();
        drop(operation);
        out
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        let mut state = self.tracker.state();
        if state.labels.len() == 1 {
            // A panic here must not skip the remove below: a leaked entry would keep the count
            // above 0 for the process's life, so no later guard would ever forget again.
            match std::panic::catch_unwind(self.tracker.forget) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log::error!("operation: cannot overwrite the cached derived key: {e}"),
                Err(_) => log::error!(
                    "operation: overwriting the cached derived key panicked; the next operation tries again"
                ),
            }
        }
        state.labels.remove(&self.id);
        log::trace!("operation: end, {} in flight", state.labels.len());
        self.tracker.idle.notify_all();
    }
}

fn global() -> &'static Arc<Tracker> {
    static GLOBAL: LazyLock<Arc<Tracker>> = LazyLock::new(|| Tracker::new(forget_derived_key));
    &GLOBAL
}

/// How many operations are in flight now.
pub fn in_flight() -> usize {
    global().in_flight()
}

/// The label of every operation in flight now, in the order they began.
pub fn in_flight_labels() -> Vec<String> {
    global().in_flight_labels()
}

/// Wait until no operation is in flight and the last forget finished, or `deadline` passes.
/// True only for the first.
pub fn wait_idle(deadline: Instant) -> bool {
    global().wait_idle(deadline)
}

#[cfg(test)]
mod tests;
