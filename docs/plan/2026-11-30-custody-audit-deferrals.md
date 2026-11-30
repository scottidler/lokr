# Design Document: Custody Audit Deferrals

**Author:** Scott Idler
**Date:** 2026-11-30
**Status:** Implemented
**Review Passes Completed:** 5/5

## Summary

The round-3 implementation audit of `docs/plan/2026-11-29-key-custody-hardening.md` deferred six findings (synthesis items 10-15). The author asked to fold all six into one plan (2026-11-30: "fold everything into /plan:create"). Each is a narrow gap in the sleep, screen-lock or idle paths; this plan closes each with one change and a test that fails without it.

## Problem Statement

### Background

- Key custody hardening shipped on branch `lokr` (faeb7c2..5fc957a, status c506648, audit fold-in 386068a): idle timeout, `Operation` guard and derived-key forget, wiping allocator, `mlockall` when allowed, logind sleep/screen-lock key drop.
- The round-3 audit (`~/.cache/review-panel/runs/903dcd46/synthesis.md`) found 2 must-fix and 7 cheap wins (folded in 386068a) and 6 items it deferred as low-impact. They are listed in the implementation notes under "Deferred from audit round 3".
- `plan:design-research` re-checked all six against 386068a (2026-11-30): items 1, 3, 5 confirmed as stated; 2, 4, 6 confirmed but narrower.

### Problem

Line references are at 386068a.

1. **SIGTERM drops the sleep watch before the shutdown save.** `run` (`crates/lokr-daemon/src/lib.rs:146`) calls `logind.abort()`, then stops watchers and runs `save_live(.., "shutdown")` (`:154`). Aborting drops `Watch` and its inhibitor fd. A `PrepareForSleep(true)` during the shutdown save gets no freeze and no delay: keys cached at that moment go into sleep.
2. **The sleep wait can overshoot its deadline.** `sleep_sequence` (`logind.rs:369-371`) awaits `spawn_blocking(wait_idle(release_at))` with no outer timeout. `Tracker::wait_idle` honours its deadline only once it has the tracker mutex, which `Operation::drop` holds across the forget. Overshoot is bounded by one forget (a few ms today) plus waiting for a blocking-pool thread. `in_flight_labels()` (`:373`) also takes that mutex on the async thread.
3. **The idle sweep reads its pin set before taking the key lock.** `idle::expire_once` (`idle.rs:21-22`) reads `checkouts.live_archives()`, then locks the `KeyStore` and runs `expire_idle`. A checkout that registers between the two lines, on a key already past the timeout, loses its key, and the 4f22911 expiry policy later discards its edits. Narrow: `KeyStore::key` resets `last_used` (`keystore.rs:171`) and a checkout resolves its key before registering, so the key is past the timeout only when resolve-to-register (the disclosed gap, notes Phase 1 Tradeoffs), or the sweep's own pause, spans the whole timeout. This change closes the sweep's half; the disclosed half stays excluded.
4. **A logind restart during startup kills a healthy daemon.** `Watch::connect` subscribes to `NameOwnerChanged` (`logind.rs:87-96`) before `GetNameOwner`. A restart in that window queues an owner change; `Watch::run` breaks on any bus-sent `NameOwnerChanged` (`:210-212`) and the daemon exits 1, though the logind it resolved is the live one. Self-heals via `Restart=always` (`crates/lokr/src/service.rs`), but it is a spurious exit.
5. **An unreadable session keeps the keys.** `spawn_session_check` (`logind.rs:295`) logs `cannot read the session` and drops nothing when reading `LockedHint` or `User` fails. A lock signal the daemon cannot attribute is treated as not ours, which fails open.
6. **Sleep logs do not name what is left behind before the inhibitor goes.** The save's only operation label is `save_live (sleep)` (`checkout/expiry.rs:121`). On the deadline branch (`logind.rs:364-366`) nothing names the checkouts not yet saved before `drop(inhibitor)` (`:377`). D3 of the parent doc says each unsaved checkout's id is logged at error; today that happens only when the save loop reaches it, possibly after wake.

### Goals

- G1 (item 1): the sleep watch, with its inhibitor, stays up until the shutdown save ends, and the store is frozen before the watch is torn down.
- G2 (item 2): the sleep path's wait on the operation tracker ends by `release_at`, whatever the tracker mutex is doing. Not bounded by this plan, named: the `freeze()` lock of the `KeyStore` mutex before the wait, and the log appends after it (D5).
- G3 (item 3): a checkout registered or starting before the sweep takes the key lock pins its key.
- G4 (item 4): only a change of the resolved logind owner ends the watch.
- G5 (item 5): a lock signal whose session cannot be read drops every key (fail closed).
- G6 (item 6): before the inhibitor is released, the log names every unsaved checkout id at error, and each straggler line names its checkout id and archive.

### Non-Goals

- Excluded: the resolve-to-pin gap already disclosed in Phase 1 of the parent doc.
- Excluded: wall-clock `last_used` (parent D9).
- Excluded: any new user-visible command, flag or config key.

## Proposed Solution

### Overview

| Item | Change | Where |
|---|---|---|
| 1 | shutdown save, then `freeze()`, then `logind.abort()` | `lib.rs` `run` |
| 2 | `operation::wait_idle_until(release_at)`: `spawn_blocking` of wait (deadline `release_at - LABEL_SLACK`) plus labels, under `tokio::time::timeout_at(release_at)` | `operation.rs`, `logind.rs` `sleep_sequence` |
| 3 | read `live_archives()` while holding the `KeyStore` guard | `idle.rs` `expire_once` |
| 4 | break only when the change's `old` owner is the resolved unique name | `logind.rs` `Watch::run`, pure `owner_lost` |
| 5 | `Err` arm of the session check runs the screen-lock path | `logind.rs` `spawn_session_check` |
| 6 | per-checkout operation label; a shared pending set the sleep deadline logs | `checkout/expiry.rs`, `logind.rs` |

### Architecture

- Lock order after item 3: `KeyStore` mutex, then `Checkouts::state`. Research verified no path takes them the other way: `checkout.rs` never touches the `KeyStore`, and every `lock_keys`/`keys.lock()` site (`server.rs`, `watch/worker.rs`, `custody.rs`, `logind.rs`) holds no `Checkouts` lock. `server::status` reads checkouts before the key mutex, which stays legal (it never holds both).
- Item 1 teardown order in `run`: `serve` returns -> stop scheduler and idle sweep -> stop watchers -> shutdown save -> `KeyStore::freeze()` -> `logind.abort()`. The freeze is required, not cosmetic: `Watch::run` moves the inhibitor fd into a separately spawned `sleep_sequence` task (`logind.rs:168-177`); `abort()` only detaches it, and dropping the runtime when `run` returns drops that task and its fd while a paused blocking save still holds key clones. Freezing first means no key is in the store when any fd can close.
- Item 1 lets a sleep save run beside the shutdown save. Already accepted: screen-lock save plus sleep save is tested (`a_sleep_during_a_screen_lock_save_freezes`), and settles serialize on the per-checkout `op` mutex. A logind loss during the shutdown save is handled by `Watch::run`'s own lost path (save, freeze); its error is ignored because `served` is already decided.
- Item 2: the closure passed to `spawn_blocking` runs `wait_idle(release_at - LABEL_SLACK)` (saturating) and, if not idle, `in_flight_labels()`, returning `(bool, Vec<String>)`. `LABEL_SLACK = 200ms`. The future is wrapped in `timeout_at(Instant::from_std(release_at))`, so the tracker wait never runs past `release_at` and the parent's 1s `RELEASE_MARGIN` reserve is untouched. On timeout: log at error `the operation tracker did not answer by the release deadline` and release the inhibitor. The blocking task is detached, not cancelled; it owns no fd and finishes on its own. With a delay max under `RELEASE_MARGIN` (`deadlines` saturates, `logind.rs:384-388`), `release_at` is now: the wait returns at once, as today.
- Item 5 scope: an unreadable session of another uid now drops our keys too. Cost: a re-unlock, never exposure.
- Item 1 edge: a sleep that freezes the store mid-shutdown-save makes the shutdown save `NoKey` for the checkouts it has not reached. They stay on tmpfs and go back to `recover` at the next start (`checkout.rs:503`); one already overdue expires on the scheduler's first tick, finds no key, and is discarded (`expiry.rs:105-108`) unless the user unlocks first. That is the 4f22911 policy, unchanged here, and it is the price of no key crossing the sleep.

### Data Model

- `expiry::Pending`: `Arc<Mutex<BTreeSet<String>>>` of checkout ids not yet settled by a save.

### API Design

- `operation::wait_idle_until(release_at: std::time::Instant) -> WaitOutcome` (async), `enum WaitOutcome { Idle, Busy(Vec<String>), Unanswered }`.
- `logind::owner_lost(old: &str, ours: &str) -> bool`: true iff `old == ours`. Unique names are never reused on a bus, so every later loss of the resolved owner has `old == ours`.
- `expiry::save_live_tracked(keys, checkouts, why, pending: &Pending) -> Vec<String>`: removes each id from `pending` as it settles. The caller fills `pending` from `checkouts.live_ids()` before it spawns the save, so a saturated blocking pool cannot leave the set empty. `save_live(keys, checkouts, why)` keeps its signature and calls it with a `Pending` it fills itself, so its three other callers are unchanged.
- If `live_ids()` fails in `sleep_sequence`, it logs `logind: unsaved at sleep: unknown (cannot list checkouts: <err>)` at error on the deadline branch instead of an empty list.
- `idle::expire_once_with(keys, checkouts, timeout, before_lock: &dyn Fn())`: test seam, house `*_with` pattern (`custody::unlock_with`), called immediately before `lock_keys`. `expire_once` calls it with a no-op.
- Operation label inside `save_one`: `save_live ({why}): checkout {id} ({archive})`, a nested `Operation::run`. Nested guards are safe: the forget runs only when the count returns to 0.

### Implementation Plan

#### Phase 1: Pin under the key lock (item 3)
**Model:** sonnet
- `expire_once_with`; move `live_archives()` after `lock_keys` (the guard held across both).
- Order in `expire_once_with`: `before_lock()`, then `lock_keys`, then `live_archives()` under the guard, then `expire_idle`.
- Test `idle::tests::a_checkout_started_during_the_sweep_keeps_its_key`: key idle 2h at a 1h timeout; the `before_lock` hook registers a checkout with `checkouts.checkout(.., &ArchiveKey::new(PW), ..)` as the fixture at `idle/tests.rs:105` does (never `resolve_key`: it would touch `last_used`, and under the guard it would re-enter the mutex); the key survives.
- **Success criteria:** the test passes; with `live_archives()` moved back above `before_lock()` (pin, hook, lock: the reverted order) it fails (key dropped); existing `idle` tests pass.

#### Phase 2: Keep the sleep watch through the shutdown save (item 1)
**Model:** sonnet
- `run` teardown per Architecture: shutdown save, `freeze()`, then `logind.abort()`.
- e2e `crates/lokr/tests/logind.rs` `a_sleep_during_the_shutdown_save_still_freezes`: `write-back` pausing seam, a checkout with an edit, SIGTERM by `nix::sys::signal::kill` (not `terminate`, which waits), wait for `paused`; assert `sleep_delays_held() == 1`; `sleep_and_wake()`; log contains `keystore: frozen`; resume; daemon exits 0.
- e2e `shutdown_ending_with_a_sleep_pending_freezes_before_the_inhibitor_closes`: same setup; after SIGTERM and `paused`, send `prepare_for_sleep(true)` only (no wake); resume; poll until `sleep_delays_held()` reads 0 and assert the daemon log already contains `keystore: frozen` at that moment; daemon exits 0.
- **Success criteria:** both tests pass; with `abort()` back before the save, the first fails on the held-inhibitor assert (0); with the post-save `freeze()` removed, the second fails (inhibitor closed with no `keystore: frozen`).

#### Phase 3: Bounded sleep wait (item 2)
**Model:** opus
- `wait_idle_until`, `WaitOutcome`, `LABEL_SLACK`; `sleep_sequence` uses it and logs per outcome. Inner `wait_idle_until_with(tracker, release_at, label_slack)` for tests.
- Unit test in `operation/tests.rs` on an injected `Tracker` with its own forget (not the shared `slow`: `wait_idle_returns_only_after_the_last_forget_completes` asserts its `SLOW_FORGOTTEN` count): the forget signals a `Barrier` on entry, then sleeps 300 ms. A guard is dropped on another thread; after the barrier (the forget provably holds the tracker mutex), `wait_idle_until_with(t, now + 20ms, 0)` returns `Unanswered` in under 150 ms.
- **Success criteria:** the test passes; with the `timeout_at` removed it fails (elapsed about 300 ms, result not `Unanswered`); `cargo test -p lokr --test logind -- --test-threads=1` still passes.

#### Phase 4: Name what sleep leaves behind (item 6)
**Model:** opus
- `Pending`, `save_live_tracked`, nested per-checkout label in `save_one`.
- `sleep_sequence` fills a `Pending` from `live_ids()` before spawning the save; on the deadline branch and again just before `drop(inhibitor)` it logs `logind: unsaved at sleep: checkout <id>` at error for each id left.
- The outer `save_live (sleep)` label stays; the nested per-checkout label is added. The existing `a_save_held_past_the_deadline...` assert on `save_live (sleep) is still running` (`tests/logind.rs:308`) stays valid and unchanged.
- e2e `two_checkouts_held_past_the_deadline_are_named_before_the_inhibitor_goes`: two archives, two checkouts, the `write-back` seam holds the first; before `sleep_and_wake` returns, the log names the second id with `unsaved at sleep` and a straggler line contains `checkout <first id> (<first archive>)`.
- **Success criteria:** the test passes; with the pending-set log removed, its first assert fails; with the nested label removed, its second assert fails.

#### Phase 5: Fail closed on an unreadable session (item 5)
**Model:** sonnet
- `Err` arm: log at error as today, then the screen-lock path (`save_live` then `lock_all`).
- e2e `a_lock_on_an_unreadable_session_drops_keys`: unlock; `env.logind().lock_signal("nope")` (`crates/lokr/tests/common/logind.rs:467`; a session path with no object, so the `User` read fails); `unlocked` becomes empty; log has `cannot read the session`.
- Module doc (`logind.rs` header) and README sleep/lock wording: an unreadable session counts as ours.
- Scenario: `crates/lokr/examples/fake-logind.rs` gains `SIGALRM` = `Session.Lock` on a session path with no object (today it has only `SIGUSR2`, own session, and `SIGHUP`, other uid). `26-key-custody.sh` gains a step: unlock, `logind_signal ALRM`, key dropped.
- **Success criteria:** the test passes; `another_uids_session_lock_does_not_drop_keys` still passes; with the `Err` arm back to log-only, the new test fails (key survives) and `26-key-custody.sh` fails at the `ALRM` step.

#### Phase 6: Only the resolved owner's loss ends the watch (item 4)
**Model:** sonnet
- `owner_lost`; `Watch::run` deserializes the `NameOwnerChanged` body `(name, old, new)` and breaks only when `owner_lost(old, &self.logind)`; others logged at debug.
- Unit tests on `owner_lost`: `(ours, ours)` true, `(other, ours)` false, `("", ours)` false.
- Known limit, noted in the module doc: a same-connection release and re-take before `GetNameOwner` keeps `old == ours` and still exits 1. A real logind restart gets a new unique name; only the fake does this.
- **Success criteria:** unit tests pass; `logind_releasing_and_retaking_its_name_drops_keys_and_exits_1` and the spoofed `NameOwnerChanged` test still pass; with `owner_lost` returning true unconditionally, the `("", ours)` case fails.

## Acceptance Criteria

- [ ] `otto ci` passes and `otto scenarios` passes.
- [ ] `cargo test -p lokr --test logind -- --test-threads=1` passes with at least 4 more tests than at 386068a (Phase 2 adds two, Phases 4 and 5 one each).
- [ ] In `crates/lokr-daemon/src/lib.rs` `run`, the order of lines is: `save_live(.., "shutdown")`, then a `freeze()`, then `logind.abort()`.
- [ ] In `crates/lokr-daemon/src/idle.rs` `expire_once_with`, `live_archives()` sits on a later line than `lock_keys(keys)`.
- [ ] `cargo test -p lokr-daemon --lib -- idle::tests::a_checkout_started_during_the_sweep_keeps_its_key logind::tests operation::tests` passes with at least 10 tests (8 at 386068a; Phases 1 and 3 add one each; Phase 6 adds the `owner_lost` tests).

Observed on main (branch `lokr` at 386068a, run 2026-11-30):

- `otto ci` -> rc 0, `[ci] ✅ All CI checks passed!`; `otto scenarios` -> rc 0, `scenarios: 24 passed`.
- `cargo test -p lokr --test logind -- --test-threads=1` -> `running 17 tests`, `test result: ok. 17 passed; 0 failed`. Target: at least 21.
- `rg -n 'logind\.abort\(\)|save_live\(.*"shutdown"' crates/lokr-daemon/src/lib.rs` -> `146: logind.abort();`, `154: ... expiry::save_live(&keys, &checkouts, "shutdown")` and `rg -n 'freeze\(\)' crates/lokr-daemon/src/lib.rs` -> no output, rc 1 (abort first and no freeze: fails today, Phase 2 fixes it).
- `rg -n 'live_archives\(\)|lock_keys\(keys\)' crates/lokr-daemon/src/idle.rs` -> `21: let pinned = checkouts.live_archives()?;`, `22: let dropped = lock_keys(keys)?...` (pin first: fails today; Phase 1 fixes it and adds `expire_once_with`).
- `cargo test -p lokr-daemon --lib -- idle::tests::a_checkout_started_during_the_sweep_keeps_its_key logind::tests operation::tests` -> `running 8 tests`, `test result: ok. 8 passed; 0 failed; ... 273 filtered out` (the idle test does not exist yet: Phase 1 adds it).

## Resolved Decisions

- D1 (2026-11-30, agent; research open question 1; cost wording from panel round 1): item 5 fails closed. taste.md: "Fail loudly, fail closed". The cost: another uid's broken session drops our keys. The screen-lock path saves live checkouts first, so edits up to the drop are kept; edits made after it need a re-unlock before expiry or are discarded (4f22911 policy). The alternative leaves a key cached across a lock we could not attribute.
- D2 (2026-11-30, agent; research open question 2): item 4 is tested by unit tests on a pure `owner_lost` plus the unchanged e2e tests, not a new daemon seam and fake control. The failure today already fails closed and self-heals; a seam between subscribe and `GetNameOwner` plus a fake that re-takes the name from a new connection is test machinery larger than the fix.
- D3 (2026-11-30, agent; research open question 3): item 6 adds `save_live_tracked` and keeps `save_live`'s signature. One implementation, so the four callers behave identically; only sleep reads the pending set.
- D4 (2026-11-30, agent; research open question 4; panel round 1 agreed the order is sound): item 3 holds the `KeyStore` mutex across `live_archives()`. `live_archives` (`checkout.rs:884`) only reads the state map, but it waits for any other `state` holder; the slowest is `extend_if_reusable` (`checkout.rs:394-413`), which holds `state` across a stat and a `manifest.save` to the checkout root on tmpfs. So the worst added `KeyStore` hold is one stat plus one tmpfs write, once per second. Accepted. The reverse order (state, then KeyStore) was considered and not taken: it would make every `state` holder a potential waiter on the KDF-length `KeyStore` holds.
- D5 (2026-11-30, agent; panel round 1 must-fix 4): G2 bounds only the tracker wait, by `timeout_at(release_at)` with the inner wait at `release_at - LABEL_SLACK`. The `freeze()` lock before it stays unbounded on purpose: releasing the inhibitor without the freeze would carry keys into sleep, and logind's own delay max is the hard stop. The log appends after it are a few lines to a local file. Nothing eats the parent's 1s `RELEASE_MARGIN`.
- D6 (2026-11-30, agent; panel round 1 deferred items): not done: tmpfs loss if a sleep races a system halt (premise unverified: logind starting a sleep during shutdown); pending-set allocation on all four `save_live` callers (negligible).

## Alternatives Considered

### Item 1: keep `abort()` first, freeze keys before the shutdown save
- **Pros:** no concurrent saves.
- **Cons:** freezing first makes the shutdown save `NoKey` for every checkout; each goes back to `recover` at the next start and, once overdue with no key, is discarded at its first expiry tick.
- **Why not chosen:** puts every shutdown's unsaved edits at risk, not only those of a shutdown racing a sleep.

### Item 5: keep log-only, document it
- **Why not chosen:** D1.

### Item 4: seam plus fake control for an e2e test
- **Why not chosen:** D2.

## Technical Considerations

### Dependencies
- None new. tokio `time` is already a workspace feature.

### Blast Radius
- This repo, `lokr-daemon` only. No wire change, no config key. Ships on branch `lokr` with the parent work.

### Performance
- None measurable: one mutex hold moved, one timeout wrapper, one set insert and remove per settled checkout.

### Security
- Gains: no key crosses a sleep that lands during shutdown; an unattributable lock drops keys; the log names every checkout whose edits stay on tmpfs before sleep.
- Unchanged: parent doc's limits.

### Testing Strategy
- Unit: idle seam, bounded wait, `owner_lost`.
- E2E against the fake logind: shutdown-save sleep, two-checkout deadline, unreadable session.
- Each fix proven by reverting it with the test kept.

### Rollout Plan
- `otto install` restarts the daemon (keys dropped, as always).

## Risks and Mitigations

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| New lock order deadlocks | Low | daemon hangs | research verified no reverse order; `otto ci` e2e suites exercise both locks concurrently |
| Fail-closed drops keys on a flaky logind read | Low | re-unlock | logged at error with the session path |
| Shutdown and sleep saves collide | Low | a save waits | per-checkout `op` mutex already serializes settles |

## Open Questions

None.

## References
- `docs/plan/2026-11-29-key-custody-hardening.md` (D3, D4, D8)
- `docs/plan/2026-11-29-key-custody-hardening-implementation-notes.md` ("Deferred from audit round 3")
- `~/.cache/review-panel/runs/903dcd46/synthesis.md` items 10-15
