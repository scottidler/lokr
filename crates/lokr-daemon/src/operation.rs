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

use std::io;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use lokr_core::engine::forget_derived_key;

/// The in-flight count and what runs when it returns to 0.
pub(crate) struct Tracker {
    count: Mutex<usize>,
    idle: Condvar,
    forget: fn() -> io::Result<()>,
}

impl Tracker {
    pub(crate) fn new(forget: fn() -> io::Result<()>) -> Arc<Self> {
        Arc::new(Self {
            count: Mutex::new(0),
            idle: Condvar::new(),
            forget,
        })
    }

    fn count(&self) -> MutexGuard<'_, usize> {
        self.count.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(self: &Arc<Self>) -> Operation {
        let mut count = self.count();
        *count += 1;
        log::trace!("operation: begin, {} in flight", *count);
        Operation {
            tracker: Arc::clone(self),
        }
    }

    pub(crate) fn in_flight(&self) -> usize {
        *self.count()
    }

    /// Wait until no operation is in flight and the last forget finished, or `deadline` passes.
    pub(crate) fn wait_idle(&self, deadline: Instant) -> bool {
        let mut count = self.count();
        while *count > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            count = self
                .idle
                .wait_timeout(count, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// One unit of keyed work in flight. Dropping the last one overwrites the cached derived key.
pub struct Operation {
    tracker: Arc<Tracker>,
}

impl Operation {
    /// Count one more operation in flight until the guard drops.
    pub fn begin() -> Self {
        global().begin()
    }

    /// Run `work` as one operation: the guard drops when it returns, on every path.
    pub fn run<T>(work: impl FnOnce() -> T) -> T {
        let operation = Self::begin();
        let out = work();
        drop(operation);
        out
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        let mut count = self.tracker.count();
        if *count == 1
            && let Err(e) = (self.tracker.forget)()
        {
            log::error!("operation: cannot overwrite the cached derived key: {e}");
        }
        *count -= 1;
        log::trace!("operation: end, {} in flight", *count);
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

/// Wait until no operation is in flight and the last forget finished, or `deadline` passes.
/// True only for the first.
pub fn wait_idle(deadline: Instant) -> bool {
    global().wait_idle(deadline)
}

#[cfg(test)]
mod tests;
