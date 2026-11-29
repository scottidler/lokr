# Implementation notes: lokr ease of use

Design: `docs/plan/2026-11-28-lokr-ease-of-use.md`. One section per phase, append-only.

## Phase 1: Locks move to the runtime dir

### Design decisions
- The lock dir is a type, not a bare path: `lokr_core::engine::LockDir` (`engine/lock.rs`). Every engine writer (`add`, `add_and_then`, `write`, `write_back`, `remove`, `merge`) and `with_archive_lock` take `&LockDir` just before the hooks argument. A newtype means a call cannot swap the archive path and the lock dir, which are both paths. The engine never creates the dir and never reads `XDG_RUNTIME_DIR`; a missing dir is a loud `cannot open lock file` error (`a_missing_lock_dir_is_an_error_and_the_body_does_not_run`).
- The lock name is built in `names::lock_path(lock_dir, archive)`: the 64 hex digits of the SHA-256 of the identity's bytes. `names.rs` stays the one owner of on-disk names. `LEGACY_LOCK_SUFFIX` and `names::is_legacy_lock_sidecar` keep `.lokr-lock` lokr-internal, so add and the watch still refuse an old sidecar.
- `lokr_core::runtime::lock_dir(runtime_dir)` gives `<runtime>/locks`, beside `socket_path` and `daemon_lock_path`.
- The daemon gets its lock dir from `instance::prepare_lock_dir(runtime_dir, uid)`, which runs `prepare_runtime_dir` (0700, owned, not a symlink) and returns the `LockDir`. `run` calls it once at startup. `Daemon::locks`, `Checkouts::locks` and the watch worker call it before each use, as `merge::prepare_staging` and `Checkouts::ensure_root` already do. A lock dir removed while the daemon runs is recreated, so writes don't fail.
- `Checkouts::new` takes the runtime dir (a new second argument) so create and settle can lock. The watch worker uses `nix::unistd::getuid()`: `WatchSpec` carries no uid, and the daemon's own uid is the only right owner.
- D2 lives in a new module, `engine/stamp.rs`: `ArchiveStamp` (dev, ino, size, mtime with nanoseconds), `ensure_unchanged` and `rename_noreplace`. `OpenArchive` records the stamp from `fstat` on its own fd at open (`source.rs` `open_with`). Nothing does a second lookup of the path.
- `write.rs` `publish`: over an existing archive it runs `ensure_unchanged`, then `rename`. For a new archive (`existing` is `None`) it uses `renameat2(RENAME_NOREPLACE)`, and `EEXIST` becomes `ArchiveChanged`. The check runs after the `before_rename` hook, so a test can change the archive at the last moment.
- `confirm_unchanged` (formerly `confirm_unchanged_durable`) runs the stamp check after the fsyncs on both no-write paths: the unchanged add, and an unchanged write-back. Checkout settlement deletes plaintext on the strength of a write-back, so that is a source delete too. `add_and_then`'s `then` (the daemon's source cleanup) never runs when it fails.
- Settlement: `checkout/tree.rs` `remove_legacy_sidecar` replaces `remove_orphan_lock`. It unlinks an empty file whose name ends `.lokr-lock`, with no lock taken (no writer holds one any more). A file with that name that holds bytes is not lokr's, and stays.
- Test lock dirs: fixtures whose test checks the archive dir (`engine/tests.rs`, `engine/remove/tests.rs`) keep a separate `TempDir` as the lock dir. Tests unrelated to locking (`extract`, `protection`, `write_back`, `interop`, daemon `add`/`custody`/`server` fixtures) use their own temp dir. The e2e `Env::locks()` creates `$XDG_RUNTIME_DIR/lokr/locks` 0700, so an archive the engine writes directly takes the same lock the daemon does.
- Each new named test was broken once on purpose and seen to fail, then restored:
  - `a_250_byte_archive_name_publishes` and `add_leaves_only_the_archive_in_its_dir`: `LockDir::lock_path` changed back to `<archive>.lokr-lock`. The first failed with `File name too long` (os error 36), the second with `["box.7z", "box.7z.lokr-lock"]` after add.
  - `publish_refuses_an_archive_replaced_under_it` and `publish_refuses_an_archive_rewritten_in_place`: `ensure_unchanged` removed from `publish`. Both writes returned `Published`.
  - `unchanged_add_keeps_sources_when_the_archive_changed`: the stamp check removed from `confirm_unchanged`. The add returned `Ok` and `then` ran.
  - `new_archive_publish_does_not_replace_one_created_meanwhile`: `rename_noreplace` swapped for `fs::rename`. The write returned `Published` over the other file.
  - `settlement_unlinks_a_legacy_sidecar`: `remove_legacy_sidecar` made to skip existing files. The checkin failed with `kept changing during checkin; it is kept`.

### Deviations
- `ArchiveChanged` on a publish comes back inside `EngineError::NotPublished { cause: ArchiveChanged }`, not bare. Every failure before the rename is `NotPublished` (temp removed, original untouched), and callers match that class. On the no-write paths (unchanged add or write-back) nothing was going to be published, so `ArchiveChanged` comes back bare. Same effect as the spec, correct seam.
- The D2 check also covers the unchanged write-back path, not only the unchanged add the spec names. Checkout settlement unlinks plaintext after it, which is a source delete under D2's "before any source delete".
- The design lists `plan.rs:453-456` and `tests/add.rs:513` among the sidecar-asserting tests. Both still assert the right behavior: a legacy `.lokr-lock` is refused as lokr-internal. They are kept, with the sidecar now made by hand (`tests/add.rs` relied on add creating it), and the plan.rs line gets a comment saying it is a legacy sidecar.
- `checkin_skips_the_lock_file_of_a_nested_checkout` is renamed `settlement_unlinks_a_legacy_sidecar`. It now asserts that a nested checkout leaves no sidecar, then hand-makes `inner.7z.lokr-lock` before the outer checkin, as the design says.
- `remove_if_settled_removes_an_orphan_lock_but_not_a_live_one` (tree.rs) is inverted into `remove_if_settled_removes_an_empty_legacy_sidecar_but_not_one_with_bytes`. The old rule (keep a lock whose archive exists) no longer applies.
- Two daemon server tests that write (`op_without_key_needs_password_then_unlock_resolves_it`, `remove_asks_for_a_password_then_removes_and_lists`) moved from the fake `/nonexistent/lokr-runtime` runtime dir to a temp one that exists (`daemon_in`). The daemon now needs a lock dir under its runtime dir to write.

### Tradeoffs
- `renameat2` through `libc` with one `unsafe` block (`stamp.rs` `rename_noreplace`) vs adding `nix` to lokr-core: libc is already a direct dependency of lokr-core, and the design allows no new crates. The daemon's precedent (`add/delete.rs`) uses nix, which lokr-core does not depend on.
- Lazily preparing the lock dir before each daemon op (one `mkdir` + `lstat` per write) vs preparing it once at startup: a lazy prepare matches the staging and checkouts dirs, survives the dir being removed, and keeps unit fixtures from creating the dir by hand.
- Per-fixture lock dirs in tests vs one process-wide lock dir: a process-wide `TempDir` in a static is never dropped and would leave a dir in `/tmp` every run.

### Open questions
- `README.md` (the `.lokr-lock` bullet, the checkout "writable archive directory" note, the 245-byte `ArchiveNameTooLong` limit) and `plugin/skills/add/SKILL.md` and `plugin/skills/rm/SKILL.md` (the "leave the `.lokr-lock` file" lines) now describe the old lock. The design gives those docs to Phase 8 ("names, ls, get, checkout reuse, locks, install"), so they are not touched here. Confirm Phase 8 should still own them, or fold them into an earlier phase.
- The add rejection text still reads `is a lokr temp, lock or delete staging file`. The "lock" is now only a legacy sidecar. Rewording it is Phase 3's (errors) to decide.

## Phase 2: Entry names and cross-add clashes

### Design decisions
- Names come from the canonical path: `add/plan.rs` `canonical_source` + `base_name`. The argument is `lstat`ed first, so a symlink argument is still refused. It is then canonicalized, and the canonical path must have the same `(dev, ino)` as the `lstat`, or the add fails with the new `Rejection::Moved`. A file becomes its file name. A directory becomes its own name, and each child is `<dir name>/<child>`. `/` has no file name and gets the new `Rejection::NoName`. The planned paths are canonical, and `AddPlan::cwd` is canonicalized too (kept as given if it no longer resolves), so the cwd guard still matches `.` and a `..` spelling of the cwd.
- `Rejection::DotDot` is deleted along with `GivenMismatch` and `AddPath.given`: a canonical path has no `..`. `AddPath` keeps one field (`path`), so the wire shape and its call sites stay as they are.
- The clash rule is an explicit engine parameter: `lokr_core::engine::ClashRule { KeepBoth, Replace }`. It goes to `add` and `add_and_then` right after the items. The daemon picks it from `Request::Add.replace` (`server.rs` `add`). The watch passes `KeepBoth` hard-coded (`watch/worker.rs` `add`), so the watch never replaces. Existing engine-level test and fixture call sites pass `Replace`, which keeps what each of them was written to pin.
- Engine add (`engine/add.rs` `add_locked`): every file input whose name the archive already holds (file or dir) is pre-hashed, as colliding files were before. The candidate set is each taken name plus both keep-both forms, and it is hashed in one `hash_entries`. Placement goes through `collision::place_keep_both`. The requested name is judged against the archive alone; any other name another input of the same batch claims counts as taken. A dedupe at the keep-both name is `Unchanged` with `stored` = the keep-both name.
- `AddedItem` now carries `requested`, `stored`, `action` and `sha256` (the digest at `stored`), plus `kept_both()`. Daemon cleanup (`add.rs` `delete_sources`) checks report order on `requested` and deletes the source against `sha256`, which is the stored entry's digest.
- The keep-both length rule lives in `collision::conflict_name`, the one function merge, checkin and add all use. When `<stem>.lokr-<hex><.ext>` would exceed `NAME_MAX`, the stem is cut at a UTF-8 boundary. An extension too long to leave room is cut from its end as well, and the marker stays whole.
- Output: `AddOutcome::named` (`add.rs` `NamedEntry::of`) holds every item added under its own name, plus every item stored under its keep-both name. `add::listed` caps them by encoded JSON size at `NAME_PREVIEW_BYTES`, now shared with rm, and the name a kept-both entry came from counts toward the cap. `json_len` became `pub(crate)` for this. On the wire this is `OpResult::Added { entries: Vec<AddedEntry { name, kept_both_of }>, more }`. The CLI renders it in `crates/lokr/src/added.rs`, escaping control characters the way rm does.
- Logs: `add::run` writes an info line naming every kept-both entry. The watch worker writes a warn line `<original> already held different bytes in <archive>; kept both, the new one as <kept name>`.
- `lokr add --replace` is a clap bool, mirroring rm's `--glob`.
- Each new named test was broken once on purpose and seen to fail, then restored:
  - `absolute_file_is_stored_by_its_file_name`: `base_name` changed to use the whole canonical path. Stdout listed `media/.../src/sub/x.jpg` instead of `x.jpg`.
  - `directory_keeps_its_own_name`: `child_name` changed to drop the directory prefix. The names came back `["trip", "IMG_0001.jpg", "sub", "x.jpg", ...]`.
  - `same_name_from_two_dirs_in_one_add_is_refused`: `push` changed to accept a second path under a taken name. The `would both be stored as "notes.txt"` assertion failed.
  - `second_add_of_a_different_same_named_file_keeps_both`: the server changed to always pass `ClashRule::Replace`. Stdout was `added 0, replaced 1`.
  - `replace_flag_replaces`: the server changed to always pass `ClashRule::KeepBoth`. Stdout listed `a.lokr-56dca432.txt (kept both: ...)`.
  - `keep_both_name_of_a_255_byte_file_fits_255_bytes`, and the unit tests `conflict_name_cuts_a_long_stem_to_fit_name_max` and `keep_both_name_of_a_255_byte_name_fits_and_extracts`: the cut removed from `conflict_name`. The e2e test failed its `<= NAME_MAX` assertion; both unit tests got 269 bytes against 255.
  - `a_re_downloaded_file_with_new_bytes_is_kept_both` (watch unit test): the worker changed to pass `ClashRule::Replace`. The archive held only the new `statement.pdf`.
  - `a_kept_both_source_is_deleted_against_its_stored_digest` (daemon unit test): cleanup changed to key on `item.stored`. The add failed `add report out of order`.

### Deviations
- A directory arriving on a name the archive holds as a file is refused under `KeepBoth` with the existing `SpecProblem::DirOverFile`, the same error merge raises. The design does not cover this case. A directory has no digest to build a keep-both name from, and replacing the file would drop it silently. `--replace` keeps today's replace.
- The `add` output lists an input that deduped onto its keep-both name (action `Unchanged`, stored under another name) with the kept-both note. Its source is deleted and the name differs from what the user typed, so this is a "renamed" entry under the API rule. Replaced entries (`--replace`) are counted but not listed: the rule names only added and renamed entries.
- rm implicit-parent fixture (`tests/remove.rs` `rm_directory_removes_its_subtree`): the design says to add the parent directory instead. Adding a directory stores explicit dir entries, which defeats the fixture's point (`corpus/small` must be no entry, only a path). The implicit archive is written through `engine::add` with file entries instead, as another 7z tool would write one.
- `add_refuses_an_entry_under_an_archived_file`: under G1, `add box.7z a/b` stores `b`, so the file-under-file clash can no longer be reached from a file argument. The test now adds the directory `a` and asserts the `DirOverFile` message. `FileIsParent` stays covered at engine level.
- `tests/stress.rs` `stress_rm_large_and_shared_blocks` added `stress/clip.bin` as a nested file; it now adds `stress` and expects `unchanged 1`. The design listed only the replace step (`stress.rs:224`), which now re-adds `stress` with `--replace` and expects `added 0, replaced 1, unchanged 2`. Both stress tests compile but were not run: `otto stress` is on demand and runs for hours.
- Tests renamed or inverted, not deleted silently: `add_rejects_dotdot_and_symlink` became `add_rejects_symlinks_and_root`, with a `/` case replacing the `..` one. The plan tests `absolute_argument_is_stored_tar_style_even_under_the_cwd`, `dot_has_no_entry_but_its_files_do` and `rejects_dotdot_symlink_and_relative_paths` became `nested_and_absolute_arguments_are_named_from_the_canonical_path`, `dot_takes_the_directory_s_own_name` and `rejects_symlink_and_relative_paths` (plus `dotdot_resolves_and_is_named_by_where_it_lands`). `given_spelling_must_resolve_to_the_path` is deleted along with `GivenMismatch`. `add_older_file_replaces_entry` became `replace_flag_replaces`. `add_absolute_path_under_cwd_is_stored_tar_style` became `absolute_file_is_stored_by_its_file_name`. In `args.rs`, `absolute_arguments_keep_their_absolute_spelling` became `absolute_and_relative_spellings_of_one_file_send_the_same_path`, and `dotdot_is_kept_for_the_daemon_to_refuse` became `dotdot_travels_for_the_daemon_to_resolve`.
- `lifecycle.rs` step 4 re-adds `corpus` with `--replace`, as the design says. Its output is now `added 0, replaced 2, unchanged 3`: the three directories are unchanged. Steps 1 and 5 assert the counts line plus the full listed name set, not the old single line.

### Tradeoffs
- An explicit `ClashRule` argument at every engine call vs a default on `add`: a hidden default would let a caller replace without saying so. The parameter makes every write state its rule.
- An inode check after `canonicalize` vs canonicalizing only the parent and joining the file name: the parent-only form needs special cases for a trailing `..` or `.`. The inode check also catches the argument being swapped between the symlink check and the resolve.
- Pre-hashing only inputs whose name is taken vs hashing every source to know its keep-both name up front: a new name needs no hash, so a large new file is still read once. That keeps today's cost.
- Treating names claimed by other inputs of the batch as taken vs tracking their digests: a batch never dedupes onto itself, the case is rare, and the full-hash fallback still places the file.

### Open questions
- `README.md` and `plugin/skills/add/SKILL.md` still describe tar-style names and have no `--replace` or name lines. Phase 8 owns them, per the design.
- The new rejection texts (`has no name to store it under`, `changed while it was being resolved`) and the reused `DirOverFile` text are Phase 3's to reword, if Phase 3 wants to.
- Confirm the two rulings above: a directory onto a file is refused unless `--replace` is given, and `--replace`'s replaced entries are counted but not listed.

## Phase 3: Errors and output

### Design decisions
- Both bins: `main() -> ExitCode` calls `run() -> Result<()>`. An error goes to the log as `{err:?}` (the full eyre report) and to stderr as `Error: {err:#}`, exit 1 (`bin/lokr.rs`, `bin/lokr-daemon.rs`). Returning the report from `main` is what printed the `Location:` block. A clap usage error still exits through clap.
- The no-daemon text is `client::no_daemon(socket)`: `no lokr daemon at <socket>; run systemctl --user start lokr-daemon`. The `NO_DAEMON` const is gone, since the message now carries the socket. Phase 7 adds `lokr daemon install` here.
- No tty: `password.rs` `read_error` maps ENXIO (what `/dev/tty` gives a process with no controlling terminal) to `no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin`. Any other read failure keeps `cannot read the password` and its cause. Both prompts (password and confirm) use it.
- Did-you-mean: `remove.rs` `NoMatch` gained `suggestion`, and its `Display` (no longer a `thiserror` derive) appends `; did you mean <name>?`. `suggest` offers a path with the same file name first (searching every entry name and implicit directory, in sorted order), then the closest by `strsim::normalized_levenshtein` at 0.6 or more. Only a literal operand is suggested for; a glob gets none. `strsim` is a direct dependency of lokr-daemon, already in `Cargo.lock` through clap.
- Local time: `lokr::time::local(rfc3339)` (`crates/lokr/src/time.rs`) parses the daemon's UTC stamp and formats it with `localtime_r` and `strftime` as `2026-11-28 17:07 PST`. `libc` and `humantime` are direct dependencies of lokr (humantime moved from dev-dependencies). It is used for the checkout expiry line and for `status` checkouts. A stamp that does not parse is shown as received and logged at warn, because the checkout already exists when it is printed.
- Paths: `bin/lokr.rs` `identity()` runs every archive argument through `archive_identity`, so the path the CLI sends and shows is canonical with no `..`. The daemon already did this for the paths in its replies.
- Wording carried from Phases 1-2: `LokrInternal` now says `is a lokr temp file, a legacy .lokr-lock sidecar or a delete staging file; lokr owns it, so it is not added`. `NoName` adds `; add a file or directory inside it instead`. `Moved` adds `; make sure nothing is moving or replacing it, then run the add again`.
- `DirOverFile` split in two. `add` without `--replace` raises the new `SpecProblem::DirOverFileNeedsReplace`: `... would land on a file of the same name; add with --replace to replace the file`. Merge keeps `DirOverFile`, now ending `; remove or rename one of them first`, since merge has no `--replace`.
- `Env::lokr_env` in the e2e harness runs `lokr` with extra variables (the pinned `TZ`).
- CLAUDE.md "Gotchas": the no-tty line now quotes the new message.
- Each new named test was broken once on purpose and seen to fail, then restored:
  - `no_error_prints_a_location_line`: stderr changed to `Error: {err:?}`. It failed on the `Location:` line.
  - `no_tty_password_names_unlock_and_password_stdin` and unit `no_terminal_names_unlock_and_password_stdin`: the ENXIO match made unreachable. Both failed.
  - `no_match_suggests_the_entry_with_that_file_name`: `suggest` made to return `None`. It failed.
  - `checkout_prints_local_time_and_a_clean_path`: the expiry printed raw (failed on the shape check), then `identity()` made `std::path::absolute` (failed on the `..` check).

### Deviations
- `checkout_prints_local_time_and_a_clean_path` pins `TZ=PST8`, not `America/Los_Angeles`. The design's zone is `PDT` for half the year, so `PST` would only hold in winter; `PST8` is a POSIX zone with no DST rules. The `America/Los_Angeles` conversion, both `PST` and `PDT`, is pinned in the unit test `local_applies_the_tz_zone`.
- `password_never_logged` (`tests/custody.rs`) used an unlock of a missing directory to get the daemon to log a refused unlock. The CLI now fails on that path before sending, so the case changed to a wrong-password unlock of `rm.7z`. Same intent: a refused unlock that carried a password leaves a warn line with no password in it.
- Beyond `skeleton.rs`, `custody.rs` also asserted the old `NO_DAEMON` string, and both now assert the socket-bearing text.

### Tradeoffs
- `Display` written by hand on `NoMatch` vs a second error type for the suggested form: one type keeps `select`'s signature and the daemon's error path unchanged.
- A new `DirOverFileNeedsReplace` variant vs the engine saying `--replace` for every caller: merge cannot honor `--replace`, so one shared text would name a flag that does nothing there.
- Falling back to the raw stamp on a time that does not parse vs failing the command: the checkout has already been created, and a failed command would hide its id.

### Open questions
- `README.md` (the `lokr-daemon is not running: ...` line) and `plugin/skills/status/SKILL.md` (the `cannot read the password` and `lokr-daemon is not running` lines) quote the old messages. They are Phase 8's per the design, so they are untouched. Confirm.
- `lokr status` now shows checkout expiry in local time too (the design's Time rule says CLI-rendered times are local; Phase 6 owns the rest of `status`). Confirm that belongs here.

## Phase 4: `lokr ls`

### Design decisions
- Wire: `Request::List { archive }`, `OpResult::Listed { entries: Vec<ListedEntry>, more }`, `ListedEntry { name, kind: ListedKind (file | dir), size }` (`lokr-ipc`). An empty file is `kind: file`, `size: 0`; a directory is `kind: dir`. `Request::List` has a Debug arm and a `request_subject` arm (`ls <archive>`), so a refused ls leaves a warn line.
- Server arm `list` (`lokr-daemon/src/server.rs`) takes the shape of `remove()` up to the key: identity, destination check, `is_file` (a missing archive is `no archive at ...`, never a create prompt), key resolution with `NeedPassword`. It then calls `engine::open_accepted(..).entries()`. No archive lock and no block decode: the header is read through one open fd, so a concurrent publish (a rename) cannot change what this read sees.
- Reply cap (`remove::list_preview`): sorted by name, and each entry costs its own encoded JSON plus a separator, against the existing 64 KiB `NAME_PREVIEW_BYTES`. Counting the whole entry (not the name alone) is what keeps the reply line far under the client's 1 MiB read limit however short the names are; a names-only count would let 32k one-byte names through at about 1.6 MB.
- Format rule in `lokr/src/output.rs`: `Format` (`ValueEnum`, `ignore_case`), `resolve_format` (explicit, else yaml on a tty, json when piped), `render`, `human_bytes` (the second-brain function, 1024 steps, `1.50 KB`). YAML sizes are humanized, JSON sizes are bytes. A directory has no `size` key. `more` appears only when the list was cut. The empty archive prints `entries: []` (serde_yaml), `{"entries":[]}` as JSON.
- `status` gained `--format` only. It prints `StatusView` (the report with each checkout expiry in local time, keys kebab-case: `unsaved-edits`). Watchers keep `active: bool`; Phase 6 owns state and pending.
- `password_never_logged` (`tests/custody.rs`) now also runs `ls` against an archive with no key (prompt, key cached, entries listed), and an `ls` whose prompted password opens nothing (refused, warn line), then greps every log for the ls password in UTF-8 and UTF-16 and checks `request: List` and the `list:` info line are present.
- Existing tests that parsed the old `status` text (`checkout.rs`, `custody.rs`, `remove.rs`, `watch.rs`) now assert on the piped JSON (`"checkouts":[]`, `"unsaved-edits":true`, a watcher object with `"active":false`). `skeleton.rs` `--help` check lists `ls`.
- Each new named test was broken once on purpose and seen to fail, then restored:
  - `ls_lists_names_sizes_and_dirs_without_writing_a_file`: `list` made to write a stray file into the runtime dir. It failed on the directory snapshot.
  - `ls_of_5000_entries_stays_under_the_reply_cap_and_reports_more`: cap raised to `usize::MAX`. It failed on the reply size.
  - `ls_of_an_empty_archive_prints_an_empty_list_and_a_missing_one_fails` and unit `empty_listing_prints_an_empty_entries_list`: `entries` skipped when empty. Both failed.
  - `list_preview_sorts_and_reports_kind_and_size`: sort removed. It failed.
  - `list_preview_stops_at_the_cap_and_counts_the_rest`: cap check loosened. It failed.
  - `human_bytes_steps_by_1024`: step changed to 1000. It failed.
  - `list_round_trips_and_its_wire_shape_is_tagged`: Debug arm renamed. It failed.
  - `password_never_logged` (the ls part): the `list:` info line renamed. It failed on the missing line.

### Deviations
- The success criterion names two tests; `tests/ls.rs` also holds `ls_of_an_empty_archive_prints_an_empty_list_and_a_missing_one_fails`, for the design's `entries: []` rule.
- `serde`, `serde_json` and `serde_yaml` (all already workspace dependencies) became direct dependencies of `lokr`; no new crate in `Cargo.lock` beyond lokr's own dependency list.

### Tradeoffs
- `StatusView` in the CLI vs serializing `StatusReport` directly: the wire report carries the raw UTC stamp and snake-case keys; the CLI owns local time and the kebab-case key rule, and Phase 6 changes this view anyway.
- `ls` through `open_accepted` vs plain `open`: refuses an archive outside lokr's policy, as every other verb on an archive does, instead of listing something lokr would not write to.
- Counting whole-entry JSON against the 64 KiB cap vs names only: see the reply-cap decision; the cap is on what actually travels.

### Open questions
- `status` JSON expiry is local time (`2026-11-28 17:07 PST`), per the design's Time rule, not RFC 3339. A script consuming `status --format json` would want the raw stamp; confirm local time is right for both formats.
- `README.md` and `plugin/skills/*` do not mention `ls` or the `status` format change. Phase 8 owns them.

## Phase 5: `lokr get`

### Design decisions
- Shared selection: `remove.rs`'s operand code (`Operands`, `OperandError`, `NoMatch`, `suggest`, the glob matcher, `selectable_paths`, `subtree`) moved verbatim to `lokr-daemon/src/select.rs`, with its tests in `select/tests.rs`. `remove.rs` keeps the reply previews (`NAME_PREVIEW_BYTES`, `preview`, `list_preview`, `json_len`). `get` parses its operands with `Operands::parse(names, false)`: literal names only, rm's normalization and subtree rule, and the same did-you-mean on no match.
- Engine: `lokr_core::engine::get(archive, key, out, select, hooks) -> GetReport` (`engine/get.rs`), shaped like `engine::remove`: the selector runs on the inventory and its error comes back as the caller's `E`. It opens with `open_accepted` (no archive lock; one open fd, as checkout's extract reads), refuses a duplicate or invalid name anywhere in the inventory, then an empty selection (`SpecProblem::NothingSelected`) or a name not in the archive (new `SpecProblem::NotInArchive`).
- Target check (`get.rs` `check_targets`), before the first write: for each selected name, every parent under `out` is `lstat`ed; a non-directory (a symlink included) is the new `EngineError::TargetBlocked`, a missing parent ends the walk. A target with anything at its path (a dangling symlink included) is the new `EngineError::TargetExists`.
- Anchored writes (`engine/get/anchor.rs`): the output dir is opened `O_DIRECTORY|O_NOFOLLOW`; each parent is `mkdirat` 0700 (an existing one is reused) then `openat(O_DIRECTORY|O_NOFOLLOW)`; each file is `openat(O_CREAT|O_EXCL|O_NOFOLLOW)` 0600. An `EEXIST` at write time is `TargetExists`, never an overwrite. libc only (lokr-core has no nix), with one `SAFETY` comment per call.
- Write order: selected dir entries (sorted, so a parent entry precedes its children, created empty 0700), then empty files (no decode), then one decode per block holding a selected file. The callback skips unselected entries, and the decoder drains them. `GetReport` carries `written`, `files`, `dirs`, `blocks_decoded` and `blocks`.
- A failure after the first write removes what this `get` created, last first, by re-walking from the anchor without following symlinks (`remove_made`). Otherwise a retry would be refused by its own partial output under the never-overwrite rule. A file someone else put into a dir `get` made keeps that dir.
- Watch rule in the daemon (`lokr-daemon/src/get.rs` `check_unwatched`), run inside the selector so it sees the selected names: a target whose parent directory equals a running watcher's folder is `IntoWatchedFolder`, naming the target, the folder and its archive. Only the parent is compared, because a watcher watches only its folder's own entries.
- Server arm `get` (`server.rs`): identity, `check_archive_destination` (as `ls`), operands, output dir absolute and a directory, archive exists. Then the key (`NeedPassword` as everywhere). Then `engine::get`. Info line `get: <archive>: wrote F files and D dirs into <dir> (K of B blocks decoded)`. Reply `OpResult::Got { dir, written, names, more }`, with names capped by `preview` at `NAME_PREVIEW_BYTES`.
- Wire: `Request::Get { archive, names, dir }`, with a Debug arm and a `request_subject` arm (`get <archive>`).
- CLI: `lokr get [-o|--output DIR] <ARCHIVE> <NAME>...`. `cmd_get` canonicalizes `-o` (or the cwd) and refuses a non-directory before sending. stdout is `<archive>: wrote N into <dir>`, then one indented line per name and `... and M more`, escaped as rm escapes (`crates/lokr/src/got.rs`).
- `password_never_logged` (`tests/custody.rs`) now runs a `get` of an archive with no key: it prompts, caches the key and writes the entry. It then runs a `get` whose prompted password opens nothing, and greps every log for the get password in UTF-8 and UTF-16. It checks that `request: Get` and the `get:` info line are present, and that the refused get's password left a warn line.
- `skeleton.rs` lists `get` in `--help` and in the no-daemon list.
- Each new named test was broken once on purpose and seen to fail, then restored. The mutations ran one at a time, each restored file touched so cargo rebuilt it:
  - `get_one_entry_decodes_only_its_block` (e2e and unit) and `an_empty_file_or_a_directory_decodes_no_block`: decode every block of the archive. All three failed.
  - `get_refuses_an_existing_target_and_writes_nothing`, `an_existing_target_is_refused_before_anything_is_written` and `a_file_or_a_symlink_in_a_parent_s_way_is_refused`: `check_targets` returns `Ok` at once. The first unit test at first still passed: `O_EXCL` refused `b.txt` and the cleanup removed `a.txt`, so the tree came back identical. Both the unit and the e2e test now also assert the output dir's mtime is unchanged, and all three fail.
  - `get_into_a_watched_dir_is_refused`, `a_target_in_a_watched_output_dir_is_refused` and `a_target_whose_parent_is_a_watched_subdir_of_the_output_dir_is_refused`: `check_unwatched` checks nothing (all failed). It was then made to compare the output dir instead of the target's parent; the subdir cases failed.
  - `targets_beside_or_below_a_watched_folder_are_allowed`: the rule widened to the watched folder's whole subtree. It failed.
  - `get_writes_mode_0600` and `get_writes_only_the_selected_entries_with_private_modes`: `FILE_MODE` 0644. Both failed.
  - `get_error_prints_no_location_line`: stderr printed `{err:?}`. It failed on `Location:`.
  - `a_symlink_swapped_in_after_the_check_redirects_nothing`: `O_NOFOLLOW` dropped from the directory walk. The write landed behind the symlink.
  - `a_failed_write_removes_what_the_get_created` and `a_target_taken_after_the_check_is_never_overwritten_and_the_get_is_undone`: cleanup made a no-op. Both failed.
  - `selector_refusal_empty_selection_and_unknown_names_write_nothing`: an unknown name skipped instead of refused. It failed.
  - `an_existing_parent_directory_is_written_into`: an existing parent directory treated as in the way. It failed.
  - `get_with_a_wrong_password_is_typed`: the open error mapped to `NoArchive`. It failed.
  - `password_never_logged` (the get part): the `get:` info line renamed. It failed.
  - `get_round_trips_and_its_wire_shape_is_tagged`: Debug arm renamed. It failed.
  - `names_the_dir_and_every_written_entry` and `counts_the_names_not_listed_and_escapes_control_characters`: names dropped, then the `more` line dropped. Each failed.

### Deviations
- The design says writes are anchored to the output dir fd "as extract does". `extract` writes through joined paths, with `O_NOFOLLOW` on the last component only. `get` anchors every component to the dir fd (`anchor.rs`), and `extract` is unchanged: checkout writes into a fresh dir under the 0700 runtime dir, so nothing else can race it.
- The design gives `-o <DIR>` only; the long form is `--output`.
- The design does not specify `get`'s stdout. It mirrors rm's: a header line naming the archive, the count and the canonical output dir, then the names.
- Cleanup after a failed write is not in the design. Without it, a partial `get` would block its own retry under the never-overwrite rule.
- The watch rule uses running watchers (`Watchers::specs`). An inactive watcher watches nothing, so a target in its configured folder is allowed.
- The watch rule applies to every target, a selected directory entry included, as the design's wording reads. A watcher would not archive a directory, so this refuses slightly more than needed.
- `SpecProblem::NothingSelected` now reads `no entry is selected` (was `... for removal`), since rm and get share it. No test asserted the old text.
- The e2e decode test reads the daemon's `get:` info line for `1 of 3 blocks decoded`. That counter is the engine's `BlockDecodes`, which every decode goes through. The engine unit test asserts the same through `GetReport.blocks_decoded`.
- `password_never_logged`: a refused `get` fails at the CLI's unlock (the prompted password opens nothing), so its warn line is `unlock <archive> failed: wrong password`, not `get ... failed`. The test asserts that line appears twice for `other.7z`, once from the refused ls and once from the refused get.
- Tests beyond the five named e2e tests: 11 engine unit tests (`engine/get/tests.rs`), 3 daemon unit tests (`get.rs`), 1 IPC test, 2 renderer tests.

### Tradeoffs
- Engine-side target check with the watch rule in the daemon's selector vs one daemon-side check: the filesystem rule belongs with the anchored writes it guards. The watch config exists only in the daemon, and the selector is the one point that has both the selection and the daemon state before anything is written.
- `lstat` on lexical paths for the check vs walking it through fds: the output dir is canonical and a symlinked parent is refused, so at check time the lexical path is the anchored one. The fd walk at write time covers a race after the check.
- Cleanup by re-walking from the anchor vs holding one fd per created file: holding fds would run into the open-file limit on a large selection; the re-walk does not follow symlinks.
- `Operands` moved to its own `select` module vs kept in `remove.rs` and imported by `get`: the design asks for a shared module, and the doc header now says it serves both verbs.

### Open questions
- An output dir under lokr's runtime dir (a checkout dir, say) is not refused. The design is silent on it. A file `get` puts into a live checkout would be written back at checkin as a new entry. Should `get` refuse `-o` under the runtime dir, as writes refuse an archive there?
- Confirm `--output` as the long form of `-o`.
- `README.md` and `plugin/skills/*` do not mention `get`. Phase 8 owns them.

## Phase 6: Checkout reuse, checkin by archive, watch state

### Design decisions
- Reuse lives in `Checkouts::checkout` (`lokr-daemon/src/checkout.rs`), which replaces `Checkouts::create`. It follows the one lock order: `reusable` finds a candidate with no lock held (the live checkout of the archive that expires last), then takes its op lock, then the archive lock, then `extend_if_reusable` re-checks it and extends. If the candidate stopped being live, `create_locked` makes a new checkout while the archive lock is still held. With no candidate, the archive lock is taken and `reuse_unheld_or_create` searches again under it. A checkout another request registered meanwhile is reused only when its op lock is free at once (`try_lock`). Waiting on that op lock under the archive lock would invert settlement's order and can deadlock against a checkin of the new checkout.
- Live for reuse is `is_reusable`: not expired, not waiting for a key, no expiry in flight, no failed expiry waiting for its retry. A settle in progress is kept out by the op lock, and the re-check runs once that lock is held.
- `extend_if_reusable` holds the state lock across the check, the manifest save and the in-memory update, so the scheduler's `take_due` cannot take the checkout as due between the check and the extension. The expiry becomes `max(current, deadline(now, for))`, with `now` read under the locks (as create counts from when the lock is held). The manifest is saved only when the expiry moves.
- Checkin: `Request::Checkin { id_or_archive }`. The CLI (`cmd_checkin`) sends an argument that names an existing file as its `archive_identity`, so a relative or `..` spelling works, and sends anything else as typed. The daemon (`server.rs` `checkin_target`) treats an absolute path naming an existing file as an archive and anything else as an id, which then goes through the old malformed or unknown id checks. An archive with no checkout fails with `<archive> has no checkout; run lokr checkout <archive> to make one`. Two or more fail with `<archive> has N checkouts (<ids>); check one in by id`.
- Checkin by archive counts every tracked checkout of the archive (`Checkouts::live_of`, the set rm's live-checkout check uses), not only the reusable ones. An expired checkout waiting for a key still holds the user's edits, and `checkin` is how it gets the password. Counting only reusable checkouts would make `lokr checkin <archive>` say "no checkout" while one sits there waiting.
- Watch state: the wire type is `lokr_ipc::WatchState` (`Watching { pending }`, `WaitingForKey { pending }`, `KeyError { pending, message }`, `Inactive { reason }`), tagged `state` and flattened into `WatcherInfo`. `Watchers` keeps one `Entry { path, archive, state: Arc<Mutex<WatchState>> }` per configured watcher. A running watcher's worker owns the writes; an inactive one's state is fixed at start with the error as its reason. `Watchers::status` reads the slots, never a startup snapshot.
- The worker (`watch/worker.rs`) writes its state in `publish` after the startup scan and after every loop turn. `current_state`: a key error from the last resolution wins; otherwise `KeyStore::has_key` (new, reads no key material) picks watching or waiting for key; `pending` is `Pending::len()`, every candidate not yet archived (the held batch included). `key_error` is set when `resolve_key` errors, and cleared by a resolution that gets a key or finds none, and by an unlock's flush. The per-turn check reads the cache only. It never probes, so a KDF never runs on a tick.
- CLI (`bin/lokr.rs` `WatcherView::of`): `state` is `watching`, `waiting for key`, `key error` or `inactive`. `pending` is always present, 0 for an inactive watcher. `fix` is `lokr unlock <archive>` for waiting, the message for a key error, the reason for inactive, and absent for watching. `active: bool` is gone.
- Each new named test was broken once on purpose and seen to fail, then restored. Each mutation was its own edit of the source, and cargo recompiled the edited crate each time (`Compiling lokr-daemon` or `Compiling lokr` was in the output) before the test ran:
  - `second_checkout_returns_the_same_dir`, `for_overrides_the_default_and_a_reuse_extends_to_the_later_deadline` and unit `a_second_checkout_reuses_the_live_one_and_extends_to_the_later_deadline`: `reusable` made to find nothing. All three failed.
  - `for_overrides_...` and `a_second_checkout_reuses_...`: the extension made to set `now + for` even when that is earlier (no max). Both failed on the shorter `--for`.
  - `an_expired_or_key_waiting_checkout_is_not_reused`: `is_reusable` made to ignore the expiry. It failed. Dropping only the `waiting` clause left it passing, because the scheduler parks only expired checkouts. `a_key_waiting_checkout_is_never_reusable` was added to pin `is_reusable` directly, and it fails under that mutation.
  - `a_checkout_waits_behind_a_settle_and_does_not_reuse_what_it_removed`: the op lock in `checkout` removed. It failed: the checkout did not wait.
  - `a_candidate_that_expires_while_the_checkout_waits_is_not_extended` (added after the first version of the mutation run): the re-check in `extend_if_reusable` disabled. It failed. Without this test the re-check had no test: a checked-in candidate is already caught by the missing map entry.
  - `checkin_by_archive_path` and `checkin_by_archive_with_no_checkout_is_a_named_error`: `checkin_target` made to treat everything as an id. Both failed. Then, separately, the CLI made to send the argument as typed. Both failed.
  - `status_shows_waiting_for_key_with_pending_count`: `current_state` made to report `Watching` without a cached key. It failed. Then `pending` hard-coded to 0. It failed.
  - Unit `published_state_names_a_missing_key_and_counts_pending`: the same `Watching` mutation. It failed, along with `a_failed_key_resolution_is_a_key_error_until_a_flush`, `every_configured_archive_is_excluded` and `start_keeps_the_others_when_one_path_is_missing`.
  - `a_failed_key_resolution_is_a_key_error_until_a_flush`: `key_error` not set on a resolution error. It failed. Then the flush made to keep the key error. It failed.
  - `watcher_view_names_the_state_pending_and_fix` (CLI unit test): `waiting for key` spelled `waiting-for-key`. It failed.
  - `missing_watch_path_is_inactive_and_the_others_run`: the inactive reason dropped. It failed on the `fix` value.
  - `has_key_is_true_only_for_a_cached_archive` and `watcher_state_is_flattened_and_tagged` were not mutated. Each asserts one literal value of the code under test.

### Deviations
- `Checkouts::create` is renamed `Checkouts::checkout`. The design says `create` reuses, but a function named create that returns an existing checkout says one thing and does another. Same effect, a name that tells the truth. Callers and tests are updated.
- With no candidate before the locks, the search runs again under the archive lock and reuses a checkout registered meanwhile only when its op lock is free at once (`try_lock`). The design's flow covers only the candidate-found path. Without this, two concurrent first checkouts would both create, which breaks one checkout per archive. A blocking op lock there would invert the lock order.
- `checkin` by archive counts every tracked checkout, not only live-for-reuse ones (see Design decisions). The design says "live checkout" without saying which definition applies.
- The design's flow says the reuse check runs under the archive lock. The extension also holds the checkouts state lock across the check, the manifest save and the update, so the scheduler cannot take the checkout between them. The design did not specify this.
- `pending` is present for an inactive watcher as 0, so every watcher carries the same keys. A watcher that is not running has no candidates.
- `waiting for key` is shown for a running watcher with no cached key even when nothing is pending, with the unlock fix. The design defines the state by the key alone ("no key cached for the archive"), not by pending files.
- The old test `for_overrides_the_configured_default` is renamed `for_overrides_the_default_and_a_reuse_extends_to_the_later_deadline` and inverted. The second, shorter checkout now returns the same dir. A third checkout, with the default, extends it to 2h, and a fourth, shorter one does not shorten it. `live_of_lists_only_that_archives_checkouts` now asserts one id per archive. `recover_picks_up_manifests_and_clears_half_states` makes its second checkout of a copy of the archive, since a second checkout of the same archive is now the same checkout.
- The success criteria name four tests. Beyond them: 5 checkout unit tests, 2 watch unit tests, 1 keystore test, 1 IPC test, 1 CLI unit test. `missing_watch_path_is_inactive_and_the_others_run` now parses the status JSON instead of string-matching it.

### Tradeoffs
- The worker reading the key cache on every loop turn vs probing (`resolve_key`): a probe runs the KDF of every cached password. A watch whose archive opens with another archive's cached key shows `waiting for key` until its first batch is ready. That batch's resolution probes, caches the key, and the state turns `watching`.
- The wire carries the state as a tagged enum (`waiting-for-key`), and the CLI renders it as words (`waiting for key`). The CLI owns how things are shown, as it does for local time, and the wire keeps its kebab-case tag rule.
- Publishing the state after every loop turn vs only on change: it is one mutex write per turn. Tracking changes would add state and buy nothing.
- No e2e test for the "several checkouts" checkin error. Two tracked checkouts of one archive need an expired checkout parked for a key beside a new one. That path's logic is three lines in `checkin_target`, and its "no checkout" sibling is tested e2e.

### Open questions
- Checkin by archive counts a checkout parked for a key (the edits are still there and checkin is how it gets the password). Confirm this reading of "live" for checkin, as against the stricter reuse definition.
- `lokr checkout` prints the same lines for a reused checkout as for a new one. Should it say it is reusing one, for example `checkout <id> of <archive> (reused) expires ...`? The design does not ask for it.
- `README.md` and `plugin/skills/*` still describe one checkout per call, checkin by id only, and `(active)` watchers. Phase 8 owns them.

## Phase 7: Daemon install

### Design decisions
- `crates/lokr/src/service.rs` (library half of `lokr`, so the integration tests reach it): `render_unit` is pure; `install`, `uninstall` and `unit_status` take the unit dir and a `&dyn UserManager`; the bin's `cmd_daemon` is the thin shell. The trait has two methods, `systemctl(args)` and `unit_state(unit)`, because `status` needs the `is-active` stdout and `is-active` exits non-zero for every state but `active`.
- `ExecStart` is the `lokr-daemon` beside `current_exe`. `install` refuses when either the `lokr` path or the sibling daemon path has a `target` component, and fails with a named error when no sibling exists. Both checks run before anything is written or any `systemctl` call.
- The unit file is written by temp file + rename in the unit dir (mode 0644), so a hand-copied unit or a symlinked one is replaced, not written through; re-running is idempotent.
- `uninstall` with no unit file prints `lokr-daemon is not installed` and exits 0, touching no `systemctl`. With a unit: `disable`, `stop`, remove the file, `daemon-reload`.
- `SystemctlUser::run` checks stderr for systemd's `Failed to connect to` prefix and returns the typed `BusUnreachable` (message: `the systemd user bus is unreachable (...); run this from a login session with a systemd user manager`). It applies to `install`, `uninstall` and `status` alike.
- `status` prints `unit: <state>` and `socket: answering|not answering (<socket>)`; the socket probe is `SocketTransport::ensure_running`.
- `tests/unit_file.rs` keeps its INI parser and the shape asserts (Type, Restart, WantedBy, TimeoutStopSec, no Environment line), now over the unit `install` wrote into a temp dir instead of `systemd/lokr-daemon.service`, which is deleted. Two CLI tests drive the real `lokr` binary: one proves a `target/` build is refused with an empty `PATH` (any `systemctl` call would fail it), one puts a fake `systemctl` first on `PATH` that prints the bus failure.
- No-daemon message is now `no lokr daemon at <socket>; run lokr daemon install, or systemctl --user start lokr-daemon` (`client.rs::no_daemon`); the asserting tests in `client.rs`, `errors.rs`, `custody.rs`, `skeleton.rs` are updated.
- `otto install` follows second-brain's `install`: `cargo build --release --locked`, then if `lokr-daemon.service` is active an `EXIT` trap that starts it is set before the stop, stop, `install -m 0755` both binaries, then `keys dropped: run lokr unlock <archive>` (printed only when a daemon was restarted). Not run: it would restart the live daemon. Read only.
- Each new named test was broken once on purpose and seen to fail (clean `Compiling lokr` each time), then restored byte for byte:
  - `rendered_unit_execs_the_sibling_daemon` (and `install_overwrites_a_hand_copied_unit`): `ExecStart` hard-coded to `%h/.cargo/bin/lokr-daemon`. Both failed.
  - `install_refuses_a_binary_under_target` (and `cli_install_from_a_build_dir_is_refused_and_writes_nothing`): `refuse_build_dir` disabled. Both failed.
  - `cli_status_with_an_unreachable_bus_is_a_named_error`: the bus prefix changed. It failed.
  - `install_overwrites_a_hand_copied_unit`: rename replaced by copy (leaves the temp file). It failed.
  - The unit tests in `service.rs`, `install_with_no_sibling_daemon_is_a_named_error` and `uninstall_disables_stops_and_removes` were not mutated.

### Deviations
- `UserManager` has an extra `unit_state` method beyond the `slack-cli` precedent's single `systemctl` method, for `status` (see Design decisions). Same effect, the seam `status` needs.
- `uninstall` is a no-op success when no unit file exists. The design says only "disables, stops and removes it"; a missing unit makes `disable` fail, which would turn a repeat uninstall into an error.
- The README "If the daemon is not running" sentence sits in the Install section and still carried the pre-Phase-3 text, so it was updated with the install steps. The rest of README, `plugin/README.md` (`systemctl --user enable --now lokr-daemon`) and `plugin/skills/status/SKILL.md` (old not-running text) are left for Phase 8.

### Tradeoffs
- `install` does not restart an already-running daemon whose unit changed: `enable --now` is the design's command and a restart drops every cached key. `otto install` is the path that restarts.
- `status` reads the unit state with `is-active` (one word) rather than `show` properties: that is all the design asks for.

### Open questions
- None.

## Phase 8: Journey suite and docs

### Design decisions
- `crates/lokr/tests/journeys.rs` holds the five journeys as five tests, `journey_1_...` to `journey_5_...`, in the plan's order. Each drives only the `lokr` binary (plus plain filesystem calls a user would make: write a file, rename a `.part`, edit in the checkout dir) against a real daemon owned by the `Daemon` drop guard. Fixtures are small (2 B to 256 KiB). `otto test` already runs every `lokr` test target with `--test-threads=1`, so the new target needed no `.otto.yml` change.
- What each journey asserts, beyond the steps the plan lists:
  - 1: the folder lives outside the cwd (`<root>/pictures/trip`, cwd `<root>/work`); `ls` shows exactly `trip`, `trip/IMG_0001.jpg`, `trip/sub`, `trip/sub/IMG_0002.jpg`; the later photo's add output ends with `  IMG_0100.jpg`; `get -o` writes only that file, byte-identical, mode 0600; after `rm` the listing is back to the folder alone.
  - 2: the second checkout prints the same dir and the edit is still in it; `checkin box.7z` prints `1 files written back` and removes the dir; `get` returns the edited bytes.
  - 3: `status --format json` reaches `waiting for key` with `pending: 1` and the `lokr unlock <archive>` fix while the download is still on disk; after `unlock`, `ls` shows exactly `statement.pdf` (no `.part`) with the source gone, and the watcher returns to `watching` with `pending: 0`.
  - 4: after `Daemon::terminate` (SIGTERM, clean exit), `ls` fails in the house shape with `no lokr daemon at <socket>; run lokr daemon install`. After the restart, "prompts once" is pinned three ways: `ls` with an empty `--password-stdin` fails with `no password for` (the restart dropped the key), `ls` with the password lists `taxes.pdf`, and a second `ls` with empty stdin succeeds.
  - 5: a wrong password is `wrong password` in the house shape, then the right one lists; `rm box.7z statment.pdf` gets `...; did you mean statement.pdf?` and the listing is unchanged; `get` onto an existing `./statement.pdf` fails with `... already exists; lokr get never overwrites` and the user's file keeps its bytes.
- Each journey was run with its feature reverted (one source edit, `Compiling lokr-daemon`/`lokr` seen in the output, then restored with `git checkout -- <file>` and rebuilt), and failed:
  - Journey 1, file-name entries reverted (`add/plan.rs` `base_name` made to return the whole canonical path minus the leading `/`): failed at the first `ls` assertion. Journeys 3 and 4 failed too: the watch builds its batch through the same `add::plan` (`watch/worker.rs`), so journey 3 timed out waiting for `ls == ["statement.pdf"]`, and journey 4's listing was `["media/.../work/taxes.pdf"]`.
  - Journey 2, checkout reuse reverted (`Checkouts::reusable` filter made to match nothing): failed with `a second checkout reuses the live one`, two different checkout dirs. Checkin by archive reverted separately (`server.rs` `checkin_target` made to treat every argument as an id): failed at `checkin` with `malformed checkout id "<archive path>"`.
  - Journey 3, watch state reverted (`worker.rs` `current_state` made to report `Watching` with no cached key): failed with `timed out waiting for status to show the download waiting for the key`.
  - Journey 4, the no-daemon message reverted to its pre-Phase-3 text (`client.rs` `no_daemon` returning `lokr-daemon is not running: systemctl --user start lokr-daemon`): failed on the message assertion.
  - Journey 5, did-you-mean reverted (`select.rs` `suggest` returning `None`): failed with stderr `statment.pdf matches no entry in <archive>` and no hint. Never-overwrite reverted separately (`get.rs` `check_targets` returning `Ok` at once and `anchor.rs` opening with `O_TRUNC` instead of `O_EXCL`): `get` succeeded over the user's file and the journey failed at its exit-code check. With only `check_targets` disabled it would still pass, because `O_EXCL` refuses at write time with the same message; both layers had to go.
  - Every other journey passed under each revert except where listed.
- `otto ci` wall time: the journeys target runs in 1.20 s (`finished in 1.20s` in the `otto ci` test log). The whole `otto ci` was 1m12s, with the test task at 1m11s.
- Docs:
  - `README.md`: the names table, the one-add clash and `TwoNames` refusals, keep-both with `--replace`, the per-entry output lines (kept-both form shown verbatim), new `ls`, `get`, checkout reuse, checkin by `<ID|ARCHIVE>`, the watcher state table with pending and fix, `status --format`, `daemon`, the error shape with local time and canonical paths, the no-tty text, did-you-mean (rm and get), and the watch's keep-both. The `.lokr-lock` bullets, the checkout "writable archive directory" sentence and the 245-byte `ArchiveNameTooLong` bullet are gone; the add section says where the lock now lives and to delete old sidecars by hand. A "Shared archives are not supported" subsection under the custody model states the D2 boundary. The test section names `journeys.rs`.
  - `plugin/README.md`: the skill line for `lokr:checkout` names `ls` and `get`; the password rule quotes the no-tty text; prerequisites point at `otto install` and `lokr daemon install` instead of `cargo install` and `systemctl --user enable --now`.
  - `plugin/skills/add`: names from the real path, keep-both, `--replace`, the name lines, the one-add clash and dir-over-file refusals; the `.lokr-lock` line now says an old sidecar is safe to delete.
  - `plugin/skills/checkout`: rewritten around three tools (`ls`, `get`, `checkout`+`checkin`), with reuse, checkin by archive and its two named errors.
  - `plugin/skills/rm`: `ls` replaces "there is no `ls`", names as `ls` prints them, the did-you-mean hint, the `.lokr-lock` line removed.
  - `plugin/skills/status`: the YAML output with state, pending and fix, the new no-tty and no-daemon texts, `lokr daemon status`.
  - `plugin/.claude-plugin/plugin.json`: the description names listing and getting entries.
  - `CLAUDE.md`: the ease-of-use design and notes, `otto install` restarting the daemon, `lokr daemon install` owning the unit (no static unit file), and rules for journeys, runtime-dir locks, entry names and the error shape. No line numbers or counts.
- The `rg -n 'lokr-lock|ArchiveNameTooLong|is not running|cannot read the password|enable --now|\(active\)' README.md plugin/ CLAUDE.md lokr.example.yml` sweep leaves only legacy-sidecar mentions (README add refusals, README lock bullet, README watch exclusions, `add` skill, CLAUDE.md lock rule) and README's Install sentence "If the daemon is not running, ..." which quotes the current message.

### Deviations
- The plan lists `ls`, `get` and the rest under `plugin/skills/*`, and no skill existed for them. They went into `lokr:checkout` (whose description already claimed "what's in statements.7z") instead of two new skills, so the plugin keeps its five skills and the README's "five skills" line stays true.
- Journey 4's "prompts once" is asserted through `--password-stdin` (an empty stdin fails before the password is given, succeeds after), since an e2e test has no tty to count prompts on.
- Journey 5 checks wrong password with `ls` rather than an archive-writing verb: `ls` is the lightest command that needs the key, and the error path is the same `unlock`.

### Tradeoffs
- Five separate tests vs one long test: a failure names the journey, and each gets a fresh daemon and temp dirs.
- Asserting through `lokr ls --format json` vs opening the archive through the engine as the older e2e tests do: the journeys are about what the user sees, so they read state only through the CLI. The bytes-level checks already live in the per-feature tests.
- Polling `status` and `ls` under a 20 s deadline vs fixed sleeps: as the watch tests do, no fixed sleep anywhere.

### Open questions
- None.

## Orchestrator rulings

Decisions made by the orchestrator on the workers' open questions:

- Phase 2: a directory added over an archived file without `--replace` is refused (`DirOverFileNeedsReplace`). `--replace` counts replaced entries but does not list them.
- Phase 3: `status` renders checkout expiry in local time (the design's Time rule).
- Phase 4: `status --format json` also shows local time, per the design's Time rule, which makes no JSON exception.
- Phase 5: `get -o` into a live checkout dir stays allowed (an explicit user act, like copying a file in). `--output` is the long form of `-o`.
- Phase 6: checkin by archive counts a checkout parked for a key (it still holds edits). No `(reused)` marker on a reused checkout (not asked for).

## Implementation audit round 1 fold

The first Mode 2 audit of this design (review-panel run `7fd2efe6`, round 2 overall) listed two must-fixes (M1, M2) and six cheap wins (W1-W6). Each claim was checked against the code before any change. Seven were confirmed and fixed; W6 was refuted. The fold is one commit on the `lokr` branch, as the earlier `fix: fold implementation audit` commits were, not a rewrite of the phase commits.

### Design decisions
- M1, one checkout per archive under concurrency: `crates/lokr-daemon/src/checkout.rs` `Checkouts::checkout` now runs rounds until something is handed out. Each round searches with no lock held. With a candidate, it takes the op lock, then the archive lock, then `extend_if_reusable`; a `None` there ends the round and the search runs again, instead of going to `create_locked`. Two requests that waited on the same settling candidate now end on one new checkout: the first creates it, the second finds it on its next search. With no candidate, `reuse_unheld_or_create` searches under the archive lock: nothing found creates; a live checkout whose op lock is free at once (`try_lock`) is extended; one whose op lock is held (`WouldBlock`) returns `None`, so the archive lock is released and the next round waits on that op lock like any candidate. The lock order stays op lock, then archive lock. No path waits on an op lock while holding the archive lock, so no deadlock.
- M2, a checkout missing on disk is not live: new `Checkouts::on_disk(id)` checks that the checkout dir is a directory and its manifest a file. `reusable` filters on it, so the search never picks a vanished checkout and a round cannot loop on one. `extend_if_reusable` checks it again under the op lock, the authoritative check (no settle can remove the dir between it and the hand-out). A missing dir or manifest is logged at warn with which one is missing.
- W1, `get` rollback never deletes a replaced file: `crates/lokr-core/src/engine/get/anchor.rs`. `Made` carries an `Ident { dev, ino }` taken at creation: `fstat` of the created file's fd, `fstat` of a parent dir's fd right after `openat`, `fstatat(AT_SYMLINK_NOFOLLOW)` of a directory entry's dir after `mkdirat`. `Anchor::remove(&Made)` `fstatat`s the name and returns `Removal::Replaced` without unlinking when the identity differs. `get.rs` `remove_made` logs a replaced path at warn and counts only what it removed.
- W2, `ls` and `get` refuse a plaintext header before the key: `crates/lokr-daemon/src/server.rs` `refuse_plaintext_header` runs `engine::header_is_encrypted` after the missing-archive check and before `resolve_key`, in both arms. The error is the archive policy's own (`EngineError::Policy` with `HeaderNotEncrypted`: `<archive> is refused by the archive policy: its header is not encrypted`), the same text `open_accepted` gave after the key, so only the order changes. `rm` keeps its write-worded refusal.
- W3, a failed watch batch stays counted: `crates/lokr-daemon/src/watch/worker.rs` `archive_batch` forgets the batch's paths only after `add` succeeds. On failure the paths stay in `pending` and the batch becomes `held`, the same rule as a batch held for a key: it retries when a new file joins it or the archive is unlocked, never on a plain tick. A file that stops being eligible (gone, or a symlink now) leaves `pending` on the next refresh, as before.
- W4, `lokr --config X daemon install`: `crates/lokr/src/service.rs` `render_unit(daemon, config)` and `install(unit_dir, lokr_exe, config, manager)`. With a config, `ExecStart` is `<daemon> --config <config>`, each word through `exec_word` (quoted when it holds whitespace). `install` refuses a relative config path before writing anything or calling `systemctl`. The bin's `cmd_daemon` canonicalizes `--config` (a missing file fails loudly there) and passes it. `README.md` Install step 3 says so.
- W5, an inactive watcher's archive by identity: `crates/lokr-daemon/src/watch.rs` `shown_archive` uses `configured_archive` (`archive_identity` over the `~`-expanded path) and falls back to the `~`-expanded configured path only when the directory cannot be resolved (a missing watch dir has no canonical form).
- New tests, each broken once on purpose and seen to fail, then restored byte for byte (each mutation was a source edit through a scratch harness that restored the file after the run; `Compiling lokr-core`, `lokr-daemon` or `lokr` was in the output every time):
  - `two_checkouts_waiting_behind_a_settle_end_on_one_new_checkout` (M1 a, the existing settle fixture with two waiters): `extend_if_reusable` -> `None` sent to `create_locked`, the old path. It failed.
  - `a_checkout_finding_a_held_candidate_under_the_archive_lock_waits_and_reuses_it` (M1 b): `WouldBlock` sent to `create_locked`, the old path. It failed. The test hides the live checkout from the lock-free search (`in_flight`), holds the archive lock until the asker waits on it, then holds the candidate's op lock and unhides it, which is the interleaving of a second reuse request.
  - `a_checkout_whose_dir_or_manifest_is_gone_is_not_reused` (M2, unit): `on_disk` made always true. It failed. Then `on_disk` made to check the dir only. It failed on the manifest half.
  - `a_checkout_whose_dir_was_moved_away_is_not_reused` (M2, e2e, probe P-1's steps: checkout `--for 1h`, move the dir, checkout `--for 1m`): `on_disk` made always true. It failed.
  - `a_rollback_leaves_an_output_replaced_since_the_get_created_it` (W1; the hook renames a new file over `t/a.txt`, then fails `t/b.txt`): the identity check disabled. It failed.
  - `list_and_get_refuse_a_plaintext_header_before_a_password` (W2): the check removed from `list`. It failed. Then, separately, removed from `get` only. It failed.
  - `a_failed_batch_stays_counted_and_retries_only_with_a_new_file` (W3): the failed batch not held (a retry on every tick). It failed, as did the inverted test below. Then the old forget-before-add restored. Both failed.
  - `an_inactive_watcher_shows_its_archive_by_identity` (W5): the old `config.path.join(config.archive)`. It failed.
  - `install_forwards_the_config_path_into_exec_start` (W4): `render_unit` made to drop the config. It failed. Then the relative-path refusal disabled. It failed.

### Deviations
- W6 is not fixed: the claim is wrong. The `.otto.yml` `install` task sets one `trap ... EXIT` (the `systemctl --user start` trap, set before the stop). The two other `trap ... EXIT` lines in `.otto.yml` belong to other tasks (`rm -f "$diff_copy"` and `rm -f "$log"`). Nothing to delete.
- The old test `a_rejected_batch_is_logged_and_dropped` pinned the W3 behavior. It is renamed `a_rejected_batch_stays_pending_until_its_file_is_no_longer_eligible` and inverted: right after the failed batch, the file is still pending and held; the next tick's refresh drops it because a symlink is not eligible.
- The M1 (b) fix keeps the `try_lock` fast path rather than always releasing the archive lock when a candidate appears under it. The audit offered "search again" for both cases; this keeps a reuse under the archive lock when nobody holds the op lock, and releases only when someone does.
- The W2 refusal for `ls`/`get` is the policy error, not `rm`'s `has a plaintext header; lokr does not write to it`, since neither command writes.
- No test pins the second `on_disk` check (in `extend_if_reusable`, under the op lock) separately from the first (in `reusable`): removing only the second leaves every test passing, because the search filter catches the same state. The second matters only when a dir vanishes between the search and the op lock, which has no seam.

### Tradeoffs
- W1's identity check is `fstatat` then `unlinkat` by name, so a replacement in the window between those two calls is still unlinked. Closing that would need a rename-to-private-name-then-verify step, more than the audit asked for; the window is two syscalls, against the earlier window of the whole remaining `get`.
- W3 holds a failed batch until a new file or an unlock rather than adding a timed retry or a separate failed count on the wire. It reuses the existing `held` rule and keeps `WatchState` unchanged; the cost is that a batch that failed for a transient reason waits for the next file or unlock.
- W4 forwards `--config` rather than refusing it on `daemon install`: a user who keeps the config elsewhere gets a working service.
- M1's rounds are unbounded. Each round ends either in a hand-out or because the candidate stopped being reusable, and `reusable` never returns a non-reusable one, so another round needs a new checkout or a new settle to happen between rounds.

### Open questions
- M2 leaves the vanished checkout tracked: its expiry fails (`tree::scan` of a missing dir) and retries every `ERROR_RETRY`, `lokr status` lists it, `rm` counts it as a live checkout, and `checkin <archive>` becomes ambiguous once a fresh checkout exists beside it. That behavior predates this branch (base 89f467f also kept tracking it); the audit scoped recovery out. Should a checkout whose dir is gone be dropped from tracking (its edits went with the dir), and should one whose manifest is gone keep its dir rather than having startup recovery delete it?
- Deferred from the audit, not fixed here:
  - D2 post-publish replacement before source cleanup: nothing stamps the archive after the rename, but `delete_sources` runs under the archive lock, so only a writer outside lokr's lock domain can replace it there. That is the design's documented unsupported boundary ("Shared archives are not supported" in README). Carrying the published stamp into cleanup is one `stat` if wanted.
  - `otto install` hardcodes `target/release` and `~/.cargo/bin` (ignores `CARGO_TARGET_DIR` / `CARGO_INSTALL_ROOT`): it copies second-brain's install task, the precedent the design chose. Not changed.
  - Keep-both suffix when a source changes mid-add: the suffix comes from the encoder's digest, so it can be mislabeled; cleanup verifies the source against the stored digest, so no data is lost.
  - Checkin by archive across the unlock resend, for a checkout parked for a key: the fix is to resolve the id before the password exchange. Narrow.
  - The low-value list: add output over 64 KiB with many kept-both lines; `--replace` hashing suffix-shaped entries; a sibling symlink into `target/`; `daemon uninstall` mapping every metadata error to "not installed"; `daemon status` with no socket read timeout.
  - AC3 ("matches no entry suggests a name") gives no suggestion for a dissimilar literal or a glob. Disclosed in the Phase 3 notes; the AC wording could be narrowed.

### Audit fold follow-up: check in by archive ignores a vanished checkout
- Design decision: `crates/lokr-daemon/src/checkout.rs` `Checkouts::checkin_candidates(archive)` is `live_of` filtered by `on_disk` (dir and manifest exist). `server.rs` `checkin_target` uses it. A checkout parked for a key that is on disk still counts (Phase 6 ruling); one whose dir or manifest is gone does not, so it never makes a fresh checkout beside it ambiguous. `rm`'s live-checkout check still uses `live_of`, unchanged.
- Test: e2e `checkin_by_archive_ignores_a_checkout_whose_dir_was_moved_away` (checkout, move the dir away, checkout again for a fresh dir, edit it, `checkin box.7z` checks in the fresh one and writes the edit back). Broken once: `checkin_target` back on `live_of` (`Compiling lokr-daemon` and `Compiling lokr` in the output). It failed with `<archive> has 2 checkouts (...); check one in by id`. The source was restored by content with a fresh mtime, and `otto ci` was green afterwards.
- Deviations: None.
- Tradeoffs: filtering at the checkin target vs dropping the vanished checkout from tracking: the filter fixes the ambiguity without changing tracking or recovery.
- Open questions, deferred and pre-existing (they predate this branch): a vanished checkout stays tracked (its expiry fails and retries every `ERROR_RETRY`, `status` lists it, `rm` counts it), and startup recovery deletes a dir whose manifest is gone, edits included. Neither was changed.
