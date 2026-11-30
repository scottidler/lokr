#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;

static FORGOTTEN: AtomicUsize = AtomicUsize::new(0);
static SLOW_FORGOTTEN: AtomicUsize = AtomicUsize::new(0);

fn counted() -> io::Result<()> {
    FORGOTTEN.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn slow() -> io::Result<()> {
    std::thread::sleep(Duration::from_millis(300));
    SLOW_FORGOTTEN.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn failing() -> io::Result<()> {
    Err(io::Error::other("boom"))
}

#[test]
fn forget_runs_only_when_the_second_guard_drops() {
    let tracker = Tracker::new(counted);
    let first = tracker.begin();
    let second = tracker.begin();
    assert_eq!(tracker.in_flight(), 2);
    drop(first);
    assert_eq!(FORGOTTEN.load(Ordering::SeqCst), 0, "one operation is still running");
    drop(second);
    assert_eq!(FORGOTTEN.load(Ordering::SeqCst), 1);
    assert_eq!(tracker.in_flight(), 0);
}

#[test]
fn wait_idle_returns_only_after_the_last_forget_completes() {
    let tracker = Tracker::new(slow);
    let guard = tracker.begin();
    assert!(
        !tracker.wait_idle(Instant::now() + Duration::from_millis(20)),
        "still busy"
    );
    let waiter = {
        let tracker = Arc::clone(&tracker);
        std::thread::spawn(move || {
            let idle = tracker.wait_idle(Instant::now() + Duration::from_secs(10));
            (idle, SLOW_FORGOTTEN.load(Ordering::SeqCst))
        })
    };
    std::thread::sleep(Duration::from_millis(50));
    drop(guard);
    let (idle, forgotten) = waiter.join().unwrap();
    assert!(idle);
    assert_eq!(forgotten, 1, "wait_idle returned before the forget finished");
}

#[test]
fn a_failed_forget_is_logged_and_the_count_still_drops() {
    let tracker = Tracker::new(failing);
    drop(tracker.begin());
    assert_eq!(tracker.in_flight(), 0);
    assert!(tracker.wait_idle(Instant::now()));
}

#[test]
fn the_global_guard_counts_in_flight() {
    let guard = Operation::begin();
    assert!(in_flight() >= 1);
    drop(guard);
}
