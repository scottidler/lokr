# Design Document: Key Custody Hardening

**Author:** Scott Idler
**Date:** 2026-11-29
**Status:** Implemented
**Review Passes Completed:** 5/5

## Summary

The daemon holds archive passwords in RAM until `lokr lock` or exit, and copies of key material sit in memory nobody zeroes or locks. This plan shortens how long keys live (an idle timeout, and dropping every key on sleep and screen lock) and closes the copies the README admits to (sevenz-rust2's cached derived key, freed heap, swappable pages). It does not, and cannot, defend against root or someone at the unlocked session; the doc says where that line is.

## Problem Statement

### Background

- Custody model (`README.md`, "Custody model"): one password per archive in `KeyStore` (`crates/lokr-daemon/src/keystore.rs`), `mlock`ed and zeroized; process non-dumpable, core limit 0 (`crates/lokr-daemon/src/harden.rs`); socket 0600 in a 0700 dir, peer uid checked with `SO_PEERCRED`.
- Key lifetime today: until `lokr lock`, `lokr lock --all` or daemon exit. No idle timeout.
- README "Swap and hibernation" admits: sevenz-rust2 keeps the last derived AES key in a private static (`derive_key_cached`, `KEY_CACHE` in `sevenz-rust2-0.27.0/src/encryption/aes.rs`) and clones `Password(Vec<u8>)` buffers; neither is locked nor zeroed. lokr does not call `mlockall`.
- Stated threat model: other local users and stray plaintext. Root and a debugger attached as you are out of scope.

### Problem

The author asked (2026-11-29): "i dont want anyone but me, not even root to be able to get access to the cached keys. imagine a situation where an attacker has control of my physical computer". Then: "build lokr items 1 through 3", "default idle timeout per key as 60m, override configurable in the XDG .yml file", and "explain 4".

What is true, stated once so later sections do not re-argue it:

- Root, or anyone at the unlocked session, gets the keys. Decryption needs the AES key in RAM; root owns RAM, the kernel and the binaries, and can also become your uid and ask the daemon to decrypt, or keylog the password. No software design changes this.
- The defensible ground is time and copies: a key that is not in RAM cannot be stolen, and a copy that was zeroed cannot be read back. A stolen laptop is usually asleep or locked; that is the case this plan covers.

### Goals

- G1 (item 2): drop a key after `keys.idle-timeout` without use; default `60m`, set in `~/.config/lokr/lokr.yml`.
- G2 (item 1): drop every key when the machine sleeps or hibernates, and when the user's screen locks. On sleep, keys are gone before the inhibitor is released, whatever a save is doing (D3).
- G3 (item 3): no derived key or password copy outlives the operation that made it, and none reaches swap where the kernel allows it: overwrite sevenz-rust2's cached derived key when the last operation in flight ends, zero every freed heap block, `mlockall` when `RLIMIT_MEMLOCK` permits.
- G4: a degraded protection is visible: `lokr status` says whether daemon memory is locked.

### Non-Goals

- Excluded: defending against root, a kernel exploit, or a person at the unlocked session. Out of reach (Problem).
- Excluded: hardware-held keys (TPM, YubiKey). 7z AES runs on the CPU, so the key enters RAM anyway; a touch-per-use token only makes root wait for the next touch.
- Excluded: machine hardening (kernel lockdown `confidentiality`, `ptrace_scope=3`, AMD SME in firmware, LUKS TPM+PIN). Operator steps outside the repo; listed in the README, not built.
- Parked, item 4 (refuse to start unless swap is encrypted or absent and hibernation is disabled): see Resolved Decisions D6. Revisit if a reliable, read-only probe for "every active swap device is encrypted" exists.
- Excluded: re-caching keys when the screen unlocks. A dropped key comes back only through a password.

## Proposed Solution

### Overview

| Item | Mechanism | Where |
|---|---|---|
| G1 idle | per-key `last_used`; a 1s sweep drops keys idle for the timeout, skipping archives with a live checkout | `keystore.rs`, `idle.rs`, `lokr-core` config |
| G3a derived key | `forget_derived_key()` encodes one byte under a throwaway password at KDF power 0, overwriting the crate's static in place; run by the `Operation` guard when the last keyed operation in flight ends (D8) | `lokr-core` `engine/crypto.rs`, `lokr-daemon` `operation.rs` |
| G3b freed heap | `#[global_allocator]` wrapper that zeroes each block before freeing it | `lokr-daemon` `wipe.rs`, `src/bin/lokr-daemon.rs` |
| G3c swap | `libc::mlockall(MCL_CURRENT \| MCL_FUTURE \| MCL_ONFAULT)` when the hard `RLIMIT_MEMLOCK` is unlimited (nix 0.32's `MlockAllFlags` has no `MCL_ONFAULT`); otherwise run unlocked and report it | `harden.rs`, status |
| G2 sleep/lock | logind over the system D-Bus: `PrepareForSleep` with a delay inhibitor, `LockedHint`/`Lock` on the user's sessions, `NameOwnerChanged` for logind itself; save live checkouts under a deadline, then `lock_all` | `lokr-daemon` `logind.rs` |

### Architecture

Startup order in `lokr_daemon::run` (`crates/lokr-daemon/src/lib.rs`), new steps marked:

1. `harden()`; **then `lock_memory()`** (G3c)
2. runtime dir, instance lock, checkouts recover, merge staging cleared
3. Daemon, watchers
4. **connect to logind, subscribe, take the sleep delay inhibitor** (G2). Failure is fatal: before the socket binds, so no key is ever accepted unwatched.
5. bind socket; spawn expiry scheduler, **idle sweep** (G1), **logind event loop** (G2)

Derived-key lifetime (D8). sevenz-rust2 derives outside its mutex and stores after (`aes.rs:227-228`), so an operation still running after a key drop would store the real derived key again. Forgetting at drop time cannot close that. Instead every unit of keyed work runs inside an `Operation` guard:

```
on_worker (each request) ─┐
watch batch ──────────────┼─> Operation::begin()  (in-flight count + 1)
expiry / save_live ───────┘   ... resolve key, derive, encode/decode ...
                              drop: count - 1; at 0 -> forget_derived_key()
```

Each operation's stores happen before its own guard drops, so once the count reaches 0 the last forget ran after every store. The guard is created inside the blocking closure (never around an `.await`, where a dropped waiter would drop it while the worker runs). The count and the forget share one mutex: `begin` takes it and adds 1; `drop` takes it, runs `forget_derived_key` if it is the last guard, then subtracts 1 and notifies a condvar. So `wait_idle` seeing 0 means the last forget has finished. `KeyStore` drop paths (`lock`, `lock_all`, `remove`, `expire_idle`) no longer forget themselves: `lokr lock` is itself a request inside a guard, and an idle sweep with nothing in flight finds the cache already overwritten. Covered too: a derivation by `check_password` whose `insert` then fails, and an `insert` that replaces a key.

Sleep sequence (logind holds sleep while any delay inhibitor fd is open, up to `InhibitDelayMaxUSec`, read at startup; 30s here):

```
startup: Inhibit("sleep", "lokr", "drop cached keys", "delay") -> fd held
PrepareForSleep(true):
  start save_live on a worker; start a timer for delay max - 5s
  when the save ends or the timer fires, whichever is first:
    KeyStore::freeze()        lock_all, and refuse every insert and key read until thaw
  wait for in-flight Operations to reach 0, up to delay max - 1s
  close fd                    (sleep proceeds)
PrepareForSleep(false): KeyStore::thaw(); Inhibit(...) again -> fd held
```

`freeze` closes the race where a request already past `check_password` inserts after `lock_all`: while frozen, `insert` fails ("the machine is going to sleep"), `key` returns `None`, and probes cache nothing, so a save past the freeze gets `NoKey` for its remaining checkouts (SaveOnly: kept, not discarded). The freeze is a KeyStore state, not a step inside the save loop, because `save_one` resolves its key before it blocks on the checkout mutex. A sleep that arrives during a screen-lock save freezes the same way.

Residual: every operation still running when the wait ends (delay max - 1s) carries its own `ArchiveKey` clone, cipher state and possibly a derived key into sleep. Expiry runs one worker per due checkout, requests run concurrently, and a merge holds two keys, so this is not limited to one. The engine has no mid-write cancel. Each such operation is logged at error with its kind and archive. Named in Security.

Screen lock: a `PropertiesChanged` on `org.freedesktop.login1.Session` with `LockedHint = true` in the changed properties, or `LockedHint` in the invalidated list followed by a `Get` that returns true, or a `Session.Lock` signal, for a session whose `User` (type `(uo)`) uid is the daemon's uid, including sessions created after startup (the match rule is a path namespace, and `User` is read per signal): `save_live -> lock_all`, no deadline. Sessions of other uids are ignored.

Lost logind: the signal stream ends or errors, or `NameOwnerChanged` shows `org.freedesktop.login1` lost or changed owner (a logind restart on a live bus kills the inhibitor without ending the stream). Then `save_live -> lock_all`, then the logind task resolves the server's shutdown future (beside SIGTERM and SIGINT in `run`), the daemon shuts down through the normal path (watchers stop, socket removed), and `run` returns an error, so the process exits 1. The unit's `Restart=always` restarts it; step 4 then fails closed until logind answers.

### Data Model

- `lokr_core::config::Config.keys: KeysConfig { idle_timeout: Duration }`; YAML `keys: { idle-timeout: 60m }`; `0s` refused ("must be longer than 0s").
- `KeyStore.keys: BTreeMap<PathBuf, Cached { secret: SecretBox<[u8]>, last_used: SystemTime }>`; `KeyStore.clock: Arc<dyn Clock>` (the checkout clock, so `LOKR_TEST_CLOCK` moves both).
- `Checkouts` gains a `starting: BTreeMap<PathBuf, usize>`: archives whose checkout resolved its key and is still extracting. `live_archives()` returns live and starting archives, so the idle sweep pins a key from the moment a checkout takes it (D1).
- `CheckoutInfo` gains `fix: Option<String>`: `lokr unlock <archive>` when the checkout's archive has no key cached, so a user whose screen lock dropped the key sees that later edits need an unlock to survive expiry.
- `lokr_ipc::StatusReport.memory: MemoryLock`, `#[serde(rename_all = "kebab-case")] enum MemoryLock { Locked, NotLocked { limit: u64 } }`. JSON: `"memory":"locked"` or `"memory":{"not-locked":{"limit":8388608}}` (`limit` is the hard `RLIMIT_MEMLOCK` in bytes). YAML and text: `memory: locked` or `memory: not locked (RLIMIT_MEMLOCK is 8 MiB; see README "Swap and hibernation")`.

### API Design

- `lokr_core::engine::forget_derived_key() -> io::Result<()>`
- `KeyStore::key(&mut self, &Path)` (a read is a use), `KeyStore::with_clock`, `KeyStore::expire_idle(&mut self, Duration, &BTreeSet<PathBuf>) -> Vec<PathBuf>`
- `operation::Operation::begin() -> Operation` (RAII; a process-wide `Mutex<usize>` plus `Condvar`), `operation::in_flight() -> usize`, `operation::wait_idle(deadline) -> bool` (true only when the count is 0 and the last forget finished)
- `KeyStore::freeze(&mut self) -> Vec<PathBuf>` (lock_all plus the frozen state), `KeyStore::thaw(&mut self)`, `KeyStore::is_frozen()`
- `custody::unlock_with` also compares `KeyStore::generation()` before and after `check_password`, so a `lokr lock --all` that ran in between refuses the insert, as a key-version change already does for one archive
- `Checkouts::live_archives() -> Result<BTreeSet<PathBuf>>`
- `idle::expire_once(keys, checkouts, timeout) -> Result<Vec<PathBuf>>`, `idle::run(...)`
- `wipe::WipeOnFree<A: GlobalAlloc>(A)`: `dealloc` zeroes `layout.size()` bytes with `zeroize` (already a dependency; volatile writes plus a compiler fence, so the stores are not removed as dead before `free`), then frees. `realloc` is the trait default (alloc, copy, dealloc), so a moved block is wiped too; a failed `alloc` inside it leaves the old block untouched. Scope: frees through the Rust global allocator only, not stacks, registers, the unused capacity of a live buffer, or statics.
- `harden::lock_memory() -> Result<MemoryLock>`; `harden::lock_memory_with(getrlimit, setrlimit, mlockall)` for tests; the production `mlockall` is `libc::mlockall` with the three flags. Hard limit `RLIM_INFINITY`: raise soft, `mlockall`; a failed `mlockall` is fatal. Otherwise `NotLocked { limit }`, logged at warn with the fix.
- `logind::Watch::connect() -> Result<Watch>` (fatal on error); `Watch::run(keys, checkouts) -> Result<()>` (returns only on a lost connection).
- `expiry::save_on_shutdown` renamed `expiry::save_live(keys, checkouts, why: &str) -> Vec<String>`, returning the ids it did not save (a frozen store makes the rest `NoKey`). Shutdown, screen lock and sleep call it; sleep's deadline is the freeze timer, not a parameter.

### Implementation Plan

#### Phase 1: Idle timeout and derived-key overwrite
**Model:** sonnet
- Partly written, uncommitted on branch `lokr` at doc time (`otto ci` green): `keys.idle-timeout` config, `KeyStore` last-use and `expire_idle`, `Checkouts::live_archives`, `idle.rs` sweep wired in `run`, `forget_derived_key`.
- Still to do in this phase: remove the drop-time `forget_cached_derived_key` calls from `keystore.rs`; add `operation.rs` (D8) and create the guard inside the blocking closure of `on_worker`, the watch batch (`watch/worker.rs`), `expiry::expire` and `save_live`; add the `starting` pin in `Checkouts::checkout` (D1); add the generation check to `custody::unlock_with`.
- Tests: `crates/lokr-core/tests/forget.rs` (reads its own `/proc/self/mem`), `crates/lokr-daemon/src/idle/tests.rs` plus a starting-checkout pin case, `crates/lokr/tests/idle.rs`, config tests, and `operation` tests: two guards, forget runs only when the second drops; `wait_idle` returns only after the last forget completes; an unlock paused after `check_password` (the existing `before_insert` hook) across a `lock_all` is refused; a guard held across `lock_all` while the op derives again, then dropped, leaves no derived key in the image (the `forget.rs` scan, in its own test binary).
- Docs: README custody bullet and `### lokr unlock`, `UNLOCK_LONG`, `lokr.example.yml`.
- **Success criteria:** `cargo test -p lokr-core --test forget` passes, and fails with `forget_derived_key`'s body replaced by `return Ok(())`; the in-flight test fails with the guard's forget removed; `cargo test -p lokr --test idle -- --test-threads=1` passes 2 tests.

#### Phase 2: Wipe freed memory, lock all memory
**Model:** opus
- `wipe.rs` with `WipeOnFree`; installed as `#[global_allocator]` in `crates/lokr/src/bin/lokr-daemon.rs` only.
- `harden::lock_memory`; nix feature `mman`; called after `harden()`.
- `StatusReport.memory`, rendered by `lokr status` (YAML and JSON).
- Measure wall time and peak RSS (`VmHWM`) of scenario `08-large-file.sh` before and after the allocator, and the wall time of `lokr lock` with a key cached; record all in the implementation notes.
- `Env::start_daemon_with_memlock(soft, hard)` beside the existing `start_daemon_with_nofile`, so a test fixes the limit instead of inheriting the runner's.
- **Success criteria:** a unit test with a recording inner allocator asserts every byte is 0 when the inner `dealloc` runs (plain free, grow, shrink, and a failed grow that leaves the old block intact), passes under `cargo test --release`, and fails with the zeroing removed; `lock_memory_with` tests cover unlimited -> `Locked`, 8 MiB -> `NotLocked { limit: 8388608 }`, and a failing `mlockall` -> error; an e2e test starts a daemon with a hard `RLIMIT_MEMLOCK` of 8388608 and `lokr status --format json` contains `"memory":{"not-locked":{"limit":8388608}}`. The `Locked` path is unit-tested only: an unprivileged test cannot raise a hard limit.

#### Phase 3: A fake logind for every test daemon
**Model:** opus
- `crates/lokr/tests/common/logind.rs`: a zbus server on a private `dbus-daemon --session` that owns `org.freedesktop.login1` and serves the documented logind subset the daemon calls: `Manager.Inhibit` (returns a pipe fd and records whether it is held), `Manager.PrepareForSleep` signal, the `InhibitDelayMaxUSec` property (set short for tests), `Session` objects with `User` of type `(uo)` (the test uid, and uid + 1), sessions added after startup, `LockedHint` changes and the `Lock` signal driven independently, and releasing then re-taking the name with the bus alive.
- `crates/lokr/examples/fake-logind.rs` includes that module (`#[path]`) for the bash scenarios: prints the bus address to a file; `SIGUSR1` = sleep then wake, `SIGUSR2` = lock own session, `SIGHUP` = lock the other uid's session, `SIGTERM` = exit (the bus goes away).
- The example is built in its own cargo invocation and target dir (`$target/fake-logind`): building it with the bins would unify `lokr-daemon/test-seams` (the `lokr` dev-dependency) into the scenario daemon.
- `Env` (`crates/lokr/tests/common/mod.rs`) starts one per test and sets `DBUS_SYSTEM_BUS_ADDRESS` on every command; this covers the e2e, interop and stress suites, which all spawn through `Env`. `lib.sh` `sandbox` does the same for the scenarios and `docs.sh`; `otto scenarios` and `lib.sh` build the bins as today, then the example separately.
- No daemon change in this phase: the daemon does not read the bus yet, so every test still passes.
- **Success criteria:** `otto ci` green; a harness test does a method-call round trip to the private `org.freedesktop.login1`, takes an inhibitor fd and sees the fake record its release, sees a `LockedHint` change arrive as a `PropertiesChanged` signal, and shows a bogus `DBUS_SYSTEM_BUS_ADDRESS` fails to connect rather than reaching the host bus; `cargo tree -p lokr-daemon -e features` for the scenario build shows no `test-seams`.

#### Phase 4: Drop every key on sleep and screen lock
**Model:** opus
- `cargo add zbus` (tokio feature, no default async-io) to `lokr-daemon`; `logind.rs` per Architecture.
- `KeyStore::freeze`/`thaw`; `save_live` rename; the freeze timer; startup step 4 fatal; lost connection (stream end, error, or `NameOwnerChanged`) -> save, drop, exit 1.
- `CheckoutInfo.fix` in `lokr status`.
- e2e `crates/lokr/tests/logind.rs`: sleep drops keys and releases then re-takes the inhibitor; own-session lock (by `LockedHint`, and separately by `Lock`) drops keys; a session created after startup counts; other-uid lock does not; a checkout's edit made before sleep is in the archive after it; a save held past the deadline (checkout seam) still ends with keys dropped and the inhibitor released; an unlock paused across `PrepareForSleep(true)` is refused and leaves no key; a sleep during a screen-lock save freezes; `LockedHint` delivered as an invalidated property counts; logind releasing and re-taking its name with the bus alive makes the daemon drop keys and exit 1; killing the bus does the same; no bus at startup -> daemon exits 1 naming logind; after a screen lock, `status` shows the checkout's `fix: lokr unlock <archive>`.
- **Success criteria:** `cargo test -p lokr --test logind -- --test-threads=1` passes; with `save_live`'s call removed from the sleep path, the checkout-edit test fails; with the uid check removed, the other-uid test fails; with the deadline ignored, the held-save test fails; with `freeze` replaced by plain `lock_all`, the paused-unlock test fails.

#### Phase 5: Scenario, docs, live check
**Model:** sonnet
- `crates/lokr/tests/scenarios/26-key-custody.sh`: config `idle-timeout: 3s` drops a key; `SIGUSR1` to the fake drops keys and saves a checkout edit; `SIGUSR2` drops keys; `SIGHUP` does not.
- README: custody model (sleep, screen lock, wiping, memory lock), "Swap and hibernation" rewritten to what remains true, the root/physical limits, machine-hardening list; `### lokr status` (memory line); help `LOCK_LONG`, `STATUS_LONG`; `plugin/skills/lock/SKILL.md`, `plugin/skills/status/SKILL.md`.
- README also states the residuals under `memory: not locked`: live derived keys and password clones can reach swap before they are wiped, so swap must stay encrypted (D6).
- Live check on the installed daemon, on the author's yes: `otto install`; set `idle-timeout: 4h`; `lokr unlock` an archive; record the daemon PID and `busctl monitor --system --match "sender=org.freedesktop.login1"` output; author locks the screen; `lokr status` shows `unlocked: []` and the daemon PID is unchanged. The captured signal trace is compared with the fake's shape; a mismatch is fixed forward in the fake and the daemon.
- Approved by author: live screen-lock check on the installed daemon (2026-11-29)
- **Success criteria:** `otto scenarios` green; `26-key-custody.sh` fails against a build with Phase 4's `lock_all` call removed; the live check shows `unlocked: []` after the screen lock with the same daemon PID and a key cached just before.

## Acceptance Criteria

- [ ] `otto ci` passes and `otto scenarios` passes, including `26-key-custody.sh`.
- [ ] `cargo test -p lokr-core --test forget` passes; with `forget_derived_key` a no-op it fails with `the derived key is still cached`.
- [ ] `rg -n 'mlockall|global_allocator|PrepareForSleep|LockedHint' crates/lokr-daemon/src crates/lokr/src/bin/lokr-daemon.rs` lists each of the four names at least once.
- [ ] `lokr status --format yaml` on the installed daemon prints a `memory:` line.
- [ ] On the installed daemon, with a key cached just before, `idle-timeout` above the check's length and the same daemon PID throughout, after the author locks the screen, `lokr status --format json | jq -c .unlocked` prints `[]`.

Observed on main (branch `lokr` at 4f22911 plus the uncommitted Phase 1 tree, run 2026-11-29):

- `otto ci` -> `[ci] ✅ All CI checks passed!`; `ls crates/lokr/tests/scenarios/26-*` -> `No such file or directory` for `26-key-custody.sh` (cannot pass yet: Phase 5 writes it).
- `cargo test -p lokr-core --test forget` -> `test result: ok. 1 passed; 0 failed`; with `forget_derived_key` short-circuited to `return Ok(())`: `panicked at crates/lokr-core/tests/forget.rs:89:5: the derived key is still cached`.
- `rg -n 'mlockall|global_allocator|PrepareForSleep|LockedHint' crates/lokr-daemon/src crates/lokr/src/bin/lokr-daemon.rs` -> no output, rc 1 (cannot pass yet: Phases 2 and 4 add them).
- `lokr status --format yaml` -> `unlocked: []`, `checkouts: []`, `watchers:` and no `memory:` line (cannot pass yet: Phase 2 adds it).
- `lokr status --format json | jq -c .unlocked` -> `[]` with no key cached, which proves nothing yet (Phase 5 runs it after an unlock and the author's screen lock).

## Resolved Decisions

- D1 (2026-11-29, agent; race found by the panel, round 1): a checkout keeps its archive's key past the idle timeout from the moment it resolves the key, not only once registered: `starting` covers a long extraction. Without it, a checkout open longer than the timeout loses the key, and the expiry policy from 4f22911 deletes its edits. The key still goes on sleep, screen lock and `lokr lock`.
- D2 (2026-11-29, agent): a watcher does not keep its key. The author asked for a per-key idle timeout; a pinned watch key would never expire. After 60m idle, new downloads wait unarchived, and `lokr status` shows `waiting for key` with the fix, as after a restart. Exception, by design: idle expiry sets no lock mark, so if another archive with the same password still holds a key, the watch archive reopens by probing and the watcher keeps working.
- D3 (2026-11-29, agent; panel round 1 found the first draft let a key cross into sleep, contradicting G2): screen lock saves every live checkout, then drops keys, with no deadline. Sleep saves under a deadline of the logind delay max minus 5s, then drops keys whether or not the save finished, then waits for in-flight operations up to 1s before the delay max, then releases the inhibitor. Keys leaving the store is unconditional, and the store stays frozen until wake, so nothing re-caches a key in between (panel round 2). A checkout not saved by the deadline keeps its edits on tmpfs only until its expiry: with no key cached by then, the 4f22911 policy deletes them. Its `status` line shows unsaved edits and `fix: lokr unlock <archive>`, and the daemon logs its id at error. Residual: every operation still running at the end of the wait holds its own key clone into sleep (round 2 corrected the first draft's "one write-back"); the engine has no mid-write cancel; logged per operation, and named in Security. Chosen over "keys may cross sleep" because the author's stated threat is physical control of the machine, and a sleeping laptop is that case.
- D4 (2026-11-29, agent; `NameOwnerChanged` added from panel round 1): no logind at startup is fatal, and a lost connection saves, drops keys and exits 1. Lost includes logind losing or changing its bus name with the bus still up, which kills the inhibitor without ending the signal stream. A daemon that silently stopped watching would hold keys through a sleep. `Restart=always` brings it back when logind does.
- D5 (2026-11-29, agent): `mlockall` only when the hard `RLIMIT_MEMLOCK` is unlimited; otherwise the daemon runs and reports `memory: not locked`. Measured: the hard limit here is 8 MiB and the idle daemon's RSS is 9 MiB, so `mlockall` cannot succeed without a root-owned change (`LimitMEMLOCK=infinity` in a `user@.service` drop-in). Refusing to start would make lokr unusable until then; locking under a finite limit with `MCL_FUTURE` makes later allocations fail. The README names the drop-in.
- D6 (2026-11-29, agent), item 4, not built: refusing to start unless swap is encrypted or absent and hibernation is disabled. Why: (a) after Phases 1-4, keys leave the store before any sleep, hibernation included (save residual in D3), and freed copies are zeroed, so what can still reach disk is data in use: checkout files on tmpfs, which swap can page out, and, under `memory: not locked` (this machine, D5), a live derived key or password clone paged out mid-operation; (b) proving "every swap device is encrypted" means walking swap files and partitions through LVM and dm-crypt, zram, and crypttab random-key swap; a wrong answer either refuses a safe machine or passes an unsafe one; (c) this machine passes today (zram plus a swap file on the LUKS root; `/sys/power/disk` is `[disabled]`). Stays an operator precondition in the README.
- D7 (2026-11-29, agent): every test daemon talks to a fake logind on a private bus, never the host's. Otherwise a screen lock during `otto ci` drops the test daemons' keys and fails the run. The fake models the documented logind API (Session `LockedHint` via `PropertiesChanged`, `Lock`, `User (uo)`); GNOME Shell 50.1 on this machine calls `SetLockedHintAsync(locked)` (`/usr/lib/gnome-shell/libshell-18.so`). A live trace is captured in Phase 5 rather than before Phase 3: capturing one needs the author to lock the screen, and Phase 5's live check needs that anyway.
- D8 (2026-11-29, agent; panel round 1 must-fix 1 and 2): the derived key is forgotten when the last keyed operation in flight ends, not at key drop. A drop-time forget is undone by any operation that derives after it (`aes.rs:227-228`), and it misses derivations that never reach a drop (a failed `insert`, a replaced key). A failed forget is logged at error and does not fail the request: the caller's operation succeeded, and the next operation's guard tries again.
- D10 (2026-11-29, agent; panel round 2): the live GNOME trace stays in Phase 5. The seats split (Architect: capture first; Staff Engineer: deferral fine, GNOME 50.1 `screenShield.js` and systemd's setter check out); the doc reads `User` per signal and accepts `LockedHint` both as a changed and as an invalidated property, so the shape risk left is small and fixed forward.
- D9 (2026-11-29, agent; panel round 1, deferred items): not in this plan: wall-clock `last_used` lets a backward clock step extend a key (low impact at 60m; revisit if the timeout becomes an access cutoff); a rollback procedure for a paired-binary downgrade (protocol unreleased; no compat shims per the owner's standard).

## Alternatives Considered

### Fork sevenz-rust2 to zero its cache
- **Description:** patch `derive_key_cached` and `Password` to zeroize; `[patch.crates-io]` to a vendored copy.
- **Pros:** fixes the copies at the source.
- **Cons:** about 10k lines vendored or a fork to keep current; `Password` is `Clone` and `Debug` all through the crate.
- **Why not chosen:** `forget_derived_key` plus the wiping allocator cover both copies from outside, with a test that reads memory to prove the first.

### Pin every key while its watcher runs
- **Why not chosen:** D2.

### Drop keys on screen lock without saving checkouts
- **Why not chosen:** D3.

### Make `mlockall` mandatory
- **Why not chosen:** D5.

## Technical Considerations

### Dependencies
- New: `zbus` (lokr-daemon; lokr dev-dep for the fake), nix feature `mman`. Added with `cargo add`.
- Test-time: `dbus-daemon` binary (`/usr/bin/dbus-daemon` here; Ubuntu CI runners ship dbus).

### Blast Radius
- This repo only. Both bins change (wire type `StatusReport`); protocol unreleased, no version bump.
- Operator follow-ups, not plan steps: the `user@.service` memlock drop-in, and the machine hardening list.

### Performance
- Wiping on free adds a `memset` per freed block; lokr's hot path is AES and LZMA, much slower per byte. Unmeasured; Phase 2 records `08-large-file.sh` before and after.
- `forget_derived_key` runs one KDF round and a 1-byte encode, plus the crate's LZMA header encode, once each time the in-flight count reaches 0; it runs outside the `KeyStore` mutex. A repeated operation on one archive now derives its key again (2^19 SHA-256 rounds) instead of hitting the cache. Phase 2 measures `lokr lock` and records it.
- Idle sweep: one mutex take per second.

### Security
- Gains: keys absent during sleep, hibernation and screen lock; at most `idle-timeout` after last use otherwise; no derived key once no operation is running; freed buffers zeroed; no swap when the limit allows.
- Unchanged limits: root, the unlocked session, a tampered boot chain, weak passwords. An operation in flight when keys drop keeps its own `ArchiveKey` clone and cipher state until it ends (on sleep, every operation still running at the end of the wait, D3); the clone is wiped on free. sevenz-rust2's `aes` 0.9 dependency has no `zeroize` feature, so round keys in a live cipher are wiped only when freed from the heap. Stack residue of derived keys in worker threads is not wiped (no portable way); it is overwritten by later calls and covered by `mlockall` where active.
- Spoofed logind signals: a match rule filters broadcasts only, and any local client may send a unicast signal to the daemon. So the daemon resolves logind's unique name at connect (`GetNameOwner`, after subscribing) and drops, at warn, any logind signal from another sender and any `NameOwnerChanged` not from the bus itself. A spoof does nothing (audit round 3).

### Testing Strategy
- Unit: allocator, `lock_memory_with`, idle, KeyStore.
- Memory proof: `tests/forget.rs` scans its own image for the derived key.
- E2E: fake logind (Phase 3) drives sleep, lock, other uid, lost bus.
- Scenario `26-key-custody.sh` per CLAUDE.md, proven to fail with the feature reverted.
- Live: screen lock on the installed daemon, on the author's yes.

### Rollout Plan
- `otto install` restarts the daemon (keys dropped, as always). No migration: no config key is required.

## Risks and Mitigations

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Operations outlast the sleep wait | Low | their key clones in RAM through that sleep | store frozen at the deadline, no new keyed work; each straggler logged at error |
| GNOME stops setting `LockedHint` | Low | screen lock stops dropping keys | also handle `Session.Lock`; live check in Phase 5 |
| Wiping slows large adds | Med | slower adds | measured in Phase 2; revisit if > 10% on `08-large-file.sh` |
| CI runner has no `dbus-daemon` | Low | e2e tests fail | runner ships dbus; the failure names the missing binary |
| Idle drop surprises a watcher user | Med | downloads wait unarchived | status shows `waiting for key` and the fix |
| logind gone for good (container, no systemd) | Low | daemon restart loop, never answers | exit message names logind; `Restart=always` with `RestartSec=5` stays under the start limit |

## Open Questions

None.

## References
- `README.md` "Custody model", "Swap and hibernation"
- `crates/lokr-daemon/src/keystore.rs`, `harden.rs`, `checkout/expiry.rs`, `lib.rs`
- `sevenz-rust2-0.27.0/src/encryption/aes.rs` (`derive_key_cached`)
- logind D-Bus API: `org.freedesktop.login1` Manager `Inhibit`, `PrepareForSleep`; Session `LockedHint`, `Lock`
