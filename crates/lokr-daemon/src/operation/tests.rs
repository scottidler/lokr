#![allow(clippy::unwrap_used)]

use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;

static FORGOTTEN: AtomicUsize = AtomicUsize::new(0);
static SLOW_FORGOTTEN: AtomicUsize = AtomicUsize::new(0);
static PANICKY_CALLS: AtomicUsize = AtomicUsize::new(0);

fn counted() -> io::Result<()> {
    FORGOTTEN.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn slow() -> io::Result<()> {
    std::thread::sleep(Duration::from_millis(300));
    SLOW_FORGOTTEN.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Met by the forget on entry and by the test, so the test knows the forget holds the mutex.
static HOLDING_FORGET_ENTERED: LazyLock<Barrier> = LazyLock::new(|| Barrier::new(2));

/// Signals entry, then holds the tracker mutex (the forget runs under it) for 300 ms.
fn holding() -> io::Result<()> {
    HOLDING_FORGET_ENTERED.wait();
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

fn failing() -> io::Result<()> {
    Err(io::Error::other("boom"))
}

/// Panics on its first call, as `forget_derived_key` would if getrandom failed; counts after.
fn panics_once() -> io::Result<()> {
    if PANICKY_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
        panic!("injected forget panic");
    }
    Ok(())
}

#[test]
fn forget_runs_only_when_the_second_guard_drops() {
    let tracker = Tracker::new(counted);
    let first = tracker.begin("test");
    let second = tracker.begin("test");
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
    let guard = tracker.begin("test");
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
    drop(tracker.begin("test"));
    assert_eq!(tracker.in_flight(), 0);
    assert!(tracker.wait_idle(Instant::now()));
}

/// A forget that panics is caught: the guard still leaves the count, and the next last guard's
/// forget runs.
#[test]
fn a_panicking_forget_does_not_wedge_the_count_and_the_next_forget_runs() {
    let tracker = Tracker::new(panics_once);
    let first = tracker.begin("panics");
    // Caught either way, so a regression shows as the assertions below, not as this test's panic.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(first))).ok();
    assert_eq!(PANICKY_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(tracker.in_flight(), 0, "the panicking guard leaked its entry");
    drop(tracker.begin("next"));
    assert_eq!(PANICKY_CALLS.load(Ordering::SeqCst), 2, "the next forget did not run");
    assert!(tracker.wait_idle(Instant::now()));
}

#[test]
fn the_global_guard_counts_in_flight() {
    let guard = Operation::begin("global test");
    assert!(in_flight() >= 1);
    assert!(in_flight_labels().contains(&"global test".to_string()));
    drop(guard);
}

#[test]
fn in_flight_labels_name_each_running_operation_in_begin_order() {
    let tracker = Tracker::new(|| Ok(()));
    let add = tracker.begin("add /a.7z");
    let expiry = tracker.begin("expiry 0123abcd");
    assert_eq!(tracker.in_flight_labels(), ["add /a.7z", "expiry 0123abcd"]);
    drop(add);
    assert_eq!(tracker.in_flight_labels(), ["expiry 0123abcd"]);
    drop(expiry);
    assert!(tracker.in_flight_labels().is_empty());
}

/// A forget holding the tracker mutex past the deadline cannot hold the bounded wait: it returns
/// `Unanswered` by `release_at`, not when the forget lets go.
#[tokio::test]
async fn wait_idle_until_returns_by_the_deadline_while_a_forget_holds_the_mutex() {
    let tracker = Tracker::new(holding);
    let guard = tracker.begin("held");
    let dropper = std::thread::spawn(move || drop(guard));
    HOLDING_FORGET_ENTERED.wait();
    let start = Instant::now();
    let outcome = wait_idle_until_with(Arc::clone(&tracker), start + Duration::from_millis(20), Duration::ZERO).await;
    let elapsed = start.elapsed();
    dropper.join().unwrap();
    assert_eq!(outcome, WaitOutcome::Unanswered, "elapsed {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(150),
        "the wait overshot its deadline: {elapsed:?}"
    );
}

#[tokio::test]
async fn wait_idle_until_names_what_is_still_running_or_reports_idle() {
    let tracker = Tracker::new(|| Ok(()));
    let guard = tracker.begin("add /a.7z");
    let busy = wait_idle_until_with(
        Arc::clone(&tracker),
        Instant::now() + Duration::from_millis(50),
        Duration::from_millis(20),
    )
    .await;
    assert_eq!(busy, WaitOutcome::Busy(vec!["add /a.7z".to_string()]));
    drop(guard);
    let idle = wait_idle_until_with(
        Arc::clone(&tracker),
        Instant::now() + Duration::from_millis(50),
        Duration::from_millis(20),
    )
    .await;
    assert_eq!(idle, WaitOutcome::Idle);
}

/// A delay max under the release margin makes `release_at` now: the wait returns at once.
#[tokio::test]
async fn wait_idle_until_with_a_deadline_already_reached_returns_at_once() {
    let tracker = Tracker::new(|| Ok(()));
    let guard = tracker.begin("add /a.7z");
    let start = Instant::now();
    let outcome = wait_idle_until_with(Arc::clone(&tracker), start, LABEL_SLACK).await;
    assert_ne!(outcome, WaitOutcome::Idle, "an operation is in flight");
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "took {:?}",
        start.elapsed()
    );
    drop(guard);
}

/// The global form: other tests run operations beside this one, so only promptness is asserted.
#[tokio::test]
async fn the_global_wait_idle_until_returns_by_its_deadline() {
    let start = Instant::now();
    wait_idle_until(start + Duration::from_millis(20)).await;
    assert!(
        start.elapsed() < Duration::from_millis(150),
        "took {:?}",
        start.elapsed()
    );
}
