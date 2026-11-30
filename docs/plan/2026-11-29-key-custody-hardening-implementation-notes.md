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

## Phase 4: Drop every key on sleep and screen lock
### Design decisions
- Sleep margins (orchestrator ruling on the Phase 3 open question): D3 governs. `logind::FREEZE_MARGIN` = 5s and `RELEASE_MARGIN` = 1s, measured from `PrepareForSleep(true)`: freeze at the save's end or delay max - 5s, whichever is first; wait for in-flight operations until delay max - 1s; then close the fd. `logind::deadlines` saturates, so a delay max under 5s (logind's own default is 5s) freezes at once with no save. The Architecture sleep-sequence line said "delay max - 10s"; that was a doc defect and the line now reads "delay max - 5s" in the design doc.
- `crates/lokr/tests/skeleton.rs` (orchestrator ruling on the other Phase 3 open question): `run` and `daemon_without_runtime_dir_exits_1` set `DBUS_SYSTEM_BUS_ADDRESS` to `unix:path=<scratch>/no-such-bus` (`bogus_system_bus`), so neither direct `lokr-daemon` spawn can reach the host bus whatever the startup order.
- `logind::Watch` (`crates/lokr-daemon/src/logind.rs`): four `MessageStream::for_match_rule` subscriptions taken before the inhibitor, so no signal is missed: `PrepareForSleep` on the manager path, `PropertiesChanged` and `Session.Lock` under the path namespace `/org/freedesktop/login1/session` (sessions created later count), each with sender `org.freedesktop.login1`, and `NameOwnerChanged` from the bus with arg0 `org.freedesktop.login1`. zbus's client-side match passes any well-known sender; the bus does the sender filtering, which is what the doc's Security note relies on. Proxies are built with `CacheProperties::No`, so `LockedHint` and `User` are read per signal.
- Run loop: one `tokio::select!` over the four streams. A session signal spawns its own task (`spawn_session_check`) that reads `User` (and `LockedHint` when only invalidated) and runs `screen_lock` (`save_live` then `lock_all`) on a blocking worker, so the loop stays free to see a sleep that arrives mid screen-lock save. `PrepareForSleep(true)` moves the inhibitor fd into a spawned `sleep_sequence` task; `PrepareForSleep(false)` aborts that task if it still runs (dropping its fd), thaws, and takes a new inhibitor. A failed re-inhibit is treated as a lost logind.
- Lost logind: the stream ending or erroring, or any `NameOwnerChanged` for the name, breaks the loop; then `save_live(.., "lost logind")` and `freeze` on a worker, and `run` returns the error. `lib.rs` passes the logind task's result through the server's shutdown future: `server::serve` is now generic over the shutdown future's output and returns it, so `run` gets `Some(report)` on a lost logind, goes through the normal shutdown (watchers, `save_live(.., "shutdown")`, socket removed), and returns the report, so `main` prints `Error: lost the connection to logind: ...` and exits 1.
- Startup step 4: `runtime.block_on(logind::Watch::connect(uid))` after the watchers start and before `bind_socket`, wrapped in "lokr-daemon does not start without logind: it drops every key on sleep and screen lock". `connect` reads `InhibitDelayMaxUSec`, which fails when nobody owns the name, so a bus without logind is fatal too.
- `KeyStore::freeze`/`thaw`/`is_frozen` (`keystore.rs`): `freeze` is `lock_all` plus a `frozen` flag; while frozen, `insert` fails with "the machine is going to sleep, so no key for <archive> is cached; run lokr unlock after it wakes", `key` returns `None`, and `distinct_passwords` is empty, so a probe has no candidates. The frozen insert fails before the version bump.
- `Operation` labels (`operation.rs`): `Operation::begin(label)` / `Operation::run(label, work)`; the tracker keeps a `BTreeMap<id, label>` under the same mutex as before (the count is its length), and `operation::in_flight_labels()` lists what is still running. Labels: `request <subject>` (the existing `request_subject`, so the kind and archive), `watch batch <archive>`, `expiry of checkout <id>`, `save_live (<why>)`. `sleep_sequence` logs each label at error when `wait_idle` times out, as the Architecture's Residual paragraph asks.
- `expiry::save_on_shutdown` renamed to `expiry::save_live(keys, checkouts, why) -> Vec<String>`: returns the ids whose edits stay on tmpfs (a `NoKey` settle or an error), each already logged at error with `why`. The unit test was renamed to `save_live_saves_with_cached_keys_only_and_names_the_unsaved` and gained a frozen-store case.
- `CheckoutInfo.fix` (`lokr-ipc`): set by `server::status` to `lokr unlock <canonical archive>` for each checkout whose archive has no key. Checkouts are read and hashed before the key mutex is taken. The CLI's `CheckoutView::of` shows the daemon's fix with the archive rewritten through `status_path`, so YAML reads `~/...` like the `archive` line and JSON keeps the canonical path; a keyed checkout has no `fix` key at all.
- Two new test seams, both through `LOKR_TEST_SEAM_HOOK` under `test-seams`: `write-back <temp>` (the checkout `WriteHooks::before_rename`, which was `none()`) holds a settle's write-back; `before-unlock <archive>` (`seams::unlock_seam_for_daemon`, `Daemon::with_unlock_seam`) runs at the start of each `unlock`, before it reads the generation and key version. Existing seam scripts ignore unknown points, and `otto ci` stayed green.
- E2E `crates/lokr/tests/logind.rs`, 14 tests, delay max 12s (the fake's default): sleep drops keys, releases and re-takes the inhibitor, and an unlock after wake caches again; own-session lock by `LockedHint`, by `Lock`, by an invalidated `LockedHint`; a session added after startup; other uid's lock by all three (waits until the daemon logged three decisions either way, then checks the key is still there); a checkout edit before sleep is in the archive after it; a write-back held past the deadline; an unlock paused before its checks across `PrepareForSleep(true)`; a sleep during a held screen-lock save; name released and re-taken; bus killed; no bus at startup; the checkout `fix` line after a screen lock (JSON and YAML).
- Break-the-code checks, each reverted before the commit (the file diffed equal to a saved copy after each):
  - `save_live` call removed from `sleep_sequence`: `a_checkout_edit_made_before_sleep_is_in_the_archive_after_it` FAILED at the archive-content assert.
  - uid check removed (`owner != uid && false`): `another_uids_session_lock_does_not_drop_keys` FAILED, `assertion left == right failed: another uid's lock dropped keys`.
  - deadline ignored (freeze timer pushed out by an hour): `a_save_held_past_the_deadline_still_drops_keys_and_releases_the_inhibitor` FAILED, `the inhibitor was still held at the delay max (12.017649981s)`.
  - `freeze` replaced by `lock_all` in `sleep_sequence`: `an_unlock_paused_across_prepare_for_sleep_is_refused_and_leaves_no_key` FAILED, `assertion left == right failed: the paused unlock succeeded`.
- Published surfaces: `UNLOCK_LONG` (sleep and screen lock drop every key), `STATUS_LONG` (the checkout `fix` line), the `keys:` comment in `lokr.example.yml`, README `### lokr unlock` and `### lokr status` (one sentence each), `plugin/skills/status/SKILL.md` (a `fix` bullet). The custody model and "Swap and hibernation" rewrite stays in Phase 5.

### Deviations
- A lost logind ends with `KeyStore::freeze`, not plain `lock_all` as the Architecture's Lost-logind paragraph says: between the loss and the process exit a request could otherwise cache a key again. Strictly stronger; the shutdown save that follows finds no key either way.
- `Watch::run` returns `Result<Infallible>`, not `Result<()>`: the doc says it "returns only on a lost connection", and the type now says so (same effect, the type checks it).
- `Operation::begin`/`run` take a label: the Architecture asks that each straggler be logged "with its kind and archive", which the Phase 1 guard could not name. Every caller passes one.
- `server::serve` is generic over its shutdown future's output (was `Output = ()`), to carry the lost-logind error back to `run`; the existing server test is unchanged.
- The paused-unlock test pauses at a new `before-unlock` seam at the start of the request, not at Phase 1's `before_insert` hook: an unlock paused after `check_password` is already refused by the Phase 1 generation check whether or not the store freezes, so that test could not tell `freeze` from `lock_all` (the success criterion's break-the-code check). The case only `freeze` catches is an unlock that reads the generation after the drop and inserts before the sleep.
- Help, yml, README and status-skill lines changed in this phase where its behavior is visible (the orchestrator's scope); the README custody rewrite is still Phase 5.

### Tradeoffs
- A spawned task per session signal vs reading `User` inline in the loop: spawned, so a slow `Get` or a long screen-lock save never delays a `PrepareForSleep` behind it.
- Abort the sleep task at wake vs await it: abort. Wake means the sleep is over or was cancelled; the fd drops with the task, and a blocking save it started keeps running on its worker.
- Freeze lasts until `PrepareForSleep(false)`: a request between the freeze and wake fails with the going-to-sleep message rather than waiting.

### Open questions
- None.

## Phase 5: Scenario, docs, live check
### Design decisions
- `crates/lokr/tests/scenarios/26-key-custody.sh`: one daemon with `keys.idle-timeout: 3s` proves the idle drop; it is then restarted with `1h`, so only a signal can drop a key. `SIGUSR1` (sleep) with a checkout edit made before it: waits for the log lines `logind: sleep save done` and `logind: woke up`, asserts `unlocked` is empty, unlocks again, checks in, and `get`s the file to compare the edit byte for byte. `SIGUSR2` (own session lock) drops the key. `SIGHUP` (other uid) is waited on through the daemon log line ending `; ignored`, then the key must still be there. Waiting on the log, not a sleep, keeps the negative case from passing before the daemon has seen the signal.
- Break-the-code, reverted after each (`logind.rs` diffed clean): with the `freeze()` calls in the sleep path and the `lock_all` in `screen_lock` removed, the scenario fails at `eq sleep dropped every key: want <0>, got <1>`; with only `screen_lock`'s `lock_all` removed it fails at `wait_for the screen lock dropped the key: not true after 20s`.
- `forget_derived_key` (`crates/lokr-core/src/engine/crypto.rs`) no longer calls `writer.finish()`. sevenz-rust2 0.27 builds its header LZMA encoder in `finish` with `EncoderConfiguration::new(EncoderMethod::LZMA)` and no option reaches it (`set_encrypt_header(false)` still compresses the header), so the 64 MiB dictionary cannot be turned off on that path. The derivation happens when the entry's AES encoder is built in `push_archive_entry`, so the writer is simply dropped unfinished. `cargo test -p lokr-core --test forget` passes, and fails with `the derived key is still cached` when the body is `return Ok(())`.
- Measurements (release build, one key cached before each `lokr lock`, 10 runs): `lokr lock` median 3 ms with the change (2-3 ms), 17 ms before (16-21 ms). Daemon VmHWM on a fresh daemon: 8372 kB before a `status` request and 9196 kB after, with the change; 8512 kB and 73744 kB before it.
- README: custody model bullets for sleep, screen lock, lost logind, wiping and the memory lock; limits (root, unlocked session, physical control of a running unlocked machine, boot chain, weak password, in-flight clone); "Swap and hibernation" rewritten to the residuals that remain (tmpfs checkout data, live derived key and password clones under `memory: not locked`); new "Machine hardening" subsection with the `user@.service.d` `LimitMEMLOCK=infinity` drop-in. The heading "Swap and hibernation" is kept because `lokr status` output and tests quote it.
- `LOCK_LONG` and `plugin/skills/lock/SKILL.md` say the daemon also drops keys on sleep, screen lock and idle timeout. `STATUS_LONG`, `### lokr status`, and the status skill already carried the memory line and the `fix` text from Phases 2 and 4; no change needed.

### Deviations
- The live check and `otto install` are not run here: they need the author at the keyboard; the orchestrator runs them.
- `forget_derived_key` drops the writer instead of finishing it, rather than choosing a no-header-compression method: the crate offers none.
- The drop-in path `/etc/systemd/system/user@.service.d/memlock.conf` and the log-out step come from systemd's documented drop-in mechanism and are not verified on this machine (a root change, not made).

### Tradeoffs
- Log-line waits in the scenario vs fixed sleeps: log lines, which pin the exact daemon decision; the cost is coupling to three log messages in `logind.rs`.
- Dropping the writer unfinished vs patching the crate: no vendored code, and the throwaway archive is never read.

### Open questions
- None.

## Orchestrator: live check and acceptance criteria (2026-11-29)

### Design decisions
- Live trace captured with `gdbus monitor --system --dest org.freedesktop.login1`: `busctl monitor --system` needs root (`BecomeMonitor failed: Access denied`). gdbus subscribes to broadcast signals with a match rule, as the daemon does, so it sees the same signals.
- Captured on GNOME 50.1, session `_33`: lock -> `PropertiesChanged ('org.freedesktop.login1.Session', {'LockedHint': <true>}, @as [])`; no `Session.Lock` signal; unlock -> `Session.Unlock ()` then `LockedHint: <false>`. This matches the fake's changed-property form (Phase 3). No fix forward needed (D7, D10).
- Daemon log: `logind: screen lock (LockedHint on /org/freedesktop/login1/session/_33); saving checkouts, then dropping every key`, `save_live (screen lock): 0 checkouts`, `logind: screen lock dropped 1 keys`.
- `idle-timeout: 4h` was set for the check, then `~/.config/lokr/lokr.yml` was restored to its prior content (default 60m).

### Deviations
- `busctl monitor` -> `gdbus monitor` for the trace (root required; see above).

### Tradeoffs
- None.

### Open questions
- None.

### Acceptance criteria
- `otto ci` and `otto scenarios` (incl. `26-key-custody.sh`): PASS (Phase 5: `✅ All CI checks passed!`, `scenarios: 24 passed`).
- `cargo test -p lokr-core --test forget`, and fails with forget a no-op: PASS (Phase 5).
- `rg -n 'mlockall|global_allocator|PrepareForSleep|LockedHint' ...`: PASS (mlockall 12, global_allocator 2, PrepareForSleep 9, LockedHint 15).
- `lokr status --format yaml` on the installed daemon: PASS (`memory: not locked (RLIMIT_MEMLOCK is 8 MiB; see README "Swap and hibernation")`).
- Live screen lock: PASS. Daemon PID 1501132 throughout; before lock `["/home/saidler/Downloads/archive.7z"]`, after `[]`.

## Audit round 3 fold-in (2026-11-29)

Findings from the round 3 implementation audit (`faeb7c2..5fc957a`), items 1-7 and 9. Item 8 (restart the installed daemon so it drops `idle-timeout: 4h`) is the orchestrator's.

### Design decisions
- Item 1, spoofed unicast signals: `crates/lokr-daemon/src/logind.rs` `Watch::connect` resolves logind's unique name with `GetNameOwner` after subscribing (an owner change from then on is a `NameOwnerChanged`, already fatal), and `Watch::run` drops any `PrepareForSleep`, `PropertiesChanged` or `Session.Lock` whose header sender is not that name, and any `NameOwnerChanged` not sent by `org.freedesktop.DBus`, logged at warn (`logind: dropped a spoofed <iface>.<member> from <sender>, not <expected>`). The bus stamps the sender, so a client cannot forge it.
- Item 1 tests (`crates/lokr/tests/logind.rs`): `FakeLogind::spoof_to` (`common/logind.rs`) opens a second client on the private bus, finds the daemon's connection by pid (`GetConnectionUnixProcessID`) and sends it a unicast signal. Three tests: a spoofed `PrepareForSleep(false)` in the sleep save window (the sleep still freezes and drops the key), a spoofed `PrepareForSleep(true)` outside a sleep (no sleep starts, the key and inhibitor stay), and a spoofed `NameOwnerChanged` in the save window (the daemon does not exit, the sleep still freezes).
- Item 2, passwd after a lock: `server.rs` `passwd` reads `KeyStore::generation()` before anything else, and `cache_new_key` refuses the insert when it moved, as well as when the identity is marked. Logged at info, response still `Rekeyed`, as the existing marked case does. Test `server::tests::a_passwd_whose_key_idled_out_before_a_lock_all_caches_no_new_key`: passwd held at `after_staged`, the key idles out (`expire_idle(ZERO, ..)`), `lock --all` (asserted to leave the identity unmarked), resume: no key cached.
- Item 3: `wipe.rs` zeroizes a `[MaybeUninit<u8>]` slice over the block (zeroize implements it), never `&mut [u8]` over bytes that may be uninitialized.
- Item 4: `KeyStore::refuse_if_frozen` holds the one sleep refusal message; `insert` and the top of `custody::unlock_with` (before `check_password`) both call it, so an unlock on a frozen store runs no KDF. Test `custody::tests::unlock_on_a_frozen_store_is_refused_before_the_password_check` uses a wrong password: the check would say `wrong password`, the refusal says `the machine is going to sleep`.
- Item 5: scenario 26 now runs `get` right after the post-sleep unlock and before `checkin`, so only the sleep save can have put the edit in the archive.
- Item 6: README Machine hardening lists kernel lockdown `confidentiality`, `ptrace_scope=3`, AMD SME and LUKS TPM+PIN, the four the doc's Non-Goals promise.
- Item 7: README "Checkout durability boundary" now matches `expiry.rs` and README's sleep bullet: with no key at expiry, or a failed write-back, the checkout is deleted, edits included, and the loss is logged; only a failed delete keeps it and retries every 30 seconds. The old sentence (keeps edits, writes them back after the next unlock) predates this build and was wrong about the failed-write-back case too.
- Item 9: `operation.rs` `Drop for Operation` runs the forget under `std::panic::catch_unwind` and logs a panic at error, so the entry is always removed and the next last guard forgets again. Test `operation::tests::a_panicking_forget_does_not_wedge_the_count_and_the_next_forget_runs` with a forget that panics once.
- Design doc Security line updated to the new behavior (a spoof does nothing); Status left as Implemented.

### Deviations
- Item 1, `NameOwnerChanged` half: not a live hole. zbus_names parses `org.freedesktop.DBus` as a unique name (its `UniqueName` grammar special-cases the bus driver), so zbus's local matcher compares the owners rule's sender exactly and already dropped the spoof. The spoofed `NameOwnerChanged` test passes on c506648's `logind.rs`. The explicit sender check is kept as the user asked, as defense that does not depend on that zbus detail. The test bites when both the rule's `.sender(BUS_NAME)` and the explicit check are removed, and passes with the explicit check alone. Because zbus drops the spoof before the daemon sees it, there is no warn line for it: the test waits a fixed 500 ms instead of a log line.
- Item 1, `PrepareForSleep` half: confirmed real. On c506648's `logind.rs` the spoofed wake test fails with `a key crossed the sleep` and the spoofed sleep test with `a spoofed sleep dropped the key`.
- Item 2: the refusal fires on any lock since passwd began, including `lokr lock` of another archive, not only a lock that covered this one. Same rule `unlock_with` already applies; the user runs `lokr unlock` with the new password.

### Tradeoffs
- `catch_unwind` around the forget vs a scope guard that removes the entry during unwind: `catch_unwind`, because a panic escaping `Drop` while the thread is already unwinding aborts the process, and the forget's failure is already a logged, retried condition.
- Item 2 compares the generation vs adding a mark for idle-expired keys: the generation, the same mechanism the unlock and the probe use; marking idle-expired keys would stop sibling probes the idle design keeps on purpose.

### Open questions
- None.

### Deferred from audit round 3
- 10. SIGTERM aborts the logind watcher before the shutdown save, so a sleep landing during a long shutdown save gets no freeze: the process is exiting anyway; worth noting only.
- 11. `wait_idle` in `sleep_sequence` has no outer timeout and the last guard holds the tracker mutex across the forget: starving tokio's 512-thread blocking pool is not plausible; not a demonstrated bug.
- 12. Stale `pinned` snapshot in idle `expire_once`: needs the sweep thread descheduled for a full idle-timeout; real only at a 1-3s timeout, and the resolve-to-pin gap is already disclosed (Phase 1 tradeoff 2).
- 13. `NameOwnerChanged` between subscribe and the `InhibitDelayMaxUSec` read at startup: exit 1 and a restart, which fails closed and self-heals.
- 14. Session `User`/`LockedHint` read failures only log, so a key survives that lock event: a judgment call (fail closed with `lock_all` on a read error); raise only if it matters to the author.
- 15. Sleep straggler labels lack checkout ids and archives, and the deadline branch never names unsaved ids before the inhibitor goes: `save_one` logs each NoKey id at error as it settles; partial against D3, low impact.

### Verification
- `otto ci`: `✅ All CI checks passed!`. `otto scenarios`: `scenarios: 24 passed`.
- Break checks, each reverted after: item 1 tests on c506648's `logind.rs`: `a_spoofed_wake_in_the_sleep_save_window_does_not_cancel_the_freeze` FAILED, `a_spoofed_prepare_for_sleep_does_not_start_a_sleep` FAILED (`a spoofed sleep dropped the key`); item 2 with the generation check removed: FAILED (`the new key was cached after lock --all`); item 4 with `refuse_if_frozen` removed from `unlock_with`: FAILED (`wrong password for ...one.7z`); item 9 with the forget called without `catch_unwind`: FAILED (`the panicking guard leaked its entry`); item 5 with the sleep `save_live` replaced by an empty result: `FAIL [26-key-custody] the sleep save did not write the edit to the archive`.
- Item 3: `cargo test -p lokr-daemon --release --lib wipe`: 4 passed.
