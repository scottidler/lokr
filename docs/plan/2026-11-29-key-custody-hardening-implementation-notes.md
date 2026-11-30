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

## Orchestrator: Phase 2 open question resolved

### Design decisions
- 64 MiB peak per request (Phase 2 open question): chose option A, `forget_derived_key` writes its throwaway archive without the LZMA header encoder, if sevenz-rust2's writer allows it. Option B (skip wiping mmap-sized blocks) leaves freed contents in physical RAM, which is the physical-access threat this plan targets. Folded into the Phase 5 dispatch; if the writer cannot do it, Phase 5 records that here and the behavior stays as measured.

### Deviations
- None.

### Tradeoffs
- A vs. B: A keeps the full wipe guarantee; B trades it for memory.

### Open questions
- None.

## Phase 3: A fake logind for every test daemon
### Design decisions
- `FakeLogind` (`crates/lokr/tests/common/logind.rs`): spawns `dbus-daemon --session --nofork --nopidfile --address=unix:path=<tempdir>/bus --print-address` and treats the printed address as the ready signal; serves `org.freedesktop.login1` on a zbus connection run by a two-worker tokio runtime the fake owns. Every control is a blocking method (`block_on` inside), so sync tests and the example drive it without a runtime of their own. The bus child gets `PR_SET_PDEATHSIG=SIGKILL` and an empty signal mask in `pre_exec`, so it dies with its parent and does not inherit the example's blocked control signals.
- Inhibitor tracking: `Manager.Inhibit` makes an `O_CLOEXEC | O_NONBLOCK` pipe, keeps the read end, hands out the write end. A read of 0 means every copy of the fd is closed (released), `EAGAIN` means held, so no poll feature is needed. `CLOEXEC` keeps a test's spawned children from inheriting the fake's copy. `inhibitors()` returns every call with what/who/why/mode/held; `sleep_delays_held()` / `wait_sleep_delays_held(n, timeout)` count delay inhibitors on `sleep`, as logind does.
- Controls for Phase 4: `prepare_for_sleep(bool)`, `sleep_and_wake()` (true, wait for delay inhibitors up to the delay max, false; returns whether they were released in time), `add_session(uid)` (served live, announced with `SessionNew`), `set_locked_hint` (value in `changed`), `invalidate_locked_hint` (name in `invalidated`, the value then readable by `Get`), `screen_lock` (a fresh false -> true edge), `lock_signal` / `unlock_signal` (leave `LockedHint` alone), `release_name` / `take_name` (bus alive), `kill_bus`. `start_with(delay_max)` sets `InhibitDelayMaxUSec`; `start()` uses `DEFAULT_INHIBIT_DELAY_MAX` = 12s.
- Sessions: `OWN_SESSION` "1" (the process uid) and `OTHER_SESSION` "2" (uid + 1) at logind's real paths (`/org/freedesktop/login1/session/_31`, systemd's label escape), with `Id`, `User (uo)` (`/org/freedesktop/login1/user/_<uid>`) and `LockedHint` read from shared state on every `Get`. `LockedHint` is declared `emits_changed_signal = "false"` because the fake emits `PropertiesChanged` itself, choosing changed vs invalidated per control.
- `Env` owns one `FakeLogind` per test (`Env::new`), `Env::command` sets `DBUS_SYSTEM_BUS_ADDRESS` on every command, and `Env::logind()` / `logind_mut()` expose the controls. The e2e, interop and stress suites all build through `Env`, so they are all covered.
- `crates/lokr/examples/fake-logind.rs` includes the module with `#[path]`, blocks its control signals before any thread starts, and takes them with `sigwait` in a plain loop: `SIGUSR1` `sleep_and_wake`, `SIGUSR2` `screen_lock` of the own session, `SIGHUP` `screen_lock` of the other uid's, `SIGTERM`/`SIGINT` exit (dropping the fake kills the bus). The address file is written through a `.partial` rename so the bash reader never sees half of it.
- `.otto.yml` `scenarios` and `lib.sh` `bins` build the example with `CARGO_TARGET_DIR="$target/fake-logind" cargo build --locked -p lokr --example fake-logind` after the bins, exporting `LOKR_FAKE_LOGIND`. `lib.sh` `sandbox` runs `start_logind` (waits for the address, exports `DBUS_SYSTEM_BUS_ADDRESS`), `cleanup` runs `stop_logind`, and `logind_signal SIG` is the hook Phase 5's scenario will use. `docs.sh` goes through `sandbox`, so it is covered.
- Harness tests: `crates/lokr/tests/harness.rs` (8 tests plus an ignored child-process probe). The bogus-address proof runs this test binary again as a child with `DBUS_SYSTEM_BUS_ADDRESS` set and only the ignored `system_bus_probe` selected, which calls `zbus::Connection::system()` the way the daemon will. That way the variable is read the real way without `set_var` in a multi-threaded test process. Checked that the test bites: with the probe pointed at `/run/dbus/system_bus_socket` it reaches the host bus and the test fails.
- Evidence that the scenario build has no `test-seams`: `CARGO_TARGET_DIR=target/scenarios cargo tree -p lokr-daemon -e features | grep -c test-seams` gives `0`; `cargo tree -p lokr -e normal,build,features -i lokr-daemon` shows only `lokr-daemon feature "default"`; the lokr-daemon fingerprint features are `[]` in `target/scenarios` and `["test-seams"]` in `target/fake-logind`, which shows the separate target dir is needed; `grep -c -a LOKR_TEST_` gives 0 on `target/scenarios/debug/lokr-daemon` and 1 on `target/debug/lokr-daemon`.

### Deviations
- `cargo add` resolved zbus 6.5.0. In 6.x the builder methods (`address`, `serve_at`, `name`, the proxy builder's `destination`/`path`) return `Self` and report errors from `build`. Features: `tokio`, `service` (the fake's `#[interface]`s), `proxy` (the harness client), no defaults, so no zruntime backend is built. Phase 4's `lokr-daemon` dependency needs `tokio` plus `proxy` at least.
- Extra dev-dependencies on `lokr`, added with `cargo add`: `tokio` (workspace, `rt-multi-thread`, `signal`, `sync`, `time`, `macros`) for the fake's runtime and the harness timeouts, and `futures-util` (no defaults) for `StreamExt::next` on zbus signal streams.
- The fake serves somewhat more of the documented logind API than the phase lists: `ListSessions`, `GetSession`, the `SessionNew` signal, `Session.Unlock` and `Session.Id`. They cost little, and Phase 4's daemon may use them to find sessions that already exist at startup.
- The example also exits on `SIGINT`, not only `SIGTERM`, so a Ctrl-C on a hand-run fake does not leave its bus running.

### Tradeoffs
- `SIGUSR2`/`SIGHUP` lock with `LockedHint` vs the `Lock` signal: `LockedHint`, because that is what GNOME Shell 50.1 does on this machine (D7). Each signal is a fresh false -> true edge, so it can be repeated. Phase 4's e2e tests drive `Lock` separately through `lock_signal`.
- A fake per `Env` vs one per test binary: per `Env`, so each test owns its bus and a `kill_bus` or name release cannot leak into another test. The cost is one `dbus-daemon` start per `Env`, most of them in tests that never start a daemon. `otto ci`'s test task still finished in 1m40s.
- `release_name` keeps the inhibitor fds the fake already handed out, where a restarted logind would drop them. The daemon is supposed to treat losing the name as fatal on its own (D4), so the fake does not do that work for it.
- Default delay max of 12s: long enough that "delay max minus 10s" (Architecture) and "minus 5s" (D3) both stay positive, and short enough that a test holding its inhibitor to the end waits at most 12s. Phase 4 can pick any value with `start_with`, but must first settle which margin the doc means, because the two disagree.

### Open questions
- `crates/lokr/tests/skeleton.rs` starts `lokr-daemon` directly in two tests (`daemon_without_runtime_dir_exits_1`, `malformed_config_is_loud_in_both_bins`) instead of going through `Env`, so neither has the fake's bus. Both exit before startup step 4 today (no `XDG_RUNTIME_DIR`, bad config). If Phase 4 connects to logind before either check, they would reach the host's system bus. Phase 4 should either keep step 4 after both checks or point those two spawns at a bogus `DBUS_SYSTEM_BUS_ADDRESS`.
- The doc gives two sleep margins: Architecture says the freeze timer fires at "delay max - 10s", and D3 says "minus 5s". Phase 4 should settle which one before it writes the timer.
