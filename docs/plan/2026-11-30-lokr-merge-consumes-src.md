# Design Document: `lokr merge` consumes SRC

**Author:** Scott Idler
**Date:** 2026-11-30
**Status:** Implemented
**Review Passes Completed:** 5/5

## Summary

`lokr merge SRC DST` folds SRC into DST and then leaves SRC on disk. Merge should consume SRC: once every SRC entry is in DST, durably, SRC is deleted. This doc adds an ordered two-archive lock, inventory refusals, a guarded SRC delete inside the engine, and the daemon, wire, CLI, test and doc changes that follow.

## Problem Statement

### Background

- The base design excluded the delete: "deleting the source archive after `merge`. Scott asked for the merge, not the removal." (`docs/plan/2026-11-27-lokr.md:51`)
- The implementation built on that: SRC is never locked, written or deleted (`docs/plan/2026-11-27-lokr-implementation-notes.md:250`; `crates/lokr-core/src/engine/merge.rs` module doc).
- Not locking SRC was also how the engine avoided a deadlock between `merge a b` and `merge b a`: no engine path holds two archive locks.
- README `### lokr merge` says SRC "is never written or deleted". Scenario 13 asserts SRC's sha256 is unchanged after a merge.
- `v0.1.0` is tagged at HEAD (`40f6220`), so `PROTOCOL_VERSION` is now a shipped contract.

### Problem

- Scott, 2026-11-30: "thats what merge means!" A merge that leaves SRC behind is a copy. The user has to `rm` SRC by hand after every merge, and the watch inbox flow (`help.rs` "fold the watch archive into box.7z") never drains.
- Deleting SRC safely is not a one-line `unlink`:
  - With no lock on SRC, a watch batch or an `add` can append to SRC between merge opening it and the delete. Those entries would be destroyed.
  - A live checkout of SRC would recreate SRC on checkin (write-back recreates a deleted archive, implementation notes :255).
  - The no-op path (DST already holds everything) returns with no fsync and no stamp check (`engine/merge.rs:209-216`), so nothing proves DST is durable before SRC goes.
  - Dedupe can certify a SRC entry that DST does not hold: `EntryKind::of` ignores the anti-item bit (`engine/source.rs:29-37`), so a DST delete marker dedupes a real empty SRC file. A DST with a duplicate name collapses in the merge's name map (`merge.rs:120`) while `get` refuses that archive (`get.rs:97-100`).
  - A foreign SRC with anti-items merges them as empty files. Today that loss is recoverable from SRC; after a delete it is not.
  - A SRC named like DST's temp file (`.<dst>.lokr-tmp-<pid>`) is removed by `create_temp` during the write (`write.rs:214`, `:731-735`), before any check runs. That is a pre-existing loss path; `add` refuses lokr-internal names (`add/plan.rs:248-250`), merge does not.

### Goals

- G1: when a merge returns success, SRC's path held no file at the moment lokr unlinked it, and lokr unlinked the inode it merged. A watch batch queued behind the merge may recreate SRC afterwards; that is a new archive. (Scott, 2026-11-30)
- G2: SRC is unlinked only when DST is durable and every SRC entry is provably in it. On every other outcome SRC is left in place, or kept and named. Boundary: the proof holds against every lokr writer (each publishes by rename under the archive lock) and against any outside write that changes the inode's ctime before lokr's final check; out of scope are outside same-user writers racing lokr while it holds its locks: an in-place write in the instant between that check and the rename, a swap at the staged name between its `lstat` and its unlink (two path lookups), DST swapped to a symlink after the daemon's `lstat` preflight, and a DST change the DST stamp misses because it carries no ctime. (Required by G1.)
- G3: no deadlock between concurrent merges in opposite directions, or between a merge and any other lock holder. (Required by G1: deletion forces SRC's lock.)

### Non-Goals

- Excluded: a `--keep` flag to restore the copy behavior. Not requested; a `cp` before the merge covers it.
- Excluded: refusing a merge when DST has a live checkout. Pre-existing, unrelated to SRC.
- Excluded: moving the post-publish digest check (`engine/merge.rs:220-227`) before the rename. It runs before any SRC delete, so deletion stays safe; the pre-existing "DST published with an error" case is its own change.
- Excluded: an fsync of SRC's directory after the unlink. `add` does not fsync after deleting sources; a crash that resurrects SRC costs a re-merge, which dedupes.
- Excluded: deleting the whole archive in `rm`. Not requested.
- Excluded: re-hashing SRC's ciphertext before the unlink (add's content check for plain sources). It doubles the read of a multi-GiB SRC; the ctime check below gives the same guarantee against lokr writers and against outside writes up to the final check.
- Parked: dropping SRC's cached key on delete. Revisit if `lokr status` listing a key for a deleted archive confuses a user.
- Parked: the `Merged` reply size cap. A 5,000-rename reply measured ~1.48 MB of JSON, past the client's `MAX_LINE_BYTES` (`client.rs:82-87`). Pre-existing; revisit with mv's byte-budgeted preview when it bites. This doc logs SRC's disposition at info, so a lost reply still leaves a record.

## Proposed Solution

### Overview

Merge takes both archive locks in a fixed order, refuses inventories it cannot prove, runs a guard, merges as today, confirms durability on the no-op path, then deletes SRC with a ctime-checked rename and unlink. A SRC that cannot be deleted after a successful merge is reported as kept, and the CLI exits 1, as `add` does for kept sources.

### Architecture

**Lock hierarchy** (written into `engine/lock.rs`'s module doc):

1. A daemon checkout op lock (std `Mutex`), when the caller holds one: checkout reuse and settle take it before the archive lock (`checkout.rs:313-315`, `:668`); discard takes it with no archive lock (`:860`).
2. Archive locks, at most two, acquired in ascending lock-path order (hex sha256 of identity) by `with_two_archive_locks` only.
3. The checkout state mutex, taken briefly (`live_of`, `checkout.rs:620`).

A path may skip a level but never take one out of order. The merge guard calls `live_of` (level 3) and must never take an op lock (level 1).

One exception, non-blocking: checkout's `reuse_unheld_or_create` runs under the archive lock and may `try_lock` an op lock; on `WouldBlock` it releases the archive lock and the round runs again, taking the op lock first. A blocking op lock under an archive lock is never allowed. (Audit round 2: unchanged since v0.1.0, it cannot deadlock, and the hierarchy text now says so.)

**Engine (`engine::merge`)**, new steps marked **new**:

1. Resolve both identities; equal identities are `SameArchive` (unchanged).
2. **new:** `with_two_archive_locks(locks, &src, &dst, ..)`.
3. Open DST (`open_accepted`); **new:** open SRC through `regular_file::open` (no-follow, nonblocking, regular file only) and capture `src_before = lstat(src)` with `(dev, ino, size, mtime_ns, ctime_ns)`, refusing if its `(dev, ino)` differs from the opened fd's. Refuse equal `file_id` (unchanged).
4. **new:** inventory refusals, before staging: any anti-item in SRC or DST, a duplicate name in DST (SRC duplicates are already refused, `merge.rs:105-115`), or a DST name `validate_entry_name` rejects (audit round 2: `get` and `extract` refuse such an archive whole), is `EngineError::Unmergeable { archive, entry, why }`.
5. **new:** run the caller's `guard()` (daemon: a live checkout of SRC refuses). Checkouts register under the archive lock (`checkout.rs:315-319`), so this cannot race a new checkout.
6. Stage SRC, hash DST candidates, place entries (unchanged).
7. If nothing to add: **new:** `confirm_unchanged(dst, Some(&dst_open), hooks)`. `Some(PublishedUncertain)` keeps SRC; `ArchiveChanged` is an error.
8. Else `write_locked` plus the digest check (unchanged). `PublishedUncertain` keeps SRC; `NotPublished` and every error leave SRC in place.
9. **new:** on `Published` or a confirmed no-op, `delete_src`:
   - run the `before_src_delete` hook (test seam)
   - `lstat(src)`; any field of `(dev, ino, size, mtime_ns, ctime_ns)` differing from `src_before` keeps SRC in place (`reason: SRC changed during the merge`). ctime cannot be set from user space, so any write to the inode since the open shows here.
   - `renameat2(RENAME_NOREPLACE)` SRC to `names::delete_staging_path(src)`
   - `lstat` the staged name; `(dev, ino)` must equal `src_before`. Match: unlink. Mismatch: rename back with `RENAME_NOREPLACE`; if SRC's name is taken again, leave it at the staged name and report `left_at` with `reason: SRC's name was taken`.
   - unlink or rename failure: kept, `left_at` where it is.
   - log at info: `merge: <src> deleted` or `merge: <src> kept at <left_at>: <reason>`.
10. Release both locks.

**Daemon (`server.rs:merge`)**, before any password:

- **new:** `lstat` SRC: a symlink or non-regular file is refused (add's rule).
- **new:** `is_lokr_internal(src)` refused (add's rule; closes the temp-name loss). The engine refuses it too, before any lock (audit round 2, defense in depth for a direct engine caller).
- **new:** `check_archive_destination(&src)`: SRC under lokr's runtime dir (an archive inside a checkout) is refused, as for DST.
- **new:** `lstat` DST: a symlink is refused. `identity` canonicalizes only the parent (`identity.rs:17-24`), so the no-op durability fsync would sync the link's dir, not the archive's.

After both keys are resolved, inside `engine::merge` under both archive locks:

- **new:** the guard closure refuses `checkouts.live_of(&src)` with rm's words: `<src> has a live checkout (<id>); check it in first`. It runs after the engine's inventory refusals (step 4).
- `PublishedUncertain` stays an error, now ending `; <src> kept`.

### Data Model

- `MergeReport` gains `src: SrcOutcome`:
  - `Deleted`
  - `Kept { left_at: PathBuf, reason: String }`
  - `Untouched` (only with `publish: Some(PublishedUncertain)`)
- `EngineError::Unmergeable { archive, entry, why }`, e.g. `<archive> holds a delete marker (<entry>); merge refuses it` or `<dst> holds <entry> twice; merge refuses it`.
- `EntryInfo` gains `anti: bool` from `ArchiveEntry::is_anti_item` (sevenz-rust2 0.27.0).

### API Design

- `engine::lock::with_two_archive_locks<T>(locks, a, b, body)`: refuses equal lock paths with `SameArchive`, locks in `lock_order(locks, a, b)`.
- `engine::lock::lock_order(locks, a, b) -> [PathBuf; 2]`: pure, ascending lock path. Tested for symmetry.
- `engine::merge<E: From<EngineError>>(src, src_key, dst, dst_key, staging_root, locks, hooks, guard: impl FnOnce() -> Result<(), E>) -> Result<MergeReport, E>`. Guard shape copied from `rekey` (`engine/rekey.rs:63-73`).
- `WriteHooks` gains `before_src_delete`.
- Wire (`lokr-ipc`): `OpResult::Merged { added, deduped, renamed, kept: Option<KeptSource> }`, reusing add's `KeptSource`. `PROTOCOL_VERSION` 1 -> 2.
- CLI on success: unchanged (`merged <src> into <dst>: added N, renamed M, deduped K` plus rename lines); `add` prints nothing for a deleted source either. On kept: the same lines, then exit 1 with `Error: <src> merged but not deleted: <reason>`, or `Error: <src> merged but not deleted (now at <left_at>): <reason>`, add's shape.

### Implementation Plan

Every phase ends with `otto ci` green (it runs the scenarios, `.otto.yml` `ci: before: [lint, bloat, check, test, scenarios]`).

#### Phase 1: Ordered two-archive lock
**Model:** opus
- `lock_order` and `with_two_archive_locks` in `crates/lokr-core/src/engine/lock.rs`; the lock hierarchy in its module doc.
- **Success criteria:**
  - `cargo test -p lokr-core lock_order_is_symmetric` passes: `lock_order(a, b) == lock_order(b, a)` for several pairs. It fails with the sort removed.
  - `cargo test -p lokr-core opposite_order_lockers_do_not_deadlock` passes: two threads lock `(a, b)` and `(b, a)` in a loop behind a barrier, both finish within a timeout.
  - `cargo test -p lokr-core two_locks_refuse_one_archive` passes: equal identities return `SameArchive`, body never runs.

#### Phase 2: Merge consumes SRC (engine, daemon, wire, CLI, migrations)
**Model:** opus
- Engine: steps 2-10 above, `SrcOutcome`, `Unmergeable`, `EntryInfo.anti`, `before_src_delete`, module doc.
- Daemon: the new `engine::merge` call with the live-checkout guard; `; <src> kept` on uncertain.
- Wire and CLI: `kept`, `PROTOCOL_VERSION = 2`, kept -> exit 1; fix `cmd_merge`'s doc comment.
- Migrate everything that relied on SRC surviving, in this same phase:
  - `engine/merge/tests.rs`: invert `:199`; rebuild `remerge_dedupes_everything_and_writes_nothing` with a fresh SRC holding only what DST has; every `Fixture::merge` call.
  - `server/tests.rs:599-606`: the `Merged` literal, assert `!src.exists()`.
  - `crates/lokr/tests/merge.rs`: invert `merge_identical_entry_once` (:192-194); redefine `merge_twice_is_idempotent` as "DST already holds everything: DST byte-identical, SRC deleted"; `merge_conflict_with_occupied_suffix` (:262) merges `src.7z` a second time, so give it its own SRC copy.
  - `crates/lokr/tests/lifecycle.rs` (:276-320): steps 7-8 use the first archive after the merge; move them before it.
  - `crates/lokr/tests/stress.rs` (:315, :542-583): merge a byte copy of `box.7z`, so the 5,000-entry workload and the later `rm` from `box.7z` stay as they are.
  - Scenarios: `13-merge-clash.sh:42` becomes `gone "$HOME/old.7z"`; `03-list.sh:42` asserts the inbox is gone; `01-watch-merge.sh:62-71` becomes: drop `statement-6.pdf`, wait for the watch to recreate `archive.7z` with the cached key, restart, merge with one stdin line, vault gains it, `archive.7z` gone.
- **Success criteria:**
  - `otto ci` exits 0.
  - `cargo test -p lokr-core merge::` passes, including `src_is_deleted_after_a_written_merge`, `src_is_deleted_after_a_noop_merge`, `src_is_kept_when_dst_durability_is_uncertain` (via `after_rename` and `before_unchanged_sync`), `src_is_untouched_when_not_published`, `src_is_untouched_on_guard_refusal`, `noop_merge_with_changed_dst_keeps_src`, `src_changed_before_delete_is_kept`, `restore_with_src_name_taken_reports_staged_path`, `anti_item_in_src_or_dst_is_refused`, `duplicate_dst_name_is_refused`. Each fails with its branch reverted (recorded in the implementation notes).
  - `cargo test -p lokr --test stress --no-run` exits 0, and the scenario 01 and 13 steps fail with `delete_src` stubbed to keep SRC (recorded).

#### Phase 3: Up-front refusals and kept output
**Model:** sonnet
- `server.rs:merge`: SRC lstat (symlink, non-regular), `is_lokr_internal(src)`, `check_archive_destination(&src)`, DST symlink.
- e2e tests in `crates/lokr/tests/merge.rs`; CLI kept-output tests (kept at original path, kept at staged path, exit 1).
- Scenario 13: a step that checks out a fresh SRC, the merge is refused with rm's line, SRC and vault sha unchanged, then checks it in.
- **Success criteria:**
  - `cargo test -p lokr --test merge -- merge_refuses_a_symlink_src merge_refuses_a_lokr_internal_src merge_refuses_a_src_under_the_runtime_dir merge_refuses_a_symlink_dst` runs 4 tests, all pass.
  - `cargo test -p lokr-daemon merge_refuses_a_checked_out_src` passes: refused before any write, SRC and DST byte-identical.
  - `otto ci` exits 0.

#### Phase 4: Published docs
**Model:** sonnet
- README `### lokr merge`, `help.rs` `MERGE_LONG`/`MERGE_EXAMPLES`, `plugin/skills/merge/SKILL.md`: "SRC is deleted" after a verified merge; kept-SRC exit 1; the refusals (symlink, lokr-internal, runtime dir, live checkout, delete markers, duplicate DST names); a hard-linked SRC loses one name only; SRC's cached key stays, so a later `add` or watch batch at that path reuses SRC's password with no create prompt.
- **Success criteria:**
  - `otto scenarios` exits 0 (`docs.sh` runs the README and skill examples).
  - The two `rg` acceptance criteria below hold.

## Acceptance Criteria

- [ ] `otto ci` exits 0.
  - Observed on main: `otto ci` exit 0, `✅ All CI checks passed!` (40f6220).
- [ ] `rg -n -i 'SRC [^.]*never|It is never written|re-merge is a no-op' README.md plugin/ crates/lokr/src crates/lokr-core/src/engine/merge.rs` prints nothing (exit 1).
  - Observed on main: 8 matching lines (exit 0): `engine/merge.rs:4`, `README.md:171,180`, `help.rs:65,69`, `SKILL.md:3,25`, `lokr.rs:487`.
- [ ] `rg -c 'SRC is deleted' README.md plugin/skills/merge/SKILL.md crates/lokr/src/help.rs` prints a count of at least 1 for each of the three files.
  - Observed on main: no match (exit 1).
- [ ] `rg -n 'PROTOCOL_VERSION: u32 = 2' crates/lokr-ipc/src/lib.rs` prints one line.
  - Observed on main: no match (exit 1); `lib.rs:13` holds `PROTOCOL_VERSION: u32 = 1`.
- [ ] `rg -n 'gone "\$HOME/old.7z"' crates/lokr/tests/scenarios/13-merge-clash.sh` prints one line, and `cargo test -p lokr-core -- lock_order_is_symmetric src_is_deleted_after_a_noop_merge` runs 2 tests, both pass.
  - Observed on main: the `rg` finds no match (exit 1); line 42 holds `eq "merge never writes SRC"`. The tests cannot run yet: Phases 1 and 2 add them.

## Resolved Decisions

- 2026-11-30, merge deletes SRC. Scott: "thats what merge means!" Supersedes `2026-11-27-lokr.md:51`.
- 2026-11-30, archive locks are taken in lock-path order (hex sha256 of identity), inside the written hierarchy (op lock -> archive locks -> state mutex). Decided by the author agent; panel round 1 confirmed every `with_archive_lock` call site takes one archive lock, and the only nesting (checkout op -> archive) fits the hierarchy. `lock_is_exclusive_while_held` already proves two flocks contend in one process, so no Phase 0 spike.
- 2026-11-30, `PROTOCOL_VERSION` 1 -> 2. Decided by the author agent: v0.1.0 shipped, and `CLAUDE.md` says bump once it ships. The alternative (kept SRC as a daemon error) loses the counts on that path.
- 2026-11-30, SRC's cached key stays cached. Decided by the author agent: the watch inbox flow (scenario 01) recreates SRC with it; dropping it stalls the watch until the next `lokr unlock`. Idle expiry still drops it. The docs say a later `add` at that path reuses the password.
- 2026-11-30, symlink, lokr-internal and runtime-dir SRCs refused up front; symlink DST refused. Decided by the author agent: add's sibling rules, and panel round 1 showed the internal-name and DST-symlink holes break G2.
- 2026-11-30, success output unchanged. Decided by the author agent: `add` prints nothing for a deleted source; keeping the line keeps the exact pins in `lifecycle.rs:269`, `stress.rs:300/550`.
- 2026-11-30, anti-items in SRC or DST, and duplicate DST names, refuse the merge with nothing written. Decided by the author agent with panel round 1: lokr writes neither, and either one lets dedupe certify an entry DST does not hold.
- 2026-11-30, SRC change detection is the 5-field lstat (with ctime) before the rename plus `(dev, ino)` after it, not a content re-hash. Decided by the author agent: ctime is unforgeable from user space, so it catches every write up to the final check without re-reading a multi-GiB SRC. Panel round 1 found mtime-only stamps forgeable; ctime closes that.
- 2026-11-30, SRC's transient delete name (`.<src>.lokr-del-<pid>`) is allowed beside it. Decided by the author agent: it is SRC mid-delete, not a new file, and add's delete already uses it. `CLAUDE.md`'s "nothing but the archive is written beside an archive" holds: nothing is written.
- 2026-11-30, the watch recreating a deleted SRC relies on `resolve_key` returning a cached key before it stats the archive (`custody.rs:150-153`). Verified by reading; scenario 01 proves it end to end.
- 2026-11-30, merge holds SRC's lock for the whole decode and write. Accepted: watch batches into SRC wait, then land in SRC (recreated if needed).
- 2026-11-30, phases re-cut so each one passes `otto ci` on its own (panel round 1): the deletion and every migration it forces land together in Phase 2.
- 2026-11-30, a permanent EPERM on SRC's directory makes every merge exit 1 with SRC kept (panel round 1 question). Fail-closed and consistent with `add`; no change.
- 2026-11-30, a DST named like another archive's temp file (`.<x>.lokr-tmp-<pid>`) can be removed by a later write to `x`. Pre-existing (it predates this branch) and contrived; out of scope. Implementation audit round 2 defer.

## Alternatives Considered

### Alternative 1: Delete SRC in the daemon after `engine::merge` returns
- **Description:** keep the engine as is; the daemon unlinks SRC on success.
- **Pros:** no engine change.
- **Cons:** SRC is unlocked between the read and the unlink, so a watch batch into SRC is lost. The stamp is not visible outside lokr-core.
- **Why not chosen:** violates G2.

### Alternative 2: Lock SRC only around the delete
- **Description:** merge under DST's lock as today, then take SRC's lock and delete if SRC's stamp still matches.
- **Pros:** never holds two archive locks.
- **Cons:** any watch batch during a merge changes SRC, so SRC is kept and the CLI exits 1. Common in the inbox flow.
- **Why not chosen:** turns a routine race into a user-visible failure; ordered locks remove the race.

### Alternative 3: Try-lock SRC, fail on contention
- **Description:** take DST, try SRC, refuse the merge if busy.
- **Pros:** no ordering rule.
- **Cons:** a merge fails whenever the watch is mid-batch.
- **Why not chosen:** blocking on the lock is the house pattern ("block on the command").

### Alternative 4: Re-hash SRC's file before the unlink
- **Description:** add's plain-source check: hash the staged SRC and compare with a hash taken at open.
- **Pros:** catches an outside in-place edit that preserves every stat field.
- **Cons:** two extra full reads of SRC's ciphertext; ctime already cannot be preserved by an outside writer.
- **Why not chosen:** same guarantee at a fraction of the I/O.

## Technical Considerations

### Dependencies

- None new. `nix` (`renameat2`) and `libc` are already used for add's delete and the stamp checks; sevenz-rust2 0.27.0 already exposes `is_anti_item`.

### Blast Radius

- This repo only. Both bins ship together; `PROTOCOL_VERSION` 2 makes a mismatched pair fail at the handshake (`lokr-ipc/src/lib.rs:494`). `otto install` restarts the daemon, which drops cached keys.
- The plugin (`plugin/skills/merge/SKILL.md`) ships in this repo.

### Performance

- One extra flock, two `lstat`s, one rename, one unlink per merge. The no-op path gains two fsyncs (archive and dir), the cost `add` pays on its no-op path.
- The anti-item and duplicate checks walk entry metadata already loaded at open.

### Security

- Plaintext handling unchanged: staging stays on tmpfs.
- Deleting SRC removes its last ciphertext copy; DST holds the entries under DST's key. A plaintext or weak SRC being deleted is an improvement.
- The ctime check and the no-replace rename close the swap window: a file put at SRC's path after the open is never unlinked.

### Testing Strategy

- Lock order: a pure symmetry test plus a timeout test (Phase 1).
- Every SRC outcome as an engine test, each break-on-purpose checked (Phase 2).
- Refusals and kept output as e2e and daemon tests (Phase 3).
- Scenario steps through the `lokr` binary only, failing with deletion stubbed (Phases 2-3).

### Rollout Plan

- Feature branch, `otto ci` green per phase, PR, release via `/plan:release`; the protocol bump rides the release.
- Rolling back does not restore a SRC a merge consumed; its entries are in DST. The README states the delete.

## Risks and Mitigations

| Risk | Likelihood | Impact | Mitigation |
|------|------------|--------|------------|
| Deadlock from a missed lock order | Low | High | One helper owns the order; the hierarchy is in `lock.rs`'s doc; Phase 1 symmetry and timeout tests |
| Crash between rename and unlink leaves `.<src>.lokr-del-<pid>` | Low | Low | The rename happens only after the ctime check passed, so the file is the SRC that was merged and its entries are in durable DST. lokr never deletes it; the user can `lokr ls` it, then remove it. The watch ignores the name (`is_lokr_internal`) |
| User expected the copy behavior | Med | Med | README, help and skill state the delete and every refusal |
| A test still reuses SRC after a merge | Med | Low | Phase 2 lists every known one, found by panel and research; `otto ci` gates the phase; stress is checked with `--no-run` |

## Open Questions

None.

## References

- `docs/plan/2026-11-27-lokr.md` (base design, the superseded non-goal at :51)
- `docs/plan/2026-11-27-lokr-implementation-notes.md` Phase 6 (merge as built)
- `docs/plan/2026-11-27-lokr-rm.md` (checks under the lock, live-checkout refusal)
- `crates/lokr-daemon/src/add/delete.rs` (rename-check-unlink pattern)
- `crates/lokr-core/src/engine/write.rs` `confirm_unchanged`
- Panel round 1 synthesis: `~/.cache/review-panel/runs/3f46c3ac/synthesis.md`
