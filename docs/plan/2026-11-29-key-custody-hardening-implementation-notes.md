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
