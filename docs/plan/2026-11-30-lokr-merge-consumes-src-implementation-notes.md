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

## Phase 2: Merge consumes SRC (engine, daemon, wire, CLI, migrations)

### Design decisions
- The SRC delete lives in its own module, `crates/lokr-core/src/engine/merge/delete.rs` (`delete_src`, `unlink_staged`, `restore`), beside `merge.rs`. It is add's rename-check-unlink (`lokr-daemon/src/add/delete.rs`) with the content hash replaced by the 5-field `lstat` stamp, as the design gives it.
- `SrcStamp` (`merge/delete.rs`) is a new `(dev, ino, size, mtime_ns, ctime_ns)` type rather than a ctime field on `ArchiveStamp`: `ArchiveStamp` is pub, stored in checkout manifests and compared by every write, and adding ctime there would change what every other write treats as changed.
- SRC is opened through `regular_file::open` and handed to a new `source::open_file_with(path, file, password)`, which `open_with` now calls: `merge.rs:open_src`. The `lstat` stamp is taken after the open and must name the opened fd's `(dev, ino)`, else `ArchiveChanged` for SRC.
- `merge` is generic over the guard's error, `E: From<EngineError>`, with the locked body returning `Result<_, E>` inside `with_two_archive_locks`' `Result<_, EngineError>`: the shape `rekey` uses. It takes `with_two_archive_locks(locks, &src, &dst, ..)` so a shared lock file reports DST, as Phase 1 set up.
- Refusal order inside the locks (`merge.rs:merge_locked`): open DST (policy), open SRC, same inode, SRC name validity and duplicates, then `refuse_unmergeable` (anti-items in SRC, then DST, then a duplicate DST name), then the guard. Everything refused before staging.
- `EngineError::Unmergeable { archive, entry, why: Unmergeable }` with `Unmergeable::{DeleteMarker, DuplicateName}` (`engine/error.rs`); the message is `<archive> holds a delete marker ("<entry>"); merge refuses it` or `<archive> holds "<entry>" twice; merge refuses it`.
- The no-op path calls `confirm_unchanged(dst, Some(&dst_open), hooks)`; its `Some(PublishedUncertain)` becomes `report.publish`, so the daemon's existing uncertain check covers both paths. `report.src` is `Untouched` exactly when `publish` is `PublishedUncertain`; every error returns before `delete_src` runs.
- Kept reasons are constants in `merge/delete.rs`: `SRC changed during the merge` (stamp differs, SRC gone, or the staged inode was a stranger that went back under SRC's name) and `SRC's name was taken` (the stranger is left at the delete name). A failed rename keeps SRC at its path; a failed unlink keeps it at the delete name. The outcome is logged at info: `merge: <src> deleted` / `merge: <src> kept at <left_at>: <reason>`, and an `Untouched` SRC is logged at info too.
- Daemon (`server.rs:merge`): the guard is `checkouts.live_of(&src)` with rm's words, `PublishedUncertain` now ends `; <src> kept`, `SrcOutcome::Kept` maps to `kept: Some(KeptSource { path, left_at, reason })`. An `Untouched` with no durability error is unreachable by construction and fails loudly rather than replying success.
- CLI (`lokr.rs:cmd_merge`): the success lines are unchanged; a kept SRC then bails with `<src> merged but not deleted: <reason>` or `<src> merged but not deleted (now at <left_at>): <reason>`, exit 1. The renamed-entries loop variable was renamed from `kept` to `saved`, since `kept` now names the SRC.
- `src_is_untouched_on_guard_refusal` also asserts, from inside the guard, that both lock files are held (`try_write` fails on each), so the guard provably runs under both locks.
- `src_changed_before_delete_is_kept` runs two hooks: an append (size, mtime, ctime) and a chmod (ctime alone), so dropping ctime from the stamp fails the test.
- Break-on-purpose, each with the branch reverted, test run, then restored:
  - `delete_src` stubbed to `Kept`: `src_is_deleted_after_a_written_merge` and `src_is_deleted_after_a_noop_merge` fail.
  - no-op path leaves SRC (`None => Untouched`): `src_is_deleted_after_a_noop_merge` fails.
  - `PublishedUncertain` deletes SRC: `src_is_kept_when_dst_durability_is_uncertain` fails.
  - no-op skips `confirm_unchanged` (`publish = None`): `src_is_kept_when_dst_durability_is_uncertain` and `noop_merge_with_changed_dst_keeps_src` fail.
  - a `write_locked` error deletes SRC: `src_is_untouched_when_not_published` fails.
  - guard result ignored: `src_is_untouched_on_guard_refusal` fails.
  - `confirm_unchanged(dst, None, ..)` (no stamp check): `noop_merge_with_changed_dst_keeps_src` fails.
  - pre-rename stamp check removed: `src_changed_before_delete_is_kept` fails; ctime zeroed in `SrcStamp::of`: the same test fails (the chmod case).
  - post-rename `(dev, ino)` check removed: `restore_with_src_name_taken_reports_staged_path` fails.
  - anti-item refusal removed: `anti_item_in_src_or_dst_is_refused` fails; with only DST's check removed it fails on the DST case.
  - duplicate DST name refusal removed: `duplicate_dst_name_is_refused` fails.
  - scenarios with `delete_src` stubbed to report `Deleted` while SRC stays: `13-merge-clash` fails `merge left SRC .../old.7z`, `01-watch-merge` fails `merge left the watch archive .../dl/archive.7z`, `03-list` fails `merge left the inbox .../inbox.7z`.
- `cargo test -p lokr --test stress --no-run` exits 0; stress was not run.

### Deviations
- `engine::merge`'s guard argument comes after `hooks` (`.., locks, hooks, guard`), as the API Design lists it, which takes the function to 8 arguments: `#[allow(clippy::too_many_arguments)]` on it. Same effect.
- `restore_with_src_name_taken_reports_staged_path` drives `delete::unlink_staged` directly rather than a whole merge: the only hook the design gives, `before_src_delete`, runs before the stamp check, so any swap it makes is caught there and never reaches the post-rename `(dev, ino)` check. The test builds the post-rename state (a stranger at the delete name, SRC's name taken) and checks all three outcomes: left at the staged path, put back under SRC's name, and the merged inode unlinked.
- `Unmergeable` messages quote the entry name with `{:?}` (`("gone.txt")`, `"a.txt" twice`), where the design writes it bare: entry names are untrusted and may hold control characters, and `DuplicateEntry` already quotes them this way.
- lifecycle step 8 (the merge, moved last): the floor `renamed >= 3` becomes `renamed >= 1`. Moving the rm step before the merge, as the design orders, removes note-07 (second), the report pdfs and level2's note-05 (first) from one side, so 65537.bin is the one rename left; its keep-both name is still asserted, and the exact counts line is still pinned against the model. A checkout and checkin of the merged second archive was added after the merge so the merged archive is still compared as a tree.
- The ipc encoding pins in `crates/lokr-ipc/src/tests.rs` move from `"version":1` to `"version":2`, and `version_mismatch_names_both_versions` to `ours: 2`: they pin `PROTOCOL_VERSION`.

### Tradeoffs
- A unit test of `unlink_staged` vs a second test-only hook between the stamp check and the rename: the design names one hook, and a second seam inside the delete would be production code that exists only for a test.
- `MergeReport.src` set after the publish vs returning SRC's outcome separately: one report carries both, so the daemon reads `publish` and `src` together and the `Untouched`-only-with-uncertain rule is visible at one site.
- Scenario 01's sixth download is generated outside `$W/fx`, so the `snap:all` tree compare of the first six stays exact.

### Open questions
- None.

## Phase 3: Up-front refusals and kept output

### Design decisions
- `crates/lokr-daemon/src/server.rs:merge` refuses, in this order and all before any key or password: DST under the runtime dir (unchanged), SRC under the runtime dir (`check_archive_destination(&src, ..)`), a symlink or non-regular SRC and DST (`refuse_unmergeable_operand`, an `lstat`), a lokr-internal SRC (`is_lokr_internal`), then the existing `no archive at` and plaintext-DST checks. A path that does not exist is left to `no archive at`, so the missing-archive test keeps its message.
- `refuse_unmergeable_operand(path, role)` is one helper for SRC and DST, and its message names the role: `<path> (SRC) is a symlink; lokr merges only regular archive files`, `<path> (DST) is not a regular file`. The symlink check runs on the identity (parent canonicalized, file name kept), so the link itself is what is stat'd.
- The lokr-internal refusal reuses add's words: `... is a lokr temp file or a delete staging file; lokr owns it, so it is not merged`.
- Kept output is covered at two seams. `merge_kept_src_is_an_error_naming_where_it_is` (`lokr.rs` tests) drives `cmd_merge` through a canned `Transport` for both kept shapes (at the original path, and at a staged path) and the deleted shape. `merge_exits_one_when_src_cannot_be_deleted` (`crates/lokr/tests/merge.rs`) is the real end to end for kept at the original path: SRC's directory is `0555`, the delete rename fails with `Permission denied`, the CLI prints the merge line, exits 1 and SRC stays. A kept-at-staged-path e2e needs a failed unlink after a successful rename, which has no seam that does not add production code; the unit test pins that line.
- `merge_refuses_a_checked_out_src` (`server/tests.rs`) checks out SRC through the daemon, merges, and asserts rm's exact line, SRC and DST byte-identical, and the checkout still live.
- Scenario 13 gains a step at the end: a fresh `fresh.7z` is checked out, the merge is refused (`Error:` shape, `~/fresh.7z has a live checkout (<id>); check it in first`), SRC's and the vault's sha256 are unchanged, then `checkin` and the merge go through and `fresh.7z` is gone.
- Break-on-purpose, each with the refusal removed, tests run, then restored:
  - SRC `refuse_unmergeable_operand` removed: `merge_refuses_a_symlink_src` fails.
  - DST `refuse_unmergeable_operand` removed: `merge_refuses_a_symlink_dst` fails.
  - `is_lokr_internal` check disabled: `merge_refuses_a_lokr_internal_src` fails.
  - SRC `check_archive_destination` removed: `merge_refuses_a_src_under_the_runtime_dir` fails.
  - live-checkout guard disabled (`if false && ..`): `merge_refuses_a_checked_out_src` fails, and scenario 13 fails `merge of a checked-out SRC: want exit 1, got 0`.
  - `Some(_) => Ok(())` in `cmd_merge`'s kept arm: `merge_kept_src_is_an_error_naming_where_it_is` and `merge_exits_one_when_src_cannot_be_deleted` fail.

### Deviations
- The kept e2e tests run as an unprivileged user and rely on a `0555` directory refusing the rename. A root test runner would not be refused and the test would fail; CI here runs as a normal user (uid 1000).
- The symlink-SRC test asserts the daemon's refusal, not the engine's generic open error from Phase 2, which the daemon check now pre-empts.

### Tradeoffs
- One helper for SRC and DST symlink/non-regular checks vs two inline checks: same rule on both operands, and the role in the message says which one.
- A canned-transport unit test for kept-at-staged-path vs a second test-only daemon seam in production code: the design says pick the cheapest honest seam, and the output shape is the CLI's own.

### Open questions
- None.

## Phase 4: Published docs

### Design decisions
- `README.md` `### lokr merge`, `crates/lokr/src/help.rs` `MERGE_LONG`/`MERGE_EXAMPLES` and `plugin/skills/merge/SKILL.md` (frontmatter included) now say SRC is deleted after a verified merge, and state the kept-SRC exit 1 (`<SRC> merged but not deleted: <reason>`, with `(now at <path>)`), the refusals, the hard-link rule and the cached-key rule. The wording follows `server.rs:merge` and `lokr.rs:cmd_merge`.
- The README runtime-dir bullet in the add section now names a merge SRC as well as DST, since `merge` refuses SRC under the runtime dir.
- The skill tells the agent to warn the user before merging because the delete is not undoable, and not to offer a separate delete step.
- The old "re-merge is a no-op" sentences are replaced: a re-merge now fails with `no archive at` because SRC is gone; a merge that adds nothing still deletes SRC.

### Deviations
- None.

### Tradeoffs
- The refusal list is one README bullet and one help paragraph vs one line per refusal: the help text stays short; the skill lists each one because the agent branches on them.

### Open questions
- None.
