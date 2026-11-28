# Implementation notes: `lokr rm`, a real-data round-trip suite, and a stress suite

Design: `docs/plan/2026-11-27-lokr-rm.md`.

## Phase 1: Size limits, real-data corpus, and lifecycle suite

### Design decisions
- Shortened staging names: `crates/lokr-core/src/names.rs:hidden_sibling`. When `.` + name + marker + pid would exceed `NAME_MAX` (255), the name becomes `.` + prefix + `~` + the first 16 hex digits of SHA-256(full file name) + marker + pid. The byte budget uses the pid's own digit count, so every name that fit before is unchanged. A UTF-8 name is cut on a character boundary (`prefix_at_char_boundary`) so log lines stay readable; a non-UTF-8 name is cut at the byte budget. Both forms still match `is_lokr_internal`.
- The long-archive-name refusal sits in `crates/lokr-core/src/engine/lock.rs:with_archive_lock`. Every write (add, watch batch, checkin write-back, merge DST) takes this lock before it touches the filesystem, so one check covers all of them, before any file is created. It returns the typed `EngineError::ArchiveNameTooLong { archive, len, limit }`, and the message names the 255-byte limit. The lock name is never shortened: a second spelling of a lock file would be a second lock.
- Open-file limit: `crates/lokr-daemon/src/harden.rs:raise_open_file_limit_with(get, set)` takes the two syscalls as closures (the `harden_with` pattern) and returns `OpenFileLimit::{Raised, AlreadyAtHard, NotRaised}`. `harden()` calls it after the two fatal calls. A failure is logged at warn and the daemon keeps running.
- Prefix shrink: `crates/lokr-core/src/engine/write.rs:read_prefix` was pulled out of `open_file` so it can be tested. It truncates and then calls `shrink_to_fit`. Its test asserts capacity < 64 KiB for a 10-byte source.
- `crates/lokr-core/src/testdata.rs`: `Model` wraps `BTreeMap<String, ModelEntry>`. It provides `file`/`dir`/`remove`/`bytes`, `add_parent_dirs` (the tree a directory argument to `lokr add` stores and a checkout creates), and `first_difference` (both directions, kind-aware, reports the entry and the byte offset). `ModelEntry` and `Model` have a hand-written `Debug` that prints lengths, never bytes, so a failing assert does not dump 8 MiB.
- `crates/lokr/tests/common/corpus.rs:read_archive` decodes with sevenz-rust2's `ArchiveReader` directly, not with lokr's `engine::extract`, so lokr's read path is never its own oracle. It fails if an archive holds a name twice (a map insert would hide the duplicate).
- The lifecycle merge expectation (`crates/lokr/tests/lifecycle.rs:merged`) is recomputed from the documented rules: dir onto dir dedupes, otherwise the dir is added; a file dedupes on the same bytes at its name or a keep-both name, otherwise it goes to the first free name among name, short and full. Only the name format comes from `collision::conflict_name`. The step also asserts the 1 MiB, 8 MiB and checkout-added 100,000-byte files are inserted, the edited `65537.bin` is renamed, and the stdout counts match the model's.
- The interop archive is built in two batches (the 8 MiB file alone in the second), so `7z x` extracts a raw-copied block and a new block.
- The e2e daemon's fd limit is set in the child before exec (`crates/lokr/tests/common/mod.rs:start_daemon_with_nofile`, `pre_exec` + `setrlimit`). `add_2000_files_under_a_1024_fd_soft_limit` also reads `/proc/<pid>/limits` and asserts `524288 524288`, which proves the daemon raised its own soft limit.

### Deviations
- `assert_archive_eq(archive, password: &str, model)` takes the password string, not an `ArchiveKey`. `ArchiveKey::password()` is `pub(crate)`, and the oracle decodes with sevenz-rust2 directly. Same effect, correct seam.
- `write_tree` / `read_tree` live in `lokr_core::testdata`, not in `tests/common/corpus.rs`. `corpus.rs::{write_to, assert_tree_eq}` wrap them. `crates/lokr-core/tests/interop.rs` cannot import the `lokr` package's test helpers and needs the same tree comparison. Same effect, correct seam.
- The default corpus holds 9,969,337 bytes of file data (about 9.5 MiB), not "about 10.5 MiB". The sizes the design lists add up to 9.5 MiB. They are implemented exactly as listed; the doc's total is an arithmetic slip.
- `stress_corpus(large_len)` takes the large size in bytes and materializes `File` bytes. The `Generated` entry, the `LOKR_STRESS_MIB` knob and its 64 MiB floor belong to Phase 5. Phase 5 should switch the two large entries to `Generated` (at 256 MiB the materialized model holds about 512 MiB in the test process).
- `harden_raises_the_soft_open_file_limit_to_the_hard_limit` first lowers its own soft limit below hard. This shell and the test process start at soft = hard = 524288, so without that step the test passed with the raise removed (measured: it did not bite until the step was added).

### Tradeoffs
- Staging-name budget from the pid's own digit count vs a fixed 10-digit worst case: names that fit before keep their exact form, and `is_lokr_internal` and the existing tests are unchanged. Distinctness holds per pid either way.
- `add_2000_files_under_a_1024_fd_soft_limit` uses 100-399 byte files, not 1-4 KiB. File count is what this test measures; file size belongs to the stress suite.
- The two files the lifecycle adds in a checkout go into existing directories. Phase 1 does not pin write-back's handling of a new directory, and a new dir would make the model depend on that behavior instead of the rules this phase tests.
- The `[profile.dev.package.*]` overrides apply to every version of each named crate (one version of each is in the graph today: sevenz-rust2 0.27.0, lzma-rust2 0.26.0, aes 0.9.4, sha2 0.11.2, crc32fast 1.5.6). `cargo tree -e normal` shows a release build of `lokr` resolves `lokr-core` with no features, so `testdata` is not in it.

### Measurements
- `otto ci` wall time, warm, same host:
  - before (5ea35d7): `otto ci  358.97s user 2.31s system 236% cpu 2:32.63 total`, 298 tests
  - after: `otto ci  41.41s user 4.66s system 112% cpu 41.127 total`, 321 tests (23 new)
  - per test binary, before -> after: add 15.86s -> 1.92s, checkout 27.37s -> 3.71s, custody 3.78s -> 0.49s, merge 61.43s -> 2.53s, watch 28.64s -> 9.16s, lifecycle (new) 19.81s
- Why CI got faster: the existing tests' payloads are 0-14 bytes, and each key derivation runs 2^19 SHA-256 rounds (`KDF_NUM_CYCLES_POWER = 19`). Measured by removing only the `sha2` override: `cargo test -p lokr --test merge -- --test-threads=1` took 56.70s without it and 2.77s with it.
- `otto cov`: exit 0, `otto cov  64.17s user 7.62s system 183% cpu 39.215 total`. Lines 90.8% (6159/6781), functions 83.2% (786/945), regions 88.6%. The lifecycle test took 20.47s under instrumentation.
- `otto mutants --shard 1/947 --jobs 1`: round-robin over the 947-mutant list selects exactly one mutant, in the `lokr` package, so the whole `lokr` test suite runs (lifecycle and its 8 MiB file included). Output: `Unmutated baseline in 5s build + 27s test`, then `MISSED crates/lokr/src/bin/lokr.rs:60:9: replace Command::name -> &'static str with "" in 0s build + 27s test`, `1 mutant tested in 60s`. Wall time `1:00.63`, exit 2. That mutant predates this phase: `Command::name` only feeds a debug log line. The `rc` file the task wrote in the repo root was removed with `rkvr rmrf`.

### Tests broken on purpose
- `add_255_byte_name_deletes_the_source`, with `hidden_sibling` forced to the unshortened form: fails with `Error: 1 sources archived but not deleted: ... cannot rename to .../.aaaa...lokr-del-3603844: File name too long (os error 36)`, the round 2 reproduction.
- `add_2000_files_under_a_1024_fd_soft_limit`, with the `RLIMIT_NOFILE` raise removed from `harden()`: fails with `archive .../many.7z not published: cannot open source .../many/f1009: Too many open files (os error 24)`, the round 2 reproduction.
- `lifecycle_round_trip_is_byte_identical`, with one byte flipped at offset 5,000,000 of the model's `corpus/sizes/8mib-plus-3.bin`: fails with `archive .../first.7z differs from the model: "corpus/sizes/8mib-plus-3.bin": bytes differ at offset 5000000 (expected 8388611 bytes, found 8388611)`.
- `seven_zip_extracts_every_entry_byte_identical`, with one byte flipped at offset 2999 of the model's 255-byte-name entry: fails naming `corpus/long/lll...l.pdf` and `offset 2999`.
- Unit tests, each with one targeted source change, all fail: `a_255_byte_name_gives_a_staging_name_within_the_limit`, `long_names_sharing_a_240_byte_prefix_stage_apart` (hash of the first 10 bytes only), `a_name_that_fits_is_not_shortened` (threshold off by one), `a_shortened_utf8_name_is_cut_on_a_char_boundary` (boundary check disabled; the test uses pid 42 so the byte budget is odd), `lock_name_fits_up_to_the_limit` (`<` for `<=`), `an_archive_whose_lock_name_is_too_long_is_refused_before_any_file` (check disabled), `read_prefix_shrinks_the_buffer_to_the_bytes_read` (no `shrink_to_fit`), `read_prefix_stops_at_the_prefix_size_and_reads_empty_as_empty`, `harden_raises_the_soft_open_file_limit_to_the_hard_limit` (raise removed), `open_file_limit_is_raised_to_hard`, `open_file_limit_already_at_hard_is_left_alone`, `open_file_limit_failure_is_not_fatal`, and all eight `testdata::tests`.

### Open questions
- `ArchiveNameTooLong` is new user-visible behavior: an archive name over 245 bytes is refused. README does not mention it. Add a line in Phase 4's README pass, or is the error message enough?

## Phase 2: Engine remove

### Design decisions
- `crates/lokr-core/src/engine/remove.rs:remove` takes the archive lock (`with_archive_lock`), then in `remove_locked`: stat the archive (missing is the new typed `EngineError::NoArchive`, message `no archive at <path>`, and `remove` never creates one), `open_accepted`, `check_inventory` (invalid name -> `EngineError::EntryName`, a name held twice -> `EngineError::DuplicateEntry`, the extract/merge pattern), then `select(&entries)`, then `write_locked` with a remove-only `WriteSpec`. The selector never runs on a refused inventory or a missing archive.
- An empty selection is `EngineError::InvalidSpec { problem: SpecProblem::NothingSelected }`, raised in `remove_locked` before `write_locked`: no temp file, the archive is byte-identical.
- A selected name that is not in the archive is refused by the existing `validate_spec` (`SpecProblem::RemoveMissing`), so the selector cannot cause a partial remove.
- `RemoveReport { removed: BTreeSet<String>, publish: Publish, source_blocks_decoded, raw_copied_blocks, dropped_blocks }`. The counts are what the success criteria assert on; `removed` is sorted by construction, which Phase 3's sorted, byte-capped preview needs.
- The third block category lives in `crates/lokr-core/src/engine/write.rs:BlockPlan::of`: from the header inventory and `spec.remove` it sorts every block with a removed entry (`touched`) into `decoded` (a survivor remains) and `dropped` (none remains). Raw-copied blocks are the untouched ones. A dropped block is skipped in the push loop: no decode, no copy. The renumbering falls out of the existing code: `ExpectedInventory::push_raw_block` and `push_raw_block` on the writer both assign new indices in push order. The inventory gate needs no change: removed names were already left out of the expected set.
- `WriteReport` gains `dropped_blocks` so the count is observable through `write` too, and the write's debug line reports it.

### Deviations
- Signature: the doc gives `select: &dyn Fn(&[EntryInfo]) -> Result<BTreeSet<String>>` returning `Result<RemoveReport>`. Implemented as `remove<E: From<EngineError>>(archive, key, select: impl FnOnce(&[EntryInfo]) -> Result<BTreeSet<String>, E>, hooks) -> Result<RemoveReport, E>`. The daemon's selector (Phase 3) fails with its own errors (`matches no entry`, live checkout) in `eyre::Report`; a generic `E` lets those pass through unchanged while engine failures convert via `From`, with no stringly-typed `EngineError` variant. `FnOnce` lets the selector own or mutate captured state (the `Checkouts` lookup). Same effect, correct seam.
- New error variant `EngineError::NoArchive` for the missing-archive refusal; the doc says "refuses a missing archive" without naming a variant.

### Tradeoffs
- Missing-archive check by `symlink_metadata` under the lock vs letting `open_accepted` fail with `Io NotFound`: the typed variant gives Phase 3 a match arm and the doc's exact message, and the check is under the lock so it cannot race a concurrent writer's rename.
- Tests in `crates/lokr-core/src/engine/remove/tests.rs` (the `merge/tests.rs` layout) with their own fixture, vs appending to `engine/tests.rs` (already 694 lines). The contents oracle reads with sevenz-rust2's `ArchiveReader`, not lokr's extract.
- `BlockPlan` unit test lives in `write.rs`'s test module because `BlockPlan` is private to `write.rs`.

### Tests broken on purpose
Each with one temporary source change, reverted after; each failed:
- `remove_whole_block_decodes_nothing`: `BlockPlan` puts every touched block in `decoded` (no drop). Fails `a block with no survivors is never decoded`, left 1, right 0.
- `remove_from_shared_block_reencodes_only_survivors`: every non-dropped block decoded, none raw-copied. Fails on `raw_copied_blocks`, left 0, right 1.
- `remove_every_entry_leaves_a_valid_empty_archive`: the dropped-block `continue` removed, so a dropped block is still pushed raw. Fails `NotPublished ... BlockCount { expected: 0, actual: 2 }`.
- `remove_nothing_selected_leaves_archive_byte_identical`: the `removed.is_empty()` check disabled. Fails `unwrap_err() on an Ok value: RemoveReport { removed: {}, ... }` (the archive was rewritten).
- `remove_mixed_blocks_raw_reencode_and_drop`: a dropped block treated as raw (kept in the raw list and pushed, `dropped_blocks = 0`). Fails `NotPublished ... Inventory ... Unexpected("c/one.bin")`.
- `remove_refuses_a_missing_archive_before_select`: the `NotFound` arm disabled. Fails with `Io { context: "cannot stat archive", ... NotFound }` instead of `NoArchive`.
- `remove_refuses_an_inventory_with_a_duplicate_name_before_select` and `..._invalid_name_before_select`: `check_inventory` call removed. Both fail.

### Measurements
- `otto ci`: exit 0, `✅ All CI checks passed!`, 333 tests passed (321 after Phase 1, plus 12: 11 in `engine::remove::tests`, 1 `block_plan_sorts_blocks_into_raw_decoded_and_dropped`).

### Open questions
None.

## Phase 3: Wire, daemon, CLI

### Design decisions
- Wire: `Request::Remove { archive, names, glob }` and `OpResult::Removed { removed: u64, names, more: u64 }` in `crates/lokr-ipc/src/lib.rs`. The hand-written `Debug` gains a `Remove` arm showing every field (no field can hold a secret). `PROTOCOL_VERSION` stays 1.
- Operand matching lives in `crates/lokr-daemon/src/remove.rs`. `Operands::parse(typed, glob)` normalizes every operand with `normalize_entry_name` and classifies by `--glob` alone. `Operands::select(archive, entries)` builds `P` (`selectable_paths`), selects per operand, and returns the union of each selected path's slash-bounded subtree (`subtree`, a `BTreeSet` range scan). The first operand, in argument order, that selects nothing is `NoMatch` (`<operand> matches no entry in <archive>`, the operand as typed).
- Glob matcher: each pattern segment is its own `globset` glob (`literal_separator(true)`). A `**` segment spans zero or more path segments, one or more when it ends the pattern (globset's own `a/**` does not match `a`). A dynamic-programming match over (pattern segment, path segment) applies the hidden rule per segment: a path segment starting with `.` matches only a pattern segment starting with `.`, and `**` never spans one. `per_segment_matcher_agrees_with_globset_on_visible_paths` checks this matcher against a whole-pattern `globset` match on 15 patterns x 12 visible paths.
- Byte-capped preview: `remove::preview(removed, NAME_PREVIEW_BYTES)` lists the sorted names while the running sum of each name's JSON-encoded length plus a separator stays within 64 KiB; `more` counts the rest. `json_len` computes serde_json's escaped length directly (tested equal to `serde_json::to_string(..).len()` on quotes, backslashes, control characters, DEL and non-ASCII).
- `crates/lokr-daemon/src/server.rs:remove` follows the merge handler: `identity_of` -> `check_archive_destination` -> `Operands::parse` -> `no archive at` -> plaintext-header refusal (the doc's exact message, not the merge `Policy` text) -> `resolve_key` -> `engine::remove`. Its selector closure first calls `Checkouts::live_of(&identity)` and fails `<archive> has a live checkout (<ids>); check it in first`, then matches the operands. Both run under the archive lock, after any `NeedPassword` round trip. `PublishedUncertain` maps to the existing `archive written, durability not confirmed: ...`. A success logs one info line with the removed count and the decoded / raw-copied / dropped block counts.
- Every `Response::Error` is logged at warn in `server.rs:handle`. `request_subject` is computed before the request is moved and reads only the kind, archive, checkout id or merge src/dst, never a password field. With `error_log_line` it gives `<kind> <archive> failed: <message>`, e.g. `rm /w/box.7z failed: x matches no entry in /w/box.7z`.
- `Checkouts::live_of(archive)` returns the sorted ids of that archive's live checkouts. `Checkouts::create` now runs `create_locked` inside `engine::with_archive_lock(archive, ..)`, from before `make_dir`/extract until after `track()`. `create_locked` is the old body otherwise unchanged.
- Pause seam: `CheckoutSeams::before_track: Option<PathHook>`, run with the checkout dir after the extract, under the lock. `seams.rs:checkout_seams_from_env` runs `<script> before-track <dir>` (the existing `LOKR_TEST_SEAM_HOOK` script) beside `extract-entry`. `CheckoutSeams` got a hand-written `Debug` (a boxed hook has none).
- CLI: `Command::Rm { archive, names (value_name NAME|PATTERN, required), --glob }`, `Command::name` -> `"rm"`, dispatch, and `cmd_rm` modeled on `cmd_merge`: absolutize the archive, send operands as typed. The stdout text is `crates/lokr/src/removed.rs:render`. `escape_control` writes each control character as its Rust escape (`\n`, `\u{1b}`), so a name cannot fake a line or move the cursor. It lives in the lib so it has unit tests; the bin stays thin.
- `crates/lokr/tests/remove.rs`: every archive is built by `lokr add box.7z corpus` from the Phase 1 corpus on disk. After every rm the archive is decoded with sevenz-rust2 and compared to the model both ways (`corpus::assert_archive_eq`). Every refusal also asserts the archive file is byte-identical and stdout is empty. `rm_waits_for_a_checkout_in_progress` pauses a `lokr checkout` in the seam (the script touches `paused`, then waits for `resume`), starts `lokr rm`, asserts it is still running 1 s later and nothing was written, then releases the checkout and asserts rm exits 1 naming the checkout's id.

### Deviations
- Glob semantics are implemented per segment (globset per pattern segment plus an own `**` rule), not as one whole-pattern `globset` match with the hidden check applied afterwards, as the doc words it. A whole-pattern match does not say which path segments a `**` covered, so "`**` included" in the hidden rule cannot be checked after the fact. Same rule, correct seam; agreement with whole-pattern globset on visible paths is tested. Consequence: a `[...]` class or `{a,b}` alternation that contains `/` is split at the `/` (an unclosed `[` then fails as `is not a valid glob pattern`).
- The doc's Architecture gives operand validation no place. `Operands::parse` runs after `check_archive_destination` and before the archive checks and the key, like `add`'s plan: an invalid operand fails before any password prompt.
- The pause seam runs after the extract and before `manifest.save`, not between `save` and `track()`. Both are between extract and `track()` under the lock. Before the save, a failing seam goes through the existing cleanup path and leaves neither a dir nor an orphan manifest (`a_failing_before_track_seam_leaves_no_checkout`).
- `<operand> is not a valid entry name: <reason>` uses short reasons (`it has a \`..\` segment`, `it is empty after normalization`, `it holds a NUL or a backslash`) instead of `EntryNameError`'s Display, which repeats the operand.
- The doc's `<archive> has a live checkout (<id>...)` lists every live id of that archive, joined by `, `.
- Resolved Decisions item 17 says the daemon logs every request at info. The request line is at debug (`server.rs:handle`, unchanged). The new warn line and the new info line on a successful rm are what reach the default-filter log.

### Tradeoffs
- The e2e rm tests other than `rm_removes_named_entries_and_keeps_the_rest_byte_identical` use the default corpus minus its 1 MiB and 8 MiB files (`small_corpus`). The boundary sizes around the 64 KiB prefix, the odd names, the 255-byte name and the 32-level path stay. The first test runs the full corpus and removes `65536.bin` from the block it shares with the 8 MiB file, so the 8 MiB survivor is re-encoded and compared. The remove binary takes 16.3 s under `otto test`.
- Checkout atomicity is tested at two levels: a unit test with an in-process pause (`create_holds_the_archive_lock_until_the_checkout_is_registered`, which also asserts the waiting locker then sees the checkout registered), and the e2e seam test through the CLI and the daemon binary.
- `rm` passes `WriteHooks::none()`, so no e2e test drives rm's `PublishedUncertain` path. The mapping is the same one-liner merge and checkin use, and the engine's `PublishedUncertain` is covered in `lokr-core`. Wiring rm into `AddSeams`' engine hooks would make every rm e2e test run the seam script at three points.
- Error order: operand validity before archive existence, so `lokr rm missing.7z a/../b` reports the operand. Both are refusals before any key; the doc does not order them.

### Tests broken on purpose
Each with one temporary source change, applied by a driver script in the session scratchpad and reverted after the run. Each failed:
- `rm_removes_named_entries_and_keeps_the_rest_byte_identical`: literal operand stored as typed, not normalized. Fails: `./corpus/names/résumé.pdf` matches no entry.
- `rm_glob_matches_entry_names`: `--glob` ignored (every operand literal). Fails: rm exits 1, `corpus/small/note-1?.txt` matches no entry.
- `rm_literal_bracket_name_is_never_a_glob`: a literal holding `[` compiled as a glob. Fails: stdout `removed 1\n  corpus/names/report1.pdf`.
- `rm_glob_skips_hidden_names`: `is_hidden` always false. Fails: stdout `removed 5` with `corpus/names/.hidden.pdf`.
- `rm_directory_removes_its_subtree`: (a) subtree not slash-bounded. Fails: `removed 45` (`corpus/small2` taken). (b) `P` holds entry names only. Fails: `rm implicit: Error: corpus/small matches no entry in .../implicit.7z`.
- `rm_glob_matching_a_dir_takes_its_subtree`: a glob-selected path does not pull its subtree. Fails: `removed 1\n  corpus/small/level2`.
- `rm_no_match_exits_1_and_writes_nothing`: an operand with no match is skipped when there are others. Fails: exit 0, `removed 1`.
- `rm_last_entry_leaves_an_empty_archive`: an emptied archive is deleted after the write. Fails: `open .../box.7z with sevenz: ... NotFound`.
- `rm_missing_archive_fails_before_any_password`: the no-archive and plaintext-header checks removed (key first). Fails: `Error: --password-stdin: no password for .../nope.7z` (it prompted).
- `rm_refused_while_checked_out`: the live-checkout check disabled. Fails: exit 0, `removed 1`.
- `rm_waits_for_a_checkout_in_progress`: `Checkouts::create` without the archive lock. Fails: `rm finished while a checkout was between extract and registration`.
- `password_never_logged`: the `Response::Error` warn line removed. Fails: `lokr-daemon.log has no "rm .../rm.7z failed: statement.pdf matches no entry in .../rm.7z"`.
- `help_lists_every_subcommand`: subcommand renamed `remove`. Fails: `--help missing rm`. `built_subcommands_are_no_longer_stubs`: rm dispatch bails `not implemented`. Fails: `["rm", "a.7z", "f"]: Error: not implemented`.
- `lokr-ipc`: `remove_debug_shows_every_field` (Debug arm omits `glob`), `remove_wire_shape_is_tagged` (`#[serde(rename = "rm")]`), `every_request_round_trips` (`glob` `#[serde(skip)]`), `every_response_round_trips` (`more` `#[serde(skip)]`). All fail.
- `checkout::tests`: `create_holds_the_archive_lock_until_the_checkout_is_registered` (no lock in create), `live_of_lists_only_that_archives_checkouts` (archive filter removed), `a_failing_before_track_seam_leaves_no_checkout` (seam error ignored). All fail.
- `server::tests`: `remove_asks_for_a_password_then_removes_and_lists` (reply lists no names), `remove_refusals_that_need_no_key_come_before_a_password` (`Operands::parse` moved below `resolve_key`; fails `expected an error, got NeedPassword`), `request_subject_names_kind_and_archive_never_a_password` (merge subject drops src). All fail.
- `remove::tests` (24), each with its own change: literal selects every path it is a byte prefix of (`literal_selects_only_its_own_name` first did not bite; `top.pdf.bak` was added to the fixture and then it failed), literals compiled as globs, literal not normalized, an unclosed `[` compiled as a never-matching glob, subtree not slash-bounded, `P` without implicit dirs, `P` with every byte prefix, the pattern compiled whole (`*` crossing `/`), glob segments never matching, hidden rule off, no subtree for a selected path, only the last operand's selection kept, no-match skipped, an empty inventory returning an empty selection (`an_empty_archive_matches_nothing`; a first break that let a lone `**` match the empty path did not bite, because `P` is empty and no path is ever tested), only the first implicit dir in `P`, the last name never listed, no byte cap, cap off by one, raw length instead of encoded, control characters counted as 2, trailing `**` matching zero segments (bites both `per_segment_matcher_agrees_with_globset_on_visible_paths` and `trailing_double_star_needs_one_segment`), `**` crossing hidden segments, a reworded `..` reason. All fail.
- `removed::tests`: no escaping, the `... and M more` line dropped, the line printed for `M = 0`. All fail.

### Measurements
- `otto ci`: exit 0, `✅ All CI checks passed!`, 379 tests passed (333 after Phase 2, plus 46: 2 `lokr-ipc`, 24 `remove::tests`, 3 `checkout::tests`, 3 `server::tests`, 3 `removed::tests`, 11 in `tests/remove.rs`). Wall time `otto ci  60.44s user 5.45s system 111% cpu 58.941 total`. The remove binary: 16.26 s.

### Open questions
- Checkout now takes the archive lock, so the first checkout creates `<archive>.lokr-lock` beside the archive. A checkout used to be read-only on the archive's directory. Now an archive in a directory lokr cannot write to cannot be checked out (`cannot open lock file`), and neither can one whose name is too long for its lock file (`ArchiveNameTooLong`, over 245 bytes). The design takes the lock for atomicity (API Design, Live checkout) without naming this. Acceptable as is, or does Phase 4's README say so?
- Phase 4's README `**rm.**` paragraph should state the glob details this phase pins: `*`/`?`/`[...]` stay within one segment, `**` spans segments, a trailing `dir/**` takes everything under `dir` but not the `dir` entry itself (use `dir` for that), and a hidden segment needs a literal `.` even under `**`.

## Phase 4: Lifecycle, interop, docs, plugin

### Orchestrator decisions
- Checkout takes the archive lock, so it writes `<archive>.lokr-lock` beside the archive. README (`**checkout.**`) states that checkout needs a writable archive directory, and the `**rm.**` paragraph states that an archive name over 245 bytes is refused (`ArchiveNameTooLong`). This answers the Phase 1 and Phase 3 open questions.
- The `**rm.**` paragraph states that `dir/**` removes everything under `dir` but not a `dir` entry itself (use the literal `dir` for the whole subtree), and that a hidden segment needs a literal `.` even under `**`.
- No e2e test for rm's `PublishedUncertain` path is accepted: same one-line mapping as merge and checkin.

### Design decisions
- `crates/lokr/tests/lifecycle.rs` step 8 (after the final check-ins) runs, on each archive, a literal subtree rm and a `--glob` rm: first.7z `corpus/small/level2` then `--glob corpus/names/*.pdf` (keeps `.hidden.pdf`); second.7z `corpus/only-second` then `--glob corpus/small/note-0?.txt`. Each step asserts stdout `<archive>: removed N` with N computed from the model, then `assert_archive_eq`; afterwards each archive is checked out, `assert_tree_eq`'d and checked in (0 files written back), then compared again.
- The model's expected removals are computed in the test from the rules (`Rm::apply`, `glob_selects_with_subtree`), not read from lokr. The helper handles only the two glob shapes the test uses.
- `crates/lokr-core/tests/interop.rs`: the corpus-in-two-batches setup moved into `corpus_archive`, shared by the extract test and the two new tests. `seven_zip_tests_archive_after_remove` removes the `corpus/small/level2` subtree, the 8 MiB file (its own block, so dropped) and `65536.bin` (shared block, re-encoded), asserts `dropped_blocks == 1` and `source_blocks_decoded == 1`, then `7z t` and `7z x` compared to the model. `seven_zip_tests_emptied_archive` removes every entry, then `7z t` (`Everything is Ok`, `Files: 0`) and `7z l -slt` with no `Path = corpus` line.
- README: Commands block, `rm` bullet in the intro, `**rm.**` paragraph, checkin and checkout sentences, plugin sentence (five skills), the `otto interop` line. `plugin/skills/rm/SKILL.md` (confirm names first; never rerun after `durability not confirmed`, since the retry fails with `matches no entry`), `plugin/README.md`, and the `plugin.json` description.

### Deviations
- `plugin/.claude-plugin/plugin.json` description edited to mention removal; the phase text does not list it. It is a published surface that enumerates what the plugin does (CLAUDE.md "Published surfaces"), so it moves with the skill.
- The emptied-archive test adds a `7z l -slt` check beyond the phase's "`7z t` clean". `7z t` of an archive that still held a bare dir entry also prints `Files: 0` and no folder count, so `7z t` alone cannot tell an emptied archive from one that kept a dir (measured: the break below).

### Tradeoffs
- The lifecycle's rm step runs after the last step-7 check-ins and re-checks out each archive, vs only comparing the archive: the phase says "both are compared again", and a tree compare also proves a post-rm checkout works.
- A per-test model-side glob matcher in the lifecycle vs reusing the daemon's matcher: reusing it would make lokr its own oracle.

### Tests broken on purpose
Each with one temporary change, reverted after; each failed:
- `lifecycle_round_trip_is_byte_identical` (rm step): daemon `is_hidden` always false. Fails: `Glob("corpus/names/*.pdf"): .../first.7z: removed 5` against the model's 4.
- `seven_zip_tests_archive_after_remove`: one byte flipped at offset 500000 of the surviving `corpus/sizes/1mib-plus-7.bin` in the model. Fails: `7z x ... after remove differs from the model: "corpus/sizes/1mib-plus-7.bin": bytes differ at offset 500000`.
- `seven_zip_tests_emptied_archive`: the selection skips the first entry (the `corpus` dir). `7z t` still passed; the first version of the test did not bite. After adding the `7z l -slt` check it fails: `entries left in the emptied archive: ["Path = corpus"]`.

### Measurements
- `otto ci`: exit 0, `All CI checks passed!`, 379 tests (unchanged: no new `ci` test, the lifecycle test grew a step). `otto interop`: exit 0, 7 passed including both new tests. Lifecycle test alone: 31.2 s.

### Open questions
None.

## Phase 5: Stress suite

### Orchestrator decisions
- 2026-11-28, Scott: "these tests cannot run this long repeatedly. if its a one time stress test, then fine. otherwise, this cant continue." `otto stress` is an on-demand, one-time measurement, never a routine or pre-release step. CLAUDE.md and README "Build and test" describe it as on demand and long-running. Design doc amended: the Risks row "Stress suite never run" (mitigation), the Rollout Plan (no `otto stress` step before release), and a note on the 2026-11-28 Resolved Decision that said "cheap enough to run before every release".
- 2026-11-28, Scott's ruling, option B: the full `LOKR_STRESS_MIB=1024` run was stopped by the orchestrator after its first test (its processes were killed on purpose; the `exit 1` is that kill, not a failure). The 1 GiB evidence is `stress_add_and_checkout_large_files` only. README states as a known limit that the other six tests were not measured at 1 GiB. The default stays 256. Design doc amended: the Phase 5 bullet that required a full 1024 run, and the success criterion "The implementation notes hold the table for both runs", now read: full table at 256, test 1 only at 1024.
- Remaining runs kept minimal: each negative control ran once per corpus shape, on its targeted test only (`--exact`), with no full-suite reruns.
- 2026-11-28, Scott: "the normal sizes of these files is images, text and video files, no more than 30m long. estimate the sizes and then make the tests use realistic sizes", and 30m means "b, 30 minutes of video". This supersedes the stress sizes. Sizes (Pixel defaults): photo 2-5 MB (at most 15), text/PDF 1 KB-10 MB, 1080p30 video about 120 MB/min, so 30 minutes is about 3.5 GB. Changes made: `LOKR_STRESS_MIB` defaults to 3584 (the 64 floor stays for debugging runs). The large incompressible file is the video, `L` bytes (`stress/big/video.bin`). The large compressible file is a 10 MiB document. The batch's small files are 20 photos of 2-5 MiB plus 5 notes of 1-4 KiB. `stress_many_files` keeps 5,000 files of 1-4 KiB as the count axis. In `stress_merge_large_files` only `big/new.bin` is `L`, and `same.bin` / `conflict.bin` are photo-sized. In `stress_rm_large_and_shared_blocks` the second-batch file is a 360 MiB clip (3 minutes). The watch test generates each chunk as it writes it and asserts the longest gap between closes stays under 5 s. Free space is `3 L` + 1 GiB. Memory bounds are unchanged. Design doc amended: Test corpus stress bullets, Host budget, the Stress suite table, the 2026-11-28 watch Resolved Decision, the Phase 5 bullets and criteria, Acceptance Criteria, Performance, and the two Risks rows that named 256 MiB / 1 GiB. That also answers this phase's first open question below.
- 2026-11-28, Scott, after more than two hours in Phase 5: "its been hours". The orchestrator stopped the full `LOKR_STRESS_MIB=3584` run after its first test. The `otto` exit there is that kill, not a failure. Realistic-size evidence is test 1 at 3584. Tests 2-7 ran once at `LOKR_STRESS_MIB=256` with the realistic mix otherwise unchanged. README states the known limits: a 30-minute video takes about 20 minutes to add (LZMA2 at about 2.9 MiB/s on one core), and tests 2-7 were not run at 3584. The default stays 3584. Design doc amended: the Phase 5 run bullet, its criteria, and the Acceptance Criteria stress line.

### Design decisions
- `ModelEntry::Generated(Generated)` in `crates/lokr-core/src/testdata.rs`. A `Generated` is a style (`Incompressible` / `Compressible`), a seed, a length and a map of single-byte patches (`set_byte`, `push`). `GeneratedReader` streams it: `Counter` is the endless SHA-256 counter stream and `Words` picks one word per counter byte. `incompressible()` and `compressible()` are now `Generated::...to_vec()`, so the in-memory and streamed bytes come from one implementation. `compressible_streams_the_words_it_always_picked` pins the streamed words to the original materialized algorithm.
- The checkin test's edits (flip at `L/2`, append 1 byte) are patches on the `Generated` entry, so the expected 1 GiB file is never held.
- Every comparison now streams: `ModelEntry::difference(name, Actual)` compares in `CHUNK` (1 MiB) pieces via `stream_difference`. `Comparison` (from `Model::compare`) takes entries one at a time, both ways, keeps every difference by name and reports the first in name order, so the result does not depend on visit order. A name visited twice is a difference. `Model::first_difference`, the new `testdata::tree_difference` and `common/corpus.rs:assert_archive_eq` (sevenz `for_each_entries`, draining each entry after the comparison) all go through it. `corpus::read_archive` (whole-archive materialization) is gone.
- `stress_corpus(large_len: u64)` (realistic sizes) holds the video (`STRESS_VIDEO`, `large_len` bytes), the 10 MiB document, the 20 photos and the 5 notes as `Generated`. The 5,000 count-axis files stay in memory (about 12 MiB). `tests/stress.rs:phone_batch` is the corpus minus `stress/many`: one add, one solid block.
- Watch test: one `GeneratedReader` over the whole video. Each of the 16 chunks is `io::copy(reader.take(chunk))` into an open-append-close, so the test process never holds a chunk. The time between closes is measured; at 64 MiB the longest gap was 0.26 s, against a limit of 5 s (`WATCH_MAX_GAP`).
- The harness is `crates/lokr/tests/common/stress.rs`. `Stress::new(name, need)` reads `L` (`LOKR_STRESS_MIB`, default 256; below 64 or not a number panics), gets `B` (a process-wide `OnceLock`: a fresh `Env` and daemon add one 16 MiB incompressible file, so whichever test runs first measures it), prints `L`, `B` and `B + L/2`, and checks free space with `statvfs`, failing with the mount (longest `/proc/self/mounts` prefix), the free space, the need and the shortfall. `start_setup`/`stop` run setup daemons. `measure(step, bound, keys, run)` starts a fresh daemon, `lokr unlock --password-stdin`s each key, reads `VmRSS`, runs the step, reads `VmHWM`, prints the row, asserts `growth < B + L/2` on `Bound::Streaming`, and SIGTERMs the daemon. Every daemon is started by `start_daemon_with_nofile(1024, 524288)`. A `Drop` on panic prints the step, the mount and its free space, the daemon's `Max open files` line from `/proc/<pid>/limits` and its exit status (or "still running").
- Measured steps send an empty stdin. A step only succeeds if the key reached the fresh daemon through `lokr unlock`.
- Edits for the checkin test are made after the setup daemon has stopped, so its SIGTERM shutdown save has nothing to write. The checkout then survives into the measured daemon through `Checkouts::recover`.
- `stress_rm_large_and_shared_blocks` also asserts the daemon's `remove:` info line: step 1 `(1 decoded,`, step 2 `(0 decoded, ...` ending `, 1 dropped blocks)`.
- `stress_many_files` removes `--glob 'stress/many/d?[02468]'` (25 dirs, 2,525 entries; the names encode to more than 64 KiB) and checks the reply: first line `removed 2525`, the listed names are a prefix of the sorted removed names, and listed + M = 2,525 with M > 0. The checkout in step 2 is checked in by an unmeasured setup daemon, because a live checkout would refuse step 4's rm.
- `otto stress` (`.otto.yml`): `set -o pipefail`, the cargo command through `tee` into a `mktemp` log, then fails unless the last `test result: ok. N passed` has N >= 7.
- Harness unit tests (`stress_mib_defaults_to_256_and_refuses_below_64`, `proc_status_lines_parse_in_kib`, `mount_of_a_path_is_a_prefix_of_it`) are plain `#[test]`s in `tests/stress.rs`, so `otto test` runs them. Inside `common/` they would run in every test binary.

### Deviations
- A code fix outside the phase's file list: `crates/lokr-core/src/engine/write.rs` now writes the temp archive through `BufWriter::with_capacity(TEMP_WRITE_BUFFER = 1 MiB, ..)` and flushes it with `into_inner` before the fsync. Found by `stress_watch_archives_a_large_file_written_slowly`, which failed at `L` = 64: growth 301.9 MiB against a bound of 122.0 MiB. Root cause, measured: an RSS sampler showed the daemon flat while the chunks were written, then growing linearly (about 9 MiB/s) for the whole length of the batch's add. A temporary probe counted 538,266 inotify events on `.box.7z.lokr-tmp-<pid>` from one 64 MiB batch, and 252 MB of trace log. The encoder wrote the temp file unbuffered, about 125 bytes per write. The watch's archive sits in its own watched dir (the documented layout), so every write was a modify event, queued in the watcher's unbounded `mpsc::channel` while its one thread ran the add. That is about 560 bytes of daemon memory per event, growing with archive size (about 1.1 GiB at 256 MiB). After the fix the same run produced 71 temp-file events and grew 90.3 MiB (= B). The CLI add never showed it, because its archive is not in a watched dir. Fixed rather than recorded as a limit, per the design's own stance on stress findings (Resolved Decisions, 2026-11-28, panel round 2). The negative control is the pre-fix run itself. `otto interop` passes 7/7 after the change.
- `Generated` carries a style and patches beside `{ seed, len }`. The stress corpus needs a compressible large file, and the checkin test needs a flipped and an appended byte.
- Free space, first sizes: `6 L` per test and `12 L` for merge. With realistic sizes, every test needs `3 L` + 1 GiB (`tmpfs_need`): the archive, a checkout or staged copy, and the temp archive beside it, plus the photos and the clip. The design doc now says so.
- The suite's temp dirs follow `TMPDIR`. In this session that was the scratchpad on `/media/saidler/4tb` (the failure diagnostics printed `mount /media/saidler/4tb: 1513139.7 MiB free`), not the `/tmp` tmpfs the doc assumes. Run from a normal shell, `tempfile` uses `/tmp`.
- `B` is measured once per test process (the first test in a run), not once per test. The doc says "the first test step in every run"; each test prints the `B` it uses.
- `ModelEntry::file_len` rather than `len` (clippy `len_without_is_empty` on an enum where `None` means dir).

### Tradeoffs
- Streaming comparisons everywhere vs a separate streaming path only for stress: one oracle for the default corpus and the stress corpus, so `otto ci` exercises the same comparison code the stress suite relies on. The lifecycle test stays green (32.7 s).
- A 1 MiB write buffer vs 8 KiB: at 8 KiB a 1 GiB archive would still queue about 131,000 events (about 70 MiB) in a watcher. 1 MiB caps it at about 1,000 events per GiB, at a fixed 1 MiB per write.
- Bounding the watcher's event channel, or filtering lokr's own temp files before queueing, would also fix it and is not done: the buffer removes the cause (tiny writes) with one local change. A watched dir with another writer making many small writes during a long add could still fill the channel; not observed.
- Negative controls were run in an rsync copy of the tree (`--exclude target --exclude .git`) with its own `CARGO_TARGET_DIR`, so the real tree was never edited and the concurrent `otto stress` build was unaffected.

### Measurements
- `otto ci`: exit 0, `✅ All CI checks passed!`, 390 tests passed (379 + 8 new `testdata` unit tests + 3 stress-harness unit tests). Wall time `otto ci  82.62s user 6.45s system 127% cpu 1:10.02 total`. Re-run on the final code: exit 0, 390 passed, test stage 1m10s.
- `otto interop`: exit 0, 7 passed.
- History, first sizes (two `L` files and 20 small files of 1-4 KiB; superseded by realistic sizes). `otto stress` at the then-default `L` = 256 MiB: exit 0, `test result: ok. 7 passed; 0 failed`, `stress: 7 passed`, `otto stress  2390.95s user 12.02s system 99% cpu 40:14.79 total`. `codec baseline B = 91.5 MiB (fresh daemon adding 16 MiB incompressible, 4.66 s)`. Every test printed `L = 256 MiB, B = 91.5 MiB, streaming bound B + L/2 = 219.5 MiB`. `stress_many_files` printed `5000 entries in 52 dirs`.

| test | step | growth MiB | bound MiB | wall s |
|---|---|---|---|---|
| stress_add_and_checkout_large_files | 1 add both L files and 20 small | 90.6 | < 219.5 | 223.93 |
| stress_add_and_checkout_large_files | 2 checkout | 8.6 | < 219.5 | 1.24 |
| stress_add_and_checkout_large_files | 3 checkin unchanged | 0.0 | < 219.5 | 0.75 |
| stress_checkin_writes_back_large_edits | checkin: flip at L/2, append 1, edit a sibling | 354.6 | recorded | 228.43 |
| stress_many_files | 1 add 5,000 files under a 1024 fd soft limit | 106.5 | recorded | 3.98 |
| stress_many_files | 2 checkout 5,000 files | 7.1 | recorded | 0.08 |
| stress_many_files | 3 merge 5,000 files into a second archive | 112.0 | recorded | 4.08 |
| stress_many_files | 4 rm --glob half the dirs | 78.8 | recorded | 1.43 |
| stress_merge_large_files | merge SRC (3 L) into DST (2 L) | 97.1 | < 219.5 | 186.27 |
| stress_replace_large_file | replace the L file | 355.0 | recorded | 204.28 |
| stress_rm_large_and_shared_blocks | 1 rm the small siblings; the L files are re-encoded | 604.6 | recorded | 207.91 |
| stress_rm_large_and_shared_blocks | 2 rm the lone L file; its block is dropped | 1.7 | < 219.5 | 0.42 |
| stress_watch_archives_a_large_file_written_slowly | watch: 16 chunks of L/16, 250 ms apart, 10 s debounce | 89.4 | < 219.5 | 105.20 |

- History, first sizes. `LOKR_STRESS_MIB=1024`, `stress_add_and_checkout_large_files` only (the run was stopped after it, see Orchestrator decisions): `codec baseline B = 90.4 MiB`, `L = 1024 MiB, B = 90.4 MiB, streaming bound B + L/2 = 602.4 MiB`.

| test | step | growth MiB | bound MiB | wall s |
|---|---|---|---|---|
| stress_add_and_checkout_large_files | 1 add both L files and 20 small | 92.3 | < 602.4 | 826.32 |
| stress_add_and_checkout_large_files | 2 checkout | 8.0 | < 602.4 | 4.63 |
| stress_add_and_checkout_large_files | 3 checkin unchanged | 1.0 | < 602.4 | 3.05 |

- Reading the first-sizes re-encode rows against the parked streaming re-encode (Non-Goals; revisit if growth minus `B` exceeds twice the summed survivors of all decoded blocks): checkin 354.6 - 91.5 = 263 MiB and replace 355.0 - 91.5 = 264 MiB, against survivors of about 256 MiB words plus small files. rm step 1 604.6 - 91.5 = 513 MiB, against survivors of 256 MiB + 1 (incompressible) and 256 MiB (words), about 512 MiB. Each is about 1x the survivors, under the 2x revisit threshold. Streaming re-encode stays parked.
- Add, checkout, merge and watch grew by about `B` at 256 MiB, and add, checkout and checkin by about `B` at 1 GiB: they stream.
- A 64 MiB iteration run before the fix: six tests passed, watch failed (above). After the fix, the watch test alone at 64 MiB grew 90.3 MiB against 123.3 MiB.
- Realistic sizes, iteration run at `LOKR_STRESS_MIB=64`: 7 passed in 546.72 s.
- Realistic sizes, `stress_add_and_checkout_large_files` at the default `L` = 3584 MiB (30 minutes of video), from the `otto stress` run stopped after this test: `codec baseline B = 90.0 MiB (fresh daemon adding 16 MiB incompressible, 4.71 s)`, `L = 3584 MiB, B = 90.0 MiB, streaming bound B + L/2 = 1882.0 MiB`.

| test | step | growth MiB | bound MiB | wall s |
|---|---|---|---|---|
| stress_add_and_checkout_large_files | 1 add the video, document, photos and notes | 93.1 | < 1882.0 | 1240.24 |
| stress_add_and_checkout_large_files | 2 checkout | 6.5 | < 1882.0 | 4.52 |
| stress_add_and_checkout_large_files | 3 checkin unchanged | 1.0 | < 1882.0 | 5.60 |

  The add moved about 3.66 GiB (video 3584 MiB, document 10 MiB, photos about 70 MiB) in 1240 s, about 2.9 MiB/s. Daemon growth stayed at `B`.
- Realistic sizes, tests 2-7 once at `LOKR_STRESS_MIB=256` (the realistic mix otherwise unchanged; `L` is the only knob lowered): `cargo test --release -p lokr --test stress -- --ignored --test-threads=1 --nocapture --skip stress_add_and_checkout_large_files`, `test result: ok. 6 passed; 0 failed`, 18:23.23 total. `codec baseline B = 89.3 MiB`, `L = 256 MiB, streaming bound B + L/2 = 217.3 MiB`. `stress_many_files` printed `5000 entries in 52 dirs`. The watch test printed `longest gap between closes 0.29 s (limit 5 s, debounce 10 s)`.

| test | step | growth MiB | bound MiB | wall s |
|---|---|---|---|---|
| stress_checkin_writes_back_large_edits | checkin: video flipped at L/2 and appended 1, a note edited | 179.4 | recorded | 113.85 |
| stress_many_files | 1 add 5,000 files under a 1024 fd soft limit | 107.8 | recorded | 3.47 |
| stress_many_files | 2 checkout 5,000 files | 7.8 | recorded | 0.08 |
| stress_many_files | 3 merge 5,000 files into a second archive | 110.6 | recorded | 3.46 |
| stress_many_files | 4 rm --glob half the dirs | 80.0 | recorded | 1.18 |
| stress_merge_large_files | merge SRC (video + 2 photos) into DST (2 photos) | 98.1 | < 217.3 | 91.95 |
| stress_replace_large_file | replace the video | 179.6 | recorded | 113.50 |
| stress_rm_large_and_shared_blocks | 1 rm the photos and notes; the video and document are re-encoded | 357.9 | recorded | 93.23 |
| stress_rm_large_and_shared_blocks | 2 rm the clip; its block is dropped | 1.6 | < 217.3 | 0.40 |
| stress_watch_archives_a_large_file_written_slowly | watch: 16 chunks of L/16, each generated as written, 10 s debounce | 90.8 | < 217.3 | 103.45 |

  Re-encode against the parked streaming re-encode's 2x revisit threshold. Checkin and replace grew 90 MiB over `B`, against survivors of about 80 MiB (document, photos, notes). rm step 1 grew 269 MiB over `B`, against survivors of 266 MiB (video and document). Both are about 1x, so streaming re-encode stays parked.

### Tests broken on purpose
Negative controls, realistic sizes (the final code). Each was a temporary change in an rsync copy of the tree, made by a driver script in the session scratchpad, with only the targeted test run (`--exact`). Each failed as the criterion names:
- `fs::read` in `open_file`, `LOKR_STRESS_MIB=64`: `stress_add_and_checkout_large_files` failed at step 1: `the daemon grew 232.1 MiB, over the streaming bound B + L/2 = 138.0 MiB`. `stress_watch_archives_a_large_file_written_slowly` failed: `the daemon grew 154.1 MiB, over the streaming bound B + L/2 = 139.0 MiB`.
- `read_to_end` in extract, `LOKR_STRESS_MIB=256`: at 64 a whole 64 MiB video in memory stays under the 123.5 MiB bound (checkout does not encode, so its baseline is about 8 MiB), so this control needs 256. Step 1 passed (89.9 MiB), and step 2 failed: `2 checkout: the daemon grew 534.3 MiB, over the streaming bound B + L/2 = 219.1 MiB`.
- `read_to_end` in merge staging, `LOKR_STRESS_MIB=64`: `stress_merge_large_files` failed: `the daemon grew 142.4 MiB, over the streaming bound B + L/2 = 123.0 MiB`.
- Watch debounce 100 ms, `LOKR_STRESS_MIB=64`: failed at `the batch started before close 2 of 16`.
- Each failure printed the diagnostics: the step, `mount /media/saidler/4tb: ... MiB free`, `Max open files 524288 524288` (the daemon raised its soft 1024), and `daemon exit status: still running`.

Negative controls, first sizes (history). Same method at the then-default `L` = 256 MiB:
- `fs::read` of the source in `open_file` (`write.rs`): `stress_add_and_checkout_large_files` failed at step 1: `1 add both L files and 20 small: the daemon grew 604.0 MiB, over the streaming bound B + L/2 = 234.9 MiB`. `stress_watch_archives_a_large_file_written_slowly` failed: `the daemon grew 346.9 MiB, over the streaming bound B + L/2 = 236.0 MiB`.
- `read_to_end` into a `Vec` in extract (`extract.rs`, in place of `io::copy`): `stress_add_and_checkout_large_files` passed step 1 (92.4 MiB) and failed at step 2: `2 checkout: the daemon grew 518.6 MiB, over the streaming bound B + L/2 = 218.4 MiB`.
- `read_to_end` in merge staging (`merge.rs`): `stress_merge_large_files` failed: `merge SRC (3 L) into DST (2 L): the daemon grew 519.7 MiB, over the streaming bound B + L/2 = 219.5 MiB`.
- Watch debounce 100 ms (`WATCH_DEBOUNCE_MS`): `stress_watch_archives_a_large_file_written_slowly` failed at the mid-write assertion: `the batch started before close 2 of 16`.
- The BufWriter fix, reverted: the pre-fix runs are the control. `stress_watch_archives_a_large_file_written_slowly` at 64 MiB grew 301.9 MiB and then 294.4 MiB against a bound of about 122 MiB.
- (`B` in the first two controls read 106.9 and 108.0 MiB, against 90.4-91.5 MiB in other runs. Those two ran while the 256 MiB `otto stress` was compressing on another core. Each is still far below the failing growth.)
- After the controls, `git status` in the real tree showed only this phase's changes. The copy lives in the scratchpad and was never in the repo.
- New unit tests, each broken once in the scratch copy by one targeted change. Each failed: patches ignored by `GeneratedReader` (`set_byte_and_push_patch_the_stream`), `stream_difference` dropping the chunk offset (`stream_difference_finds_offsets_past_the_first_chunk`, `tree_difference_streams_files_and_names_the_first_difference`), a second visit not recorded (`a_name_visited_twice_is_a_difference`), never-visited entries not reported missing (`first_difference_names_the_entry_and_offset_both_ways`, `tree_difference_...`), every word separator a space (`compressible_streams_the_words_it_always_picked`), `push` without its patch (`set_byte_and_push_...`), `set_byte` without its bounds check (`set_byte_past_the_end_panics`), the large stress file materialized as `File` (`stress_corpus_has_two_large_files_and_5000_small_ones`), `tree_difference` skipping a symlink (`read_tree_refuses_a_symlink`), the 64 MiB floor lowered to 1 (`stress_mib_defaults_to_256_and_refuses_below_64`), the `kB` unit not checked (`proc_status_lines_parse_in_kib`). `mount_of` picking the shortest mount point did not bite at first, because `/` is also a prefix of `/tmp`. After the test added `/proc/self/status` -> `/proc`, it fails (`left: "/"`, `right: "/proc"`). `a_generated_stream_read_in_odd_pieces_is_the_whole` and `a_generated_entry_equals_a_file_of_its_bytes` were not separately broken. They cross-check the same reader and comparison the breaks above hit.

### Open questions
- Re-encode memory at the realistic default was not measured: tests 2-7 ran at 256 (ruling "its been hours"). The realistic 256 rows above show re-encode growth of about 1x the survivors. At 3584 the rm test's step 1 would hold the 3.5 GiB video in daemon memory (the parked streaming re-encode). Does that need a measurement or a revisit before release?
- The watcher's event channel is still unbounded (`watch.rs`, `mpsc::channel`). The temp-file buffer removed the measured cause. Should a bounded channel, or ignoring events for lokr's own internal names before they are queued, follow as hardening?

## Orchestrator decisions (after Phase 5)

- Phase 5 open question 1 (re-encode memory at 3584 not measured): no measurement before release. Streaming re-encode stays parked under its revisit condition (design doc Non-Goals). The 256 MiB rows show about 1x survivors, under the 2x threshold. README now states the cost: a partial-block checkin, replace or rm holds the block's survivors in daemon memory, so removing a photo beside a 3.5 GiB video costs about 3.5 GiB.
- Phase 5 open question 2 (unbounded watcher channel): not in this build. The 1 MiB `BufWriter` on the temp archive removed the measured cause (538,266 -> 71 events per 64 MiB batch). A bounded channel or filtering lokr's own names before queueing is follow-up hardening.

## Audit round 3

Implementation audit round 3 (review panel run `32d7619d`, branch `lokr` at bf29818). Each code fix has a test that failed before the fix, and each was broken once more after the fix to prove the test bites. `otto ci` green (397 passed, 0 failed); `otto interop` 7/7 (the staging name feeds the temp archive path). No stress run (author ruling: no more long runs; no stress code was touched).

### Findings fixed
- MUST-FIX 1, staging names not one-to-one: `crates/lokr-core/src/names.rs:hidden_sibling`. A name that fit was used verbatim, and a shortened name is `<prefix>~<16 hex>`, so a short name spelled like another name's shortened form shared its staging name (pid 42: `"a"*245` and `"a"*225 + "~5553f05514a6f627"`). Now a name that itself ends in `~` + 16 hex digits (`ends_like_shortened`) takes the hashed form even when it fits. Verbatim outputs never end in `~<16 hex>` before the marker and hashed ones always do, so the two forms are disjoint; within the hashed form only a 64-bit hash collision maps two names together, as before. Every ordinary name that fit is unchanged. Tests: `a_short_name_spelled_like_a_shortened_one_stages_apart_from_it` (the audit pair, pids 1, 42 and `u32::MAX`, delete and temp names) failed with identical paths before the fix; `a_short_name_ending_like_a_shortened_one_is_hashed` pins the new form. Design doc D3 and its Phase 1 test bullet amended.
- 2, checkout deadline counted before the lock wait: `crates/lokr-daemon/src/checkout.rs:create` still checks the duration up front (an out-of-range one fails before any plaintext), and `create_locked` now computes `expires_at` after the archive lock is held. Test: `a_checkout_waiting_for_the_lock_gets_its_full_duration` holds the lock in a thread, starts a 60 s checkout, advances the clock 600 s, releases; before the fix the deadline was 600 s early.
- 3, nested checkout sidecar archived by the outer checkin: `crates/lokr-daemon/src/checkout/tree.rs:walk` skips `names::is_lokr_internal` names, so lock, temp and delete staging files are never written back. Skipping alone would have left the sidecar in the outer dir forever (`remove_if_settled` never settles with a regular file in it; before, the archived sidecar was then unlinked by `unlink_saved` without any lock). So `remove_orphan_lock` unlinks a `.lokr-lock` whose archive is gone, holding that archive's lock while it does; a lock whose archive is still there stays. New helper `names::archive_of_lock`. Tests: `checkin_skips_the_lock_file_of_a_nested_checkout` (real nested checkout, outer checkin) failed with `written: 1` before the fix and with the orphan removal broken fails at settle ("kept changing"); `scan_skips_lokr_helper_files`, `remove_if_settled_removes_an_orphan_lock_but_not_a_live_one`, `archive_of_lock_inverts_lock_path`.
- 4, `password_never_logged` never prompted for rm: `crates/lokr/tests/custody.rs`. `rm.7z` now has its own password (`RM_PASSWORD`), never cached before its `rm`, so `resolve_key`'s probe cannot open it. Asserts the daemon log has `unlock: <rm.7z> unlocked` and no `resolve_key: a cached key opens <rm.7z>`, `lokr status` lists rm.7z, and neither password (UTF-8 or UTF-16) is in any log. Broken by making rm.7z with the cached `PASSWORD` again: fails with "rm.7z was opened by a cached key, so rm never prompted".
- 5, 255-byte e2e daemon inherited fd limits: `crates/lokr/tests/add.rs:add_255_byte_name_deletes_the_source` now starts the daemon with `start_daemon_with_nofile(1024, 524_288)`. Broken by forcing `hidden_sibling` to the verbatim form: the add succeeds but the source is not deleted, and the test fails.
- 6, text: `.otto.yml` stress help says default 3584 (was 256). Design doc Performance and the re-encode Risks row now say the re-encode tests ran at `LOKR_STRESS_MIB=256` and only test 1 (streaming) ran with the 3.5 GiB video. README's `dir/**` sentence states the hidden-segment exception: it keeps `dir/.private` but removes `dir/visible/.private`, because `dir/visible` is selected and takes its subtree.

### Tradeoffs
- Orphan lock removal vs leaving the sidecar: a lock file is otherwise never deleted (`engine::lock`), because an unlink lets a second writer lock a fresh inode. Inside a checkout dir that is being removed the archive is already gone, the unlink happens under that archive's lock, and the pre-fix code unlinked the same file with no lock at all. Residual: a writer that opened the old lock inode before the unlink and waits on it could run alongside a later writer on a fresh inode, for an archive that no longer exists in a checkout being torn down.
- Temp and delete staging files left in a checkout dir are skipped by the scan but not removed: either may belong to a write in flight. A crash leftover of that kind keeps the outer checkout from settling ("kept changing during checkin; it is kept"), where before it was archived as content.

### Audit round 3, deferred
- `preview()` can encode one byte over the 64 KiB cap (the array is the charged sum plus 1): the client reads up to 1 MiB, so the margin is wide.
- The rm-versus-checkout guarantee covers one daemon only (two same-UID daemons with different `XDG_RUNTIME_DIR` keep separate registries): the systemd path runs one daemon; recorded as a limit.
- Stress diagnostics are missing before the free-space preflight (`Stress::new` measures the baseline before the `Drop` guard exists): no stress code changes under the no-long-runs ruling, and the recorded controls did fail when broken.
- Pre-existing `conflict_name` (`collision.rs`) has no length limit, so keep-both of two different 255-byte names gives a 269-byte name checkout cannot create: outside this diff, same class as D3, for a later fix.
