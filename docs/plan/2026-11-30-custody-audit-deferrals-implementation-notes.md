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

## Audit round 2 fold-in
### Design decisions
- Synthesis 1 (must-fix, Phase 6 module doc): `logind.rs` module header. The lost-logind bullet and the Senders paragraph now say only a `NameOwnerChanged` whose old owner is the resolved unique name ends the watch, any other logs at debug, and an undecodable body also ends it. Added the Phase 6 known-limit note: a same-connection release and re-take of the name before `GetNameOwner` keeps `old == ours` and still exits 1; a real logind restart gets a new unique name, only the fake does this.
- Synthesis 4 (must-fix, closed): `lib.rs:drain_before_freeze`, called in `run` between the shutdown save and the `freeze()`, waits on the operation tracker with `operation::wait_idle_until(Instant::now() + SHUTDOWN_DRAIN)`, `SHUTDOWN_DRAIN = 30s`, inside the unit's `TimeoutStopSec=5min`. An expiry the scheduler already dispatched registers its `Operation` in `expire` before `resolve_key`, so the drain covers it and it resolves the key before the freeze instead of getting `NoKey` and discarding. Idle logs at debug, each Busy label at warn ("<label> is still running at shutdown; it holds its own key copy"), Unanswered at error. Order is still save -> drain -> freeze -> `logind.abort()`.
- Synthesis 4 test seam: `CheckoutSeams::before_expiry_key`, run in `expiry.rs:expire_once` after the lookup, immediately before `custody::resolve_key`; `seams.rs:checkout_seams_from_env` wires it to the script as `before-expiry-key <archive>` under `test-seams` only. A hook error fails the expiry attempt (retried after `ERROR_RETRY`), like the other checkout seams. e2e `an_expiry_dispatched_before_shutdown_writes_back_before_the_freeze` in `crates/lokr/tests/logind.rs`: the test clock expires an edited checkout, the seam holds the expiry before its key, SIGTERM, wait for the drain's start line or a freeze line, a 300 ms beat, resume; asserts exit 0, `expire: checkout <id> done`, no `could not be written back`, dir gone. Revert proof: with the `drain_before_freeze().await` call commented out the test fails, the log reading `expire: checkout <id> of .../box.7z could not be written back (no key for .../box.7z); deleted it, 0 edited or new files lost` (0 because the shutdown save had written the edit back first; edits made after that save would be lost).
- Synthesis 5 (cheap win): `logind.rs:sleep_sequence` computes `freeze_at` next to `release_at` from one `Instant::now()` at entry and arms `tokio::time::sleep_until(freeze_at)`, so the `live_ids()` listing cannot push the freeze deadline. The deadline branch now freezes first, then logs the unsaved ids; log line texts are unchanged. The freeze runs exactly once on each `select!` branch (a shared closure), no longer after the `select!`.
- Synthesis 6 (cheap win): `two_checkouts_held_past_the_deadline_are_named_before_the_inhibitor_goes` asserts the last `unsaved at sleep: checkout <second>` line's byte offset is before `sleep inhibitor released`. Bite check: with the final `log_unsaved` moved after the release line, the test fails ("<id> is named only after the inhibitor went").
- Synthesis 7 deferred: a checkout registered after the save's own listing is in neither the save nor `Pending`; base never saved it either, and it is the same class as Phase 4's disclosed listing-replacement deviation.
- Synthesis 8 deferred: `shutdown_ending_with_a_sleep_pending_freezes...` accepts any `keystore: frozen` line, including sleep_sequence's own deadline freeze; the recorded revert proof bit on the observed schedule.
- Synthesis 10 deferred: inherited, outside the range: fallible `lock_keys` in `screen_lock`, the warn-only non-bool inline `LockedHint`, and a failed save listing logging "sleep save done" all predate it.
- Synthesis 9 rejected: `freeze()` is `lock_all` plus a flag, so a late wake-handler `thaw()` after the final freeze brings back no key, and nothing inserts a key after `serve` returns (the server is down, the watchers are stopped).
### Deviations
- None.
### Tradeoffs
- The drain is bounded at 30 s vs waiting unbounded: a stuck operation must not hold the stop past `TimeoutStopSec`, and a worker that already holds its key copy is fine across the freeze, so a Busy end only names it.
- Residue: a blocking task queued but not started (blocking pool saturated) has no `Operation` yet, so the drain does not see it; an expiry in that state still resolves after the freeze and discards. On a lost logind the store is already frozen before `run`'s save, so the drain there changes nothing for an expiry; that path fails closed by design.
- The e2e uses a 300 ms beat after the drain's start line before resuming; without the drain the freeze line is already in the log at that point, so the beat only has to cover the drain's own spawn, not a race against the freeze.
### Open questions
- None.
