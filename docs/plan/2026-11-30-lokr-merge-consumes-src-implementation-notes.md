# Implementation notes: `lokr merge` consumes SRC

Design doc: `docs/plan/2026-11-30-lokr-merge-consumes-src.md`

## Phase 1: Ordered two-archive lock

### Design decisions
- `lock_order` returns the two lock-file paths, sorted ascending: `crates/lokr-core/src/engine/lock.rs:lock_order`. The lock path is the hex sha256 of the identity, so sorting the paths sorts the hashes, and the function stays pure (no file is opened).
- `with_two_archive_locks` refuses equal lock paths before opening any lock file: `lock.rs:with_two_archive_locks`. Two flocks on one file from two fds in one process contend, so a pair that maps to one lock file would block on itself. The refusal is `SameArchive { archive: b }`: merge will pass `(src, dst)`, and merge already reports DST for `SameArchive`.
- The open-and-flock body moved out of `with_archive_lock` into a private `with_lock_file(path, archive, body)` that both entry points share: `lock.rs:with_lock_file`. `with_archive_lock`'s locking and debug logs are unchanged.
- The lock hierarchy is in the module doc as the design's Architecture section gives it (op lock -> archive locks -> state mutex). It names symbols (`Checkouts::live_of`), not line numbers.
- Both functions are re-exported from `engine` beside `with_archive_lock`: `crates/lokr-core/src/engine.rs`. Phase 2's merge is the first caller.
- Added `two_locks_hold_both_archives` beside the three criterion tests. It proves both lock files are held while the body runs; the deadlock test alone passes for a helper that takes no lock at all.
- Break-on-purpose: with `order.sort()` removed, `lock_order_is_symmetric` fails (asymmetric order) and `opposite_order_lockers_do_not_deadlock` fails on its 30 s timeout (the two threads deadlocked). Restored, all 8 lock tests pass.

### Deviations
- None.

### Tradeoffs
- `lock_order` returns lock paths vs the two archive identities in lock order: the doc says `[PathBuf; 2]`, "ascending lock path", and lock paths are what gets compared and locked. `with_two_archive_locks` maps back to the archive only for its debug log.
- Fixed literal paths in the symmetry test vs random ones: deterministic, and the test asserts at least one pair's argument order differs from lock order, so it cannot pass on pairs that happen to be pre-sorted.

### Open questions
- None.
