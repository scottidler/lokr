# Implementation notes: key custody hardening

## Phase 1: Idle timeout and derived-key overwrite
### Design decisions
- `Operation` guard with an injectable `Tracker` (count, condvar, forget fn): `crates/lokr-daemon/src/operation.rs`. The global tracker runs `forget_derived_key`; tests build their own with a counting or slow forget, so "forget only on the second drop" and "wait_idle after the last forget" are tested without touching the real cache.
- `Operation::run(work)` wraps the guard instead of a `let _operation` binding: the repo lint ("Deny _variable binding pattern") rejects `_name` bindings. Used in `on_worker`, `watch/worker.rs::archive_batch`, `expiry::expire` and `expiry::save_on_shutdown`; the guard is created inside the blocking closure, never around an `.await`.
- `Checkouts::start` returns a private `Starting` RAII pin (`checkout.rs`); `checkout` pins from entry until it returns, and `live_archives` merges live and starting archives (D1).
- `custody::unlock_with` refuses the insert with a named error when `KeyStore::generation()` moved during `check_password`, instead of looping: a lock ordered after the check began must win, and a retry would re-cache the key the user just dropped. Any `lokr lock` (single or all) bumps the generation, so an unlock overtaken by any lock is refused; the user runs `lokr unlock` again.
- Drop-time `forget_cached_derived_key` removed from `keystore.rs`; the guard owns the forget (D8).
- `crates/lokr-daemon/tests/inflight.rs` is its own test binary (one test) with a copy of the `/proc/self/mem` scan from `lokr-core/tests/forget.rs`. `sha2` added as a lokr-daemon dev-dependency with `cargo add`.

### Deviations
- The doc's Phase 1 names `save_live`; that rename is Phase 4, so the guard is in `expiry::save_on_shutdown` (same function, current name).
- `Operation::run` plus a split-out inner function replaces the "create the guard" binding wording, because of the `_variable` lint (same effect, correct seam).
- README's "There is no idle timeout" bullet is replaced, and the example yml does not claim sleep or screen-lock drops (Phase 4 builds those).

### Tradeoffs
- Refuse a stale unlock vs retry like a key-version change: refuse, per the doc's "refuses the insert".
- Pin in `Checkouts::checkout` (entry) vs around the caller's `resolve_key`: entry is the seam `Checkouts` owns; the gap between resolve and entry is far below any timeout because resolving restarts the clock.
- Each request now runs one extra 1-byte encode (KDF power 0) when it ends as the last operation, `status` included; accepted per D8.

### Open questions
- None.

## Phase 2: Wipe freed memory, lock all memory
### Design decisions
- `WipeOnFree<A: GlobalAlloc>(pub A)`: `crates/lokr-daemon/src/wipe.rs`. `dealloc` zeroes `layout.size()` bytes with `zeroize` (volatile plus fence), then calls the inner `dealloc`; `alloc`/`alloc_zeroed` forward; `realloc` is the trait default, so a moved block is wiped and a failed grow leaves the old block untouched. Installed as `#[global_allocator] static ALLOCATOR: WipeOnFree<System>` in `crates/lokr/src/bin/lokr-daemon.rs` only.
- Allocator tests (`crates/lokr-daemon/src/wipe/tests.rs`) call a local `WipeOnFree(Recording)` directly instead of installing a global: the recording inner allocator checks every byte of each block as its `dealloc` runs, and can refuse one size to model the failed grow. Tests run in parallel threads without sharing state.
- `harden::lock_memory()` / `lock_memory_with(get, set, lock_all)`: `crates/lokr-daemon/src/harden.rs`. Hard `RLIM_INFINITY`: raise soft to unlimited when it is not already, then `mlockall`; any of the three failing is fatal (the daemon would hold keys in swappable memory while reporting otherwise). A finite hard limit: warn with the `LimitMEMLOCK=infinity` drop-in fix, return `NotLocked { limit: hard }`. The flags are `MlockAllFlags::from_bits_retain(libc::MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT)` through nix's `mman` feature and its `libc` re-export, so no direct `libc` dependency was added to lokr-daemon.
- `lokr_ipc::MemoryLock` beside `StatusReport`; `StatusReport` loses its unused `Default` derive. `Daemon::new` takes the `MemoryLock` as a required argument (`run` passes the startup result; server unit tests pass a `NOT_LOCKED` constant), so no daemon can report a lock state nobody measured.
- CLI: `lokr::output::MemoryView` (`#[serde(untagged)]`): JSON serializes the wire `MemoryLock` unchanged, YAML a sentence. `output::exact_bytes` prints the limit in the largest 1024 unit that divides it exactly (`8 MiB`), because `human_bytes` would print `8.00 MiB` and the Data Model says `8 MiB`. `memory` is the last field of `status`, so existing pinned lines do not move.
- Test harness: `Env::start_daemon_with_memlock(soft, hard)`; the spawn helper's `nofile: Option<..>` became `limits: &[(Resource, soft, hard)]`, each set in a `pre_exec`. The e2e test is `status_reports_memory_not_locked_under_a_finite_memlock_limit` in `crates/lokr/tests/custody.rs` (JSON line, YAML line, and the warn line in the daemon log).
- Status surfaces updated now because the output changed: `STATUS_LONG`, README `### lokr status` (sentence, example line, JSON shape), `plugin/skills/status/SKILL.md` (example and a `memory` bullet). The README "Swap and hibernation" first paragraph said "lokr does not call `mlockall`" and that freed copies are never zeroed, both false after this phase; it was replaced with what is true now. The full rewrite stays in Phase 5.

### Deviations
- README "Swap and hibernation": one paragraph corrected in this phase, not left false until Phase 5 (Phase 5 still owns the rewrite, the custody bullets and the machine-hardening list).
- `lock_memory_with` takes `getrlimit`, `setrlimit`, `mlockall` closures as specified; the production `mlockall` goes through `nix::sys::mman::mlockall` with `from_bits_retain` rather than a raw `libc::mlockall` call: same syscall and flags, and the error is the `nix::Result` the other two closures return (same effect, correct seam).

### Tradeoffs
- `zeroize` (volatile byte stores) vs `ptr::write_bytes` plus a fence: `zeroize`, per the doc; plain stores before `free` are eligible for dead-store elimination.
- Fatal on a failed `getrlimit`/`setrlimit` under an unlimited hard limit vs warn and run unlocked: fatal, since neither can fail in practice and a silent downgrade is what G4 exists to prevent.

Measurements, scenario debug build (`target/scenarios`, codec crates at opt-level 3), 64-core desktop, nothing else running, before = faeb7c2, after = this phase. Harness: a scratch script ran `08-large-file.sh` with `LOKR_BIN_DIR` pointed at a saved copy of each build, timestamped each step line, and polled the daemon's `/proc/<pid>/status` VmHWM every 0.2s; `lokr lock` was timed 10 times, each after a fresh `lokr unlock` of a one-file archive.

| | before | after |
|---|---|---|
| `08-large-file.sh` wall | 516.9 s | 525.5 s (+1.7%) |
| add step (1.1 GiB) | 484.0 s | 491.5 s (+1.5%) |
| get step | 31.8 s | 32.9 s |
| daemon VmHWM over the scenario | 110892 KiB | 110932 KiB |
| `lokr lock` with a key cached (10 runs) | 10 ms (10,10,10,10,10,10,10,10,10,11) | 22 ms median (22,23,24,21,21,21,21,23,23,22) |

- Under the Risks table's 10% revisit line for `08-large-file.sh`.
- `lokr lock` doubles, and the cause is measured: `forget_derived_key` (run when each request's last `Operation` guard drops) frees about 93 MiB per call, including one 67108872-byte block (the header encoder's LZMA dictionary), counted with a probe global allocator in a throwaway test. The encoder touches almost none of that block; the wipe writes every byte, so the kernel faults in 64 MiB of pages before the `munmap`. In-process probe: 10.5 to 11.6 ms per forget without the wipe, 15.4 to 15.9 ms with it. Daemon RSS confirms the touch: VmHWM right after startup (one `status` request, so one forget) is 16100 KiB before and 78800 KiB after; VmRSS returns to 16544 KiB, the pages go back on `munmap`.

### Open questions
- Every request now peaks the daemon about 64 MiB above its idle RSS for a few ms, because the wipe touches the forget's never-used LZMA dictionary. Fix candidates, both outside this phase: have `forget_derived_key` write its throwaway archive without LZMA header compression (if sevenz-rust2's writer allows it), so the 64 MiB block is never allocated; or skip wiping blocks large enough to be `mmap`-served, since `munmap` takes them out of the process (their old contents then sit in free physical RAM until the kernel reuses and zeroes them, which matters for the physical-access threat). The first keeps the full wipe guarantee.
