# Implementation notes: custody audit deferrals

## Phase 1: Pin under the key lock
### Design decisions
- `expire_once_with(keys, checkouts, timeout, before_lock)`: crates/lokr-daemon/src/idle.rs, house `*_with` seam; `expire_once` calls it with a no-op.
- Order is `before_lock()`, `lock_keys`, `live_archives()` under the guard, `expire_idle`, then the guard is dropped before logging.
### Deviations
- None.
### Tradeoffs
- Explicit `drop(store)` before the log loop vs holding the guard through logging: keeps the key lock hold to the sweep itself.
### Open questions
- None.

## Phase 2: Keep the sleep watch through the shutdown save (item 1)
### Design decisions
- Teardown order: `crates/lokr-daemon/src/lib.rs` `run` now stops scheduler and idle sweep, stops watchers, runs the shutdown save, freezes the `KeyStore`, then `logind.abort()`. The freeze is what makes the late abort safe (the detached sleep task's inhibitor fd can close with the runtime, but no key is left).
- The freeze locks `daemon.keys()` with `unwrap_or_else(PoisonError::into_inner)`, the same pattern `logind.rs` uses on its freeze sites: a poisoned mutex must not leave keys unfrozen at shutdown.
- Tests share a `in_the_shutdown_save_window` helper (`crates/lokr/tests/logind.rs`): SIGTERM via `nix::sys::signal::kill`, wait for the seam's `paused`.
- Revert proofs observed. `logind.abort()` put back before the save: `a_sleep_during_the_shutdown_save_still_freezes` fails with `the inhibitor went before the shutdown save ended` (left: 0, right: 1). Post-save `freeze()` removed: `shutdown_ending_with_a_sleep_pending_freezes_before_the_inhibitor_closes` fails with `the inhibitor closed with no frozen store`.
### Deviations
- None.
### Tradeoffs
- Freeze inline in `run` vs a helper on `Daemon`: inline, one line, no new surface.
### Open questions
- None.

## Phase 3: Bounded sleep wait (item 2)
### Design decisions
- `crates/lokr-daemon/src/operation.rs` `wait_idle_until(release_at)` (global tracker, `LABEL_SLACK` = 200 ms) over `wait_idle_until_with(tracker, release_at, label_slack)`: one `spawn_blocking` runs `wait_idle(release_at - label_slack)` and, if not idle, `in_flight_labels()`, so the labels are read on the blocking thread, not under the async thread. The whole future sits under `tokio::time::timeout_at(release_at)`; on timeout the blocking task is detached.
- The inner deadline is `release_at.checked_sub(label_slack).unwrap_or(release_at)` (std `Instant` has no saturating sub; underflow only at process start).
- A `JoinError` from the blocking task (a panic in the wait) is logged at error and returns `Unanswered`: the tracker gave no answer, and the caller releases the inhibitor either way.
- `crates/lokr-daemon/src/logind.rs` `sleep_sequence` matches per outcome: `Idle` debug, `Busy` the existing per-label error line (unchanged text), `Unanswered` error `logind: the operation tracker did not answer by the release deadline`.
- Test `operation::tests::wait_idle_until_returns_by_the_deadline_while_a_forget_holds_the_mutex` uses its own `holding` forget and static `Barrier` (forget is a `fn`, so the barrier is a static), not the shared `slow`. Added `wait_idle_until_names_what_is_still_running_or_reports_idle`, `wait_idle_until_with_a_deadline_already_reached_returns_at_once` (the delay-max-under-margin edge) and `the_global_wait_idle_until_returns_by_its_deadline`.
- Revert proof observed: with `timeout_at` replaced by a plain `.await`, the test fails with `assertion left == right failed: elapsed 300.254898ms, left: Idle, right: Unanswered`. Restored, it passes. `cargo test -p lokr --test logind -- --test-threads=1`: 19 passed.
### Deviations
- None.
### Tradeoffs
- Labels read inside the blocking closure vs a second `in_flight_labels()` call on the async thread after the wait: inside, so no tracker-mutex lock ever runs on the async thread and the timeout bounds the label read too.
- The global-form test asserts only promptness: other lib tests run operations on the global tracker in parallel, so its outcome is not deterministic.
### Open questions
- None.

## Phase 4: Name what sleep leaves behind (item 6)
### Design decisions
- `expiry::Pending` (`crates/lokr-daemon/src/checkout/expiry.rs`) is a `Clone` newtype over `Arc<Mutex<BTreeSet<String>>>` with `fill(ids)` (replace the set), `left()` (sorted ids) and a private `settle(id)`. A newtype over the doc's exact type, so callers cannot mutate the set other than by fill.
- `save_live_tracked(keys, checkouts, why, pending)` does what `save_live` did; `save_in_operation` calls `pending.fill` with its own `live_ids()` result, then removes each id once `save_one` returns (saved, unsaved or failed). `save_live` calls it with `Pending::default()`.
- Nested label: `save_one` looks the checkout up, then runs the rest (`save_live_one`) under `Operation::run("save_live ({why}): checkout {id} ({archive})")`. The outer `save_live (sleep)` label is unchanged, so the existing `a_save_held_past_the_deadline...` assert still matches.
- `crates/lokr-daemon/src/logind.rs` `sleep_sequence` fills a `Pending` from `checkouts.live_ids()` before the `spawn_blocking`; on the freeze-deadline branch it logs `logind: unsaved at sleep: checkout <id>` per id left (or `logind: unsaved at sleep: unknown (cannot list checkouts: <err>)` when that listing failed), and logs the ids still left again just before `drop(inhibitor)` (`log_unsaved`).
- Tests: e2e `two_checkouts_held_past_the_deadline_are_named_before_the_inhibitor_goes` (`crates/lokr/tests/logind.rs`; helpers `make_box_named`, `checkout_of` factored out of `make_box`/`checkout`). It sorts the two checkout ids because the save walks `live_ids()` in id order, so the seam (any write-back) holds the lower id. Unit tests `checkout::tests::save_live_tracked_settles_every_live_id_and_drops_a_stale_one` and `pending_fill_replaces_the_set_and_left_is_ordered`.
- Revert proofs observed. `log_unsaved` emptied: the e2e test fails at its first assert, `the checkout the save never reached is not named`. Nested `Operation::run` removed in `save_one`: it fails at its second assert, `no straggler line names checkout 12904f89 (/media/.../work/two.7z)`. Restored, it passes. `cargo test -p lokr --test logind -- --test-threads=1`: 20 passed.
### Deviations
- `save_live` passes an empty `Pending` rather than one it fills itself (API Design): the save fills the set from its own `live_ids()` the moment it lists, so a pre-fill would be overwritten at once. Same effect. The sleep path still pre-fills, as specified, for the saturated-pool case.
- The save's own listing replaces the caller's pre-fill rather than only removing settled ids: a checkout checked in between the pre-fill and the save's listing would otherwise be named unsaved forever, and one created in between would be missing. A failed listing in the save leaves the pre-fill in place (nothing was saved, so it stays true).
### Tradeoffs
- The pre-drop log repeats ids already named on the deadline branch vs logging only once: the doc asks for both, and the second pass is the one guaranteed to sit immediately before the inhibitor goes; on a save that finished, the set is empty and it logs nothing.
- The `unknown (cannot list checkouts)` line is logged only on the deadline branch, per the doc, not again before the drop.
### Open questions
- None.

## Phase 5: Fail closed on an unreadable session (item 5)
### Design decisions
- `Err` arm runs `screen_lock` (save then `lock_all`) after logging at error: `logind.rs:spawn_session_check`; D1, a lock the daemon cannot attribute fails closed. The error line keeps `cannot read the session` and adds that it is treated as ours.
- Fake logind `SIGALRM` emits `Session.Lock` on session id `nope` (no object): `crates/lokr/examples/fake-logind.rs`. The e2e test uses the same id through `lock_signal`.
- Docs: `logind.rs` module header, README screen-lock bullet, `scenarios/lib.sh` `logind_signal` comment.
### Deviations
- The scenario step in `26-key-custody.sh` replaced the trailing `lk lock` after the SIGHUP step: the new step ends with the key dropped, so the lock was redundant and `no_plaintext` still runs after it.
### Tradeoffs
- The `screen_lock` spawn block is repeated in the `Ok(Some(_))` and `Err` arms vs a shared helper: two short arms, no extra seam for this phase.
### Open questions
- None.

## Phase 6: Only the resolved owner's loss ends the watch (item 4)
### Design decisions
- Pure `owner_lost(old, ours)` is `old == ours`: `logind.rs:owner_lost`; unique names are never reused on a bus, so every later loss of the resolved owner has `old == ours`, and the name appearing (`old == ""`) or another owner changing is not a loss.
- `Watch::run` deserializes the `NameOwnerChanged` body as `(String, String, String)` and breaks only on `owner_lost(&old, self.logind)`; other changes log at debug.
- An undecodable `NameOwnerChanged` body breaks the watch (fails closed), matching the stream-error arms: a bus signal that cannot be read is not evidence logind is still ours.
### Deviations
- None.
### Tradeoffs
- Unit tests on `owner_lost` plus the unchanged e2e tests vs a new daemon seam and fake control: D2.
### Open questions
- None.
