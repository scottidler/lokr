## Phase 1: Text fixes (C1, C2, C3, C5, C6, C7)
### Design decisions
- C1: `cmd_checkin` in `crates/lokr/src/bin/lokr.rs` prints `1 file` and `N files`. The daemon's log lines keep `files`; they are not user output.
- C2: `human_bytes` in `crates/lokr/src/output.rs` labels 1024 steps `KiB`/`MiB`/`GiB`/`TiB`, matching what it computes. JSON `size` stays bytes (asserted by `ls.rs`).
- C3: `shown_path` in `crates/lokr-daemon/src/watch.rs` expands `~` for an inactive watcher's path; `shown_archive` reuses it.
- C5: `durability_line` takes the archive and names `lokr checkin <archive>`, the same archive the line above it shows.
- C6: dropped `global = true` from `--password-stdin`; `--config` stays global. After the subcommand the flag is a clap usage error (exit 2).
- C7: new `crates/lokr/src/duration.rs` (`checked`) parses `--for` in the CLI before sending, so the error is named without a daemon round trip. The daemon message in `Checkouts::duration` carries the same `like 30m` text.
- Published surfaces updated: README (`KiB`, the `--password-stdin` position) and `plugin/skills/checkout/SKILL.md` (`KiB`, `N file(s)`).

### Deviations
- The CLI parse lives in a new `duration.rs` module, not `args.rs`: `args.rs` is `add`'s argument expansion, and the naming rule prefers a single-word module.

### Tradeoffs
- CLI-side parse plus the daemon message vs only one: the CLI check gives the fast, clean error; the daemon check stays as the fail-closed backstop.

### Open questions
- None.

## Phase 3: Stdin confirms a new password (E5)
### Design decisions
- `StdinPasswords::password` in `crates/lokr/src/password.rs`: a new `line` helper reads one line and reports whether stdin was exhausted before any byte. A create reads a second line; exhausted stdin is `no confirmation line`, a differing line (an empty line included) is `passwords do not match`. Both fail before anything reaches the daemon, so nothing is written or cached.
- `cmd_unlock` in `crates/lokr/src/bin/lokr.rs` prints `unlocked <archive> (new: the first add creates it with this password)` for a missing archive, for the tty as well as stdin: the wording describes the archive, not the source.
- Test helpers: `new_archive()` helpers (password twice) in `add.rs`, `journeys.rs`, `lifecycle.rs`, `stress.rs`; the stress `unlock` helper, `watch.rs` unlock and `remove.rs` corpus add send two lines. Existing-archive paths keep one line, so ls/get/checkout tests still prove the one-line rule. The merge SRC-then-DST two-password test (`merge.rs`) already existed and passes unchanged.
- Published surface: README `unlock` and `--password-stdin` paragraphs. The plugin skills do not describe the stdin create, so they are unchanged.

### Deviations
- None.

### Tradeoffs
- Requiring the second line on create vs peeking for an extra line: peeking is impossible by design (the reader stops at one line so merge's second prompt works), so the create path simply requires the second line.

### Open questions
- `passwd`'s new password also reads stdin per the design's "applies to" list; `passwd` does not exist yet, so the phase that adds it must call `password(.., true)` for the new password.

## Phase 4: `get` uses the `cp -r` layout (E4)
### Design decisions
- `lokr_core::engine::Placement { entry, target }` (`crates/lokr-core/src/engine/get.rs`) is the `(entry name, relative target)` pair. `engine::get`'s selector returns `Vec<Placement>`; `GetReport.written`, the rollback's `Made` names, `check_targets` and the writes all work on targets, so rollback removes only the mapped targets it created (`a_rollback_removes_only_the_targets_it_created`).
- `Operands::place` (`crates/lokr-daemon/src/select.rs`) walks the operands in order, so each placement's target comes from the operand that selected it: the selected path's last segment is the root, and each entry of its subtree lands at `root + entry[path.len()..]`. `select` (rm) and `place` (get) share one per-operand `selected_paths`, so the no-match error and suggestion are unchanged.
- Collision rule: every target of a selected path is its root or under it, and a root is one segment, so two operands collide exactly when two different selected paths share a last segment. `place` refuses that with `SameTarget`, naming both operands and the full target path, before the key's archive is read further or anything is written. The same path selected twice (`x.jpg ./x.jpg`) is placed once.
- Overlapping operands (`trip` and `trip/x.jpg`) follow `cp -r trip trip/x.jpg out`: the entry is written to both `out/trip/x.jpg` and `out/x.jpg`. The engine maps an entry to all its targets and tees one decode into each file (`write_targets`, 64 KiB buffer), so a block is still decoded once.
- The engine also guards its own input: a target that is not a valid entry name (`..`) is refused, and two different entries on one target is `SpecProblem::SameTarget`. The daemon's selector refusal fires first; the engine check is the backstop for any other caller.
- `check_unwatched` (`crates/lokr-daemon/src/get.rs`) takes the targets, so the watched-folder rule is on the target's parent: `get -o inbox box.7z deep/z.jpg` is refused now (it lands on `inbox/z.jpg`), where the old layout put it below the watched folder.
- Published surfaces: README `get` paragraph, `plugin/skills/checkout/SKILL.md` get section, the `get` clap help on NAME and `-o`, the `Request::Get` and `OpResult::Got` doc comments, and `got.rs`'s module doc (it lists written paths now, not entry names).

### Deviations
- The collision is refused in the daemon selector (`select.rs`), with the engine keeping a same-target check as a backstop, rather than only in `engine/get.rs` as the plan lists: the operand text is only known to the selector, and two dir operands with one last segment and disjoint children (`a/d/1`, `b/d/2`) produce no duplicate target the engine could see, yet do land under one root. Same effect, correct seam.
- `check_unwatched` takes an iterator of target strings instead of the entry-name set; same effect, correct seam.

### Tradeoffs
- Write an overlapped entry to both targets vs refuse overlapping operands: `cp -r` writes both, the design's collision rule names only "two operands that land on one target", and refusing would make `get trip trip/x.jpg` fail for no safety reason.
- Refuse a root shared by two dir operands (merging would be what `cp -r` does) vs merge them: the design's rule is per operand target, and a merge can hide that two different archive dirs were flattened together.

### Open questions
- None.

## Phase 5: `~` paths everywhere (E1)
### Design decisions
- `lokr_core::display::shown` (`crates/lokr-core/src/display.rs`) collapses the home dir to `~` per path component, so `/home/u2` stays as is under `HOME=/home/u`. The home dir is `dirs::home_dir()`, the same one `config::expand_home` expands `~` to, tried as given and then canonical (archive paths are canonical, `$HOME` may not be). A root or relative home collapses nothing. The pure half, `shown_under(path, home)`, carries the unit tests.
- The wire never carries a shown path. `cmd_unlock` sends `utf8(&archive)` (canonical) and prints `shown`; `client::unlock` sends the canonical archive and passes the shown one to the password source, so the tty prompt and the stdin errors name `~/...`. `Response::NeedPassword.archive` stays canonical because the CLI sends it back as `Unlock.archive`.
- `status`: `StatusView::of(report, format)` maps every path through `status_path`, which is `shown` for YAML and the canonical text for JSON. The watcher `fix` (`lokr unlock <archive>`) uses the same mapped archive, so YAML reads `lokr unlock ~/...` and JSON stays canonical throughout.
- CLI lines through `shown`: the `add`, `rm` and `get` result lines (and `get`'s output dir), `add`'s kept-source lines, the `checkout` stderr line and durability line, both `merge` lines, both `unlock` lines, `checkin`'s `no archive at`, and `get`'s output-dir errors. `checkout`'s stdout dir stays canonical.
- Daemon-built messages through `shown`: every `bail!` in `server.rs` that names an archive or an output dir (`no archive at`, `has no checkout`, `has N checkouts`, `cannot merge into itself`, plaintext header, live checkout), `NoMatch` and `SameTarget` (`select.rs`), `IntoWatchedFolder` (`get.rs`), `ArchiveUnderRuntimeDir` (`destination.rs`), `custody::unlock`'s plaintext refusal, `checkout`'s failed-create message, the watch-entry refusals in `WatchSpec::resolve` (they become an inactive watcher's `reason`), and the `add` plan `Rejection`s.
- `EngineError` (`crates/lokr-core/src/engine/error.rs`): every variant's archive, target and IO path goes through `shown`, so `wrong password for ~/box.7z` and `~/x already exists; lokr get never overwrites` read like the rest.
- Tests: `Env::command` sets `HOME` to the test root and `Env::shown` builds the expected text. `journey_6_paths_under_home_read_with_a_tilde_and_scripts_get_canonical_paths` walks `add ~/box.7z`, unlock of a new archive, checkout (canonical stdout, `~` stderr), YAML vs JSON `status` (unlocked, checkouts, watcher path, archive and fix), a daemon-built `no archive at ~/nope.7z`, and a sibling `HOME` (`<root>/wor`) that leaves `<root>/work/...` canonical. With `shown` reverted to `display()` it fails at the first assertion. Unit tests: `display.rs` (tilde, sibling, root/relative home, `$HOME`), `status_paths_are_shown_in_yaml_and_canonical_in_json` (`lokr.rs`), `the_prompt_shows_the_archive_and_the_unlock_sends_it_canonical` (`client.rs`), `no_match_names_an_archive_under_home_with_a_tilde` (`select/tests.rs`). `missing_watch_path_is_inactive_and_the_others_run` now asserts the JSON watcher `path` and `archive` canonical beside a `~` reason.
- Published surfaces: the README `status` example and a new **Paths** paragraph, and `plugin/skills/status/SKILL.md`'s example plus one line on the rule.

### Deviations
- The plan lists specific line sites in `lokr.rs`, `select.rs` and `server.rs`; the design text says "every archive path in CLI lines and in daemon-built messages". The engine's errors, the other daemon refusals (destination, watched folder, add plan, watch entry, custody, checkout) and the prompts reach the user too, so they go through `shown` as well. Same rule, applied to every site that reaches the user, not only the listed lines.
- Daemon log lines (`log::info!` etc. built with `display()`) stay canonical: they are not user output, and several e2e tests match them. A log line that embeds an error (`{e:#}`) carries that error's `~` text.
- `daemon install|uninstall|status` lines (unit file, socket) are not archive paths and stay canonical; the generic I/O contexts in the daemon (`cannot stat`, `cannot list`, `cannot remove` on runtime-dir paths) also stay as they were.
- The stress suite's stdout assertions (`crates/lokr/tests/stress.rs`) are updated to `s.env.shown(...)`; the suite only compiled here (it runs for hours, on demand only).

### Tradeoffs
- `shown` reads the home dir on each call vs caching it once: a call per printed path is cheap, and a cached value would need a global or a parameter threaded through every error type.
- A format-aware `StatusView` vs a separate YAML view type: one struct with a mapping function keeps the two formats from drifting in shape; only the path text differs.

### Open questions
- None.

## Phase 2: Error fixes (E2, E3, E6, C4) (appended after Phase 5; omitted from 5ccc5d8)
### Design decisions
- `lokr_ipc::is_checkout_id` and `CHECKOUT_ID_LEN` replace the daemon's `manifest::is_valid_id` and `ID_LEN` (no duplicate definition, no shim): one definition for the CLI's id-vs-path split and the daemon's path-safety check.
- `cmd_checkin` (`crates/lokr/src/bin/lokr.rs`): an existing file is an archive, an 8-hex-digit argument is an id, anything else is `no archive at <identity>, and it is not a checkout id`. The daemon's `malformed checkout id` check stays as the wire-level backstop.
- `Operands::offering_glob()` (`crates/lokr-daemon/src/select.rs`) is called by `rm` only. `NoMatch.glob_hint` is true for an unmatched literal operand holding `*`, `?` or `[`. `get` never calls it, so it never hints.
- `runtime::check_socket_len(runtime_dir)` (`crates/lokr-core/src/runtime.rs`): the limit is 107 bytes (`sun_path` is 108 with the NUL). Called from the CLI's `socket_path()` (so `daemon status` is covered too), at the top of daemon `run`, and in `InstanceLock::bind_socket`.
- `WatcherView.reason` is set for `key error` and `inactive`. `fix` for key error is `fix the key error in reason, then run lokr unlock <archive>`; for inactive it is `fix that watch entry in the lokr config, then restart lokr-daemon`. A key error from `watch/worker.rs` (unrelated to the config) points at the key, not the config.
- README status table, rm/checkin/socket text, and `plugin/skills/status/SKILL.md` updated to match.

### Deviations
- The daemon's length check runs before `prepare_runtime_dir`, earlier than "before startup recovery": same effect, stronger (the `lokr` runtime dir is not created either). The e2e test asserts the `lokr` dir does not exist, which covers the checkouts dir.
- Inverted tests that pinned the old behavior: `crates/lokr/tests/checkout.rs` `checkin_of_an_unknown_or_malformed_id_is_an_error` and the `nothere.7z` case now expect `no archive at` (`../../etc` is no longer id-shaped). The inactive-watcher JSON in `crates/lokr/tests/watch.rs` gains `reason` and the new `fix`.
- The `reason`/`fix` wording for both watcher states is tested by unit tests in `lokr.rs`, not new e2e tests, apart from the existing inactive-watcher e2e.

### Tradeoffs
- One generic config fix for every inactive reason vs a per-reason fix: the reasons are all config errors, so one fix; the reason line carries the specifics.
- `offering_glob()` builder vs a flag on `select`: keeps `select`'s signature and the `get` call site unchanged.

### Open questions
- None.

## Phase 6: `lokr lock`
### Design decisions
- `KeyStore` (`crates/lokr-daemon/src/keystore.rs`) gains `locked: BTreeSet<PathBuf>`, `generation: u64`, and `remove`, `lock`, `lock_all`, `is_locked`, `clear_lock_mark`, `generation`. `lock` marks the identity whether or not a key was cached, and bumps the generation. `lock_all` drains every key, marks each dropped identity, and bumps the generation once, even when nothing was cached.
- `custody::resolve_key` is now `resolve_key_with(keys, identity, before_insert)` with a no-op hook. A marked identity returns `NeedPassword { create: false }` before any probe (a missing archive still returns `create: true`, so `add` can prompt for the new password). The generation and candidates are read under one mutex guard. After a successful probe, under the mutex: marked means `NeedPassword`; a changed generation with no mark means retry from the top (the lock may have dropped the key the probe used), up to `PROBE_ATTEMPTS` = 3, then `NeedPassword`.
- `custody::unlock` clears the mark under the same guard as the insert, and only after the insert succeeds. Nothing else clears it.
- `Request::Lock { archive: Option<String>, all: bool }` and `OpResult::Locked { archives: Vec<String> }` (canonical identities). The daemon refuses both-or-neither (`lock takes an archive or --all, not both and not neither`); clap refuses it first with an `ArgGroup` (exit 2).
- `lokr lock` needs no password and goes through `transport.send`, not `request_with_password`. Output is `locked <shown archive>` per archive, or `nothing to lock`.
- Watchers need no change: `Worker::current_state` reads `has_key` each tick, so a dropped key publishes `waiting for key` on the next tick. Checkouts resolve their key at settle time, so a locked archive's expiry waits for a key, as after a restart.
- README gets a `lock` usage line and a short **lock.** paragraph. The full help/docs/skills pass is Phase 11.

### Deviations
- The mid-flight probe hook is a function parameter on the crate-private `resolve_key_with`, not a `test-seams` feature hook read from an env var. The criterion is a daemon unit test, which can pass the hook directly. A feature-gated env seam would add a release-excluded code path the unit test does not need. Same effect, correct seam.
- The doc's `locked: HashSet<PathBuf>` is a `BTreeSet`, so `Debug` output is sorted (the `KeyStore` `Debug` shows the marks, never key material).

### Tradeoffs
- On a changed generation with no mark, retry vs return `NeedPassword`: a lock of an unrelated archive should not cost the user a password prompt. The retry re-reads the candidates, so a key `lock --all` dropped is never used. The retry cap keeps a stream of locks from looping forever.
- `lock` of an archive with no key still prints `locked <archive>` and exits 0: the mark is the effect, and the doc requires that a second `lock` exits 0.

### Open questions
- None.

## Phase 7: `lokr mv`
### Design decisions
- `WriteSpec.rename: BTreeMap<String, String>` (`crates/lokr-core/src/engine/write.rs`), applied through `WriteSpec::renamed` at every place a kept entry is written: the `push_raw_block` rename closure (rename first, then the `hooks.raw_name` seam), a decoded survivor's `ArchiveEntry.name`, and each no-data entry. The expected inventory is keyed on the new name. A rename never touches `BlockPlan`, so it decodes no block on its own; beside a remove, a renamed survivor of a decoded block is re-encoded under its new name.
- `validate_spec` checks the post-rename tree: a rename of a name the archive lacks is `SpecProblem::RenameMissing`, of a removed name `RenameRemoved`, an invalid new name is the `EntryName` error, two kept entries landing on one name or an added name landing on a kept one is `NameExists`, and `check_tree_extractable` runs on post-rename names.
- Source position: `ExpectedContent::Raw` gains `ordinal`, the entry's index among the data entries of its source block, from `source::block_ordinals` over the source header (not from the rename closure). `inventory::verify` computes the same ordinals over the temp archive's header and fails with the new `InventoryMismatch::WrongPosition` after the CRC32 and block checks. Re-encoded and added entries keep their SHA-256 check and get no ordinal.
- `engine::rename` (`crates/lokr-core/src/engine/rename.rs`) is `rm`'s shape: under the archive lock, `remove::open_for_selection` (factored out of `remove_locked`: no archive is `NoArchive`, then `open_accepted`, then `check_inventory`), then the caller's planner on the inventory, then `write_locked` with the renames plus a `NewEntry::Dir` per missing parent. An empty plan is `NothingSelected`.
- The `mv` semantics live in the daemon, `crates/lokr-daemon/src/mv.rs` `MoveOperands`: `parse` reads `TO`'s trailing `/` before `normalize_entry_name`, and `FROM` goes through `select::Operands::parse(.., false)`, so a source matches as `rm`'s literal does, with the same `did you mean` hint (new `Operands::paths`, plus `selectable_paths`, `subtree` and `name_reason` made `pub(crate)`). `plan` then: refuses overlapping sources, decides into-dir mode (`TO/` or `TO` naming a dir, explicit or implicit), refuses several sources without a dir target, a source equal to its target, a dir into its own subtree, two sources on one target, and a target that is any path of the unmoved entries; it renames every entry of each subtree and creates each target ancestor that no unmoved entry provides.
- `Request::Move { archive, from, to }`, `OpResult::Moved { moved, entries: Vec<MovedEntry>, more }`, with `mv::preview` cutting the pairs to `NAME_PREVIEW_BYTES` of encoded JSON, as `list_preview` does. The server's `move_entries` follows `remove`: destination, operands, missing archive and plaintext header fail before the key; the live-checkout refusal runs inside the planner, under the archive lock.
- CLI `lokr mv <ARCHIVE> <FROM>... <TO>`; output via `lokr::moved::render`, names escaped with `removed::escape_control`, the archive through `shown`.
- A journey step (`journey_7_reorganize_with_mv` in `crates/lokr/tests/journeys.rs`), per the repo's rule that a user-visible feature gets one. README gets the usage line and a short **mv.** paragraph; the full pass is Phase 11.

### Deviations
- Output is `<archive>: moved N` rather than the doc's bare `moved N`, to match `rm`'s `<archive>: removed N` and carry the `~` archive path; the `  <old> -> <new>` lines are as specified.
- "Names an existing dir entry" also counts an implicit dir (a prefix of entry names with no dir entry of its own): archives built by older adds or by other tools often have none, and moving a file "into" such a prefix with a rename would otherwise fail as a target that exists.
- Only raw-copied entries carry a position; the doc says each expected entry does. A re-encoded or added entry is bound to its bytes by SHA-256, which a name swap cannot pass, so an ordinal there would add nothing.
- The equal-CRC swap test forges the CRC32 collision (`with_crc` in `engine/rename/tests.rs` runs the last 4 CRC steps backwards), so the two entries hold different bytes; identical bytes would make the swap harmless and prove nothing.
- Missing parent dirs are created as dir entries for every ancestor of a target that no unmoved entry provides, even though the new names would make it an implicit dir anyway. That is the doc's rule taken literally.

### Tradeoffs
- `mv` planner in the daemon vs in `lokr-core`: the operand matching and `did you mean` hints already live in `select.rs`; the engine stays a rename-map executor.
- Refuse overlapping sources vs fold the inner one into the outer: refusing is fail-closed and matches the error a shell `mv` gives on the second operand.
- A target that exists is refused even when it is an empty dir, vs `mv`'s rule of replacing an empty dir: one refusal rule with no exceptions, and a move never replaces anything in the archive.

### Open questions
- None.

## Phase 8: `lokr passwd`
### Design decisions
- `engine::rekey` (`crates/lokr-core/src/engine/rekey.rs`): under the archive lock, `remove::open_for_selection` with the old key (no archive is `NoArchive`, then `open_accepted`, then the inventory check), then the caller's `guard`, then the `statvfs` check, then `stage_source` (each block decoded once, each file staged and SHA-256 hashed while decoded), then `build_rekeyed`, then `write::publish_verified`, then the caller's `published` step, still under the lock. `RekeyKeys { old, new }` keeps the signature under clippy's argument limit.
- One output block per source block: `build_rekeyed` walks the source blocks in order and pushes each block's entries (header order, `entry.clone()`, so times and attributes carry over) as one `push_archive_entries` call, read back from the staging files through `StagedReader`, which opens a staging file on its first read and closes it at EOF. A block of 5,000 files holds one open file at a time, under the systemd soft limit of 1024. Empty files and directories are pushed as the source entries, with no data.
- The gate runs before the publish against the decode-time digests: each entry is expected as `ExpectedContent::Encoded { sha256, block }` with the SHA-256 from `stage_source`, not the hash of what the encoder read back. `inventory::verify(temp, new_key, &expected, None)` decodes every new block.
- The inventory gate now handles several new blocks: `ExpectedInventory.has_new_block: bool` -> `new_blocks: usize`, `set_new_block` -> `push_new_block() -> usize` (the block's index in the new archive, after the raw-copied blocks), and `ExpectedContent::Encoded(sha)` -> `Encoded { sha256, block }`. The gate checks each re-encoded entry's block and decodes every new block. `write.rs` now expects its survivors and added files after the push, with the returned index; its behavior is unchanged (one new block).
- `write::publish_verified` is `write_locked`'s publish tail factored out (before-rename hook, stamp-checked rename, after-rename hook, dir fsync), so rekey publishes through the same code. `create_temp`, `discard_temp` and `TEMP_WRITE_BUFFER` are `pub(super)`.
- Staging moved out of `merge.rs` into `crates/lokr-core/src/engine/staging.rs` (`StagedFile`, `stage_source`, `StagingDir`, `create_staged`), shared by merge and rekey, plus `free_bytes` (`statvfs`, `f_bavail * f_frsize`). Merge's behavior is unchanged; its log lines say `staging:` instead of `merge:`.
- `EngineError::NoSpace { archive, dir, free, needed }`: `not enough space in <dir> to stage <archive>: N bytes free, M bytes needed`. `needed` is the sum of the file entries' sizes. Refused before the staging dir is created.
- `RekeyHooks { write, after_staged, free_space }` (`hooks.rs`): `after_staged` runs on the staging dir between staging and encode (the criterion's seam); `free_space` replaces the `statvfs` read. Production passes `RekeyHooks::none()`. `Daemon::with_rekey_hooks` sets them for the daemon's in-process tests.
- IPC: `Request::Ready { archive }`, `Request::Passwd { archive, new_password: Zeroizing<String> }` (hand-written `Debug` prints `new_password: <redacted>`), `OpResult::Ready`, `OpResult::Rekeyed`. `request_subject` gives `ready <archive>` and `passwd <archive>`.
- Daemon (`crates/lokr-daemon/src/server.rs`): `ready` and `passwd` share `check_rekeyable` (destination, `no archive at`, plaintext header), so both fail before any password. `passwd` refuses an empty new password, resolves the key (a `NeedPassword` goes back as is, for the CLI's raced-lock error), stages under the merge staging root, and refuses a live checkout in the guard (rm's words). `cache_new_key` runs in the `published` step: `Published` inserts the new key for this identity only (siblings keep the old one); a `lock` mark set during the rekey stands and nothing is cached; a page-lock failure drops this archive's key and says to unlock; `PublishedUncertain` drops this archive's key and errors.
- CLI: `lokr passwd <ARCHIVE>` calls `client::passwd`: `Ready` through `request_with_password`, then `PasswordSource::new_password` (new trait method), then `Passwd` through `transport.send` directly, so a `NeedPassword` answer is `the key for <archive> was dropped; run lokr passwd again` and the new password is never resent. Prints `changed the password of <shown archive>`.
- `StdinPasswords::new_password` reads two lines through the same reader as a new archive's password (`StdinPasswords::read` with `StdinRead::NewPassword`) and refuses a mismatch with `passwords do not match` (the Phase 3 carry-over). `TtyPasswords::new_password` prompts `New password for <archive>:` then `Confirm new password for <archive>:`; with no terminal it names `lokr passwd` and `--password-stdin`, not `lokr unlock`.
- Tests: engine `rekey/tests.rs` (multi-block round trip comparing names, kinds, sizes, digests and block count; entry times kept; the staged-file seam and its control; `statvfs` refusal and the exact-fit edge; failed publish; the `published` step; guard refusal; wrong key and missing archive; `StagedReader`), `staging.rs` unit tests, daemon server tests (ready then passwd with a sibling keeping its key; `NeedPassword` writes nothing; failed publish keeps the old archive and the old cached key; refusals incl. live checkout; subject and log line redaction), IPC round trip and redaction, client order tests, e2e `crates/lokr/tests/passwd.rs`, `password_never_logged` extended, `journey_8_change_the_password`, CLI interop `crates/lokr/tests/interop.rs` (now in `otto interop`), and stress `stress_passwd_large_file` (`otto stress` now requires 8 passed).
- Mutation checks: with `inventory::verify` skipped in `build_rekeyed`, the staged-file seam test and the round-trip test fail; with `Request::Passwd`'s `Debug` printing the password, `password_never_logged` fails.
- README: usage line, a **passwd.** paragraph, and the redaction line names passwd requests. The full pass is Phase 11.

### Deviations
- The criterion's `7z t -p<new>` feeds the password on 7z's stdin instead, as `crates/lokr-core/tests/interop.rs` does and as scenario 16 requires (never a password in argv). Same check.
- The `NoSpace` error names the staging root (`$XDG_RUNTIME_DIR/lokr/merge`) and the archive, not the bare runtime dir: the staging root is the dir `statvfs` measured, and it sits inside the runtime dir.
- The `statvfs` refusal is tested through the engine's `free_space` seam, plus a unit test that the real `statvfs` reads a dir and fails on a missing one, not on a small tmpfs: mounting one needs root.
- "The cache holding the old key after a failed publish" is a daemon in-process test (`a_failed_passwd_publish_keeps_the_old_archive_and_the_old_key`, a before-rename failure through `with_rekey_hooks`), not an e2e. The env seam reader exists only for add and checkout, and a new one would add release-excluded code the in-process test does not need.
- The memory criterion runs in the stress suite (`stress_passwd_large_file`, release, `#[ignore]`), at `LOKR_STRESS_MIB=64` on the phone batch (a 64 MiB video, 20 photos, a 10 MiB document and notes, one block), not in `otto ci`. Measured with `LOKR_STRESS_MIB=64 cargo test --release -p lokr --test stress stress_passwd_large_file -- --ignored --exact`: B = 90.4 MiB, growth 90.7 MiB against the bound B + L/2 = 122.4 MiB, 48.45 s; the archive compared equal to the model under the new password and the staging root was empty.
- The staging root is merge's (`$XDG_RUNTIME_DIR/lokr/merge/`), not a new dir: the startup recovery that clears it already exists (the doc's Risks row relies on it), and a renamed root would orphan an older daemon's leftovers. The daemon module doc now says it serves both.
- `rekey` builds its temp archive in its own function, not through a `WriteSpec`: a `WriteSpec` writes under one key, puts every re-encoded entry in one block, and its gate expects the hash of the bytes the encoder read back, which a changed staging file would match. The temp file, the gate (`inventory::verify`) and the publish (`publish_verified`) are the write path's own.
- `PublishedUncertain` drops this archive's key rather than keeping the old one: the doc caches the new key only after `Published`, and the old key no longer opens the archive that was renamed into place.

### Tradeoffs
- Stage every block, then encode, vs stage and encode one block at a time: staging first is what the doc's `statvfs` rule (unpacked size) and the criterion's seam ("between staging and encode") describe. Per block would need less tmpfs.
- A guard closure and a `published` closure on `engine::rekey` vs the daemon taking the archive lock itself: the lock is the engine's (`with_archive_lock`), and taking it twice in one process would deadlock, so the daemon's steps run inside it as closures, as `rm`'s selector does.
- A watcher batch that resolved the old key just before `passwd` took the lock fails its add with a wrong password once, and the next tick retries with the new key (the files stay pending), vs holding watchers off during a rekey: the retry already exists, and the doc says the watcher reads the new key on its next batch.

### Open questions
- README's custody list still says "There is no idle timeout and no `lock` command" (stale since Phase 6). Left for Phase 11's README rewrite.

## Phase 9: `checkin --prune` and the deleted-names hint
### Design decisions
- `ArchiveStamp` (`crates/lokr-core/src/engine/stamp.rs`) is now public with public fields `(dev, ino, size, mtime_ns: i128)`, exported from `engine`, plus `stamp::current` (a `stat` under the lock). `mtime_ns` replaces the `(mtime, mtime_nsec)` pair, so the manifest stores the doc's four fields; equality is unchanged.
- `Extracted.stamp` (`engine/extract.rs`): the stamp of the archive `extract` opened. The checkout takes it under the archive lock it already holds from before the extract, so it is the version the user's files came from.
- Manifest (`crates/lokr-daemon/src/checkout/manifest.rs`): `archive-stamp` (`{dev, ino, size, mtime-ns}`) and `lokr-unlinked`. `create_locked` writes the extract's stamp; reuse (`extend_if_reusable`) clones the manifest, so the stamp survives reuse and extension (tested).
- `engine::Prune { names, at_checkout }` and `write_back(.., prune: Option<&Prune>, ..)` (`engine/write_back.rs`): under the archive lock, `pruned_entries` refuses with the new `EngineError::ChangedSinceCheckout` (`<archive> changed since the checkout; pruned nothing`) unless the archive exists and its open stamp equals `at_checkout`, before any write. Otherwise every present entry equal to a lost name or under it (`Prune::covers`) goes into `WriteSpec.remove`. A lost name the archive no longer holds is skipped. The no-op branch now checks `spec.remove` as well as `spec.add`, so a deletion-only prune writes.
- `WriteBackReport` gains `pruned` (the entries removed), `stamp_before` (the archive's stamp at open under the lock) and `stamp_after` (after the write, or unchanged).
- `tree::lost` (`checkout/tree.rs`): manifest names with no file in the scan; a lost file whose ancestor dir is gone from the checkout is stood for by the topmost gone ancestor ("a missing dir takes its subtree with it"). An ancestor that exists as a non-dir does not count as gone.
- `SettleMode::FinishPruning` is a third mode rather than a `prune: bool` beside the mode: expiry passes `Finish`, SIGTERM `SaveOnly`, and neither can prune by construction. `Settled::CheckedIn` gains `deleted: BTreeSet<String>` and `pruned: usize`.
- `settle_locked` (`checkout.rs`): the lost names are taken in round 1 only, before lokr unlinks anything; later rounds (files changing during the settle) never prune and never count lokr's own unlinks as deletions. Under `FinishPruning`, a non-empty lost set goes through `check_prunable` (refuses on `lokr_unlinked`, and on a manifest with no stamp) and to the write-back as a `Prune`. With no key, `FinishPruning` unlinks nothing and returns `WaitingForKey` (so the resend with the key can still prune); `Finish` keeps the keyless cleanup.
- `mark_unlinked` sets `lokr_unlinked` and saves the manifest (temp, fsync, rename) before every `tree::unlink_saved` call, the keyless one and the finishing one, so a checkout kept after a failed settle also refuses a later prune.
- After a write-back the manifest's stamp moves to `stamp_after` only when `stamp_before` equals the stamp it had: the checkout's own write-back (a SIGTERM save, an earlier round) does not make a later prune refuse, and another writer's change in between still does. On `PublishedUncertain` the manifest is saved with the moved stamp and the pruned names dropped from `entries` before the error, so the retry (which re-confirms durability through the write-back's fsync path) does not try to prune names that are already gone.
- `Request::Checkin { id_or_archive, prune }`. The daemon's `checkin` resolves the id first (`checkin_target`), then: `Lookup::Finished { archive }` (finished checkouts now remember their archive) is a success for a plain checkin and `checkout <id> is already checked in; pruned nothing` for a prune; `Checkouts::needs_key(id, prune)` asks for a key when there is an edit, or when `prune` and something was lost, and runs `check_prunable` before that, so the `lokr_unlinked` refusal comes before any password prompt.
- `Response::NeedPassword` gains `checkout: Option<String>` (omitted from the wire when `None`). The checkin's `NeedPassword` names the resolved id, and `client::request_with_password` resends a `Checkin` by that id. This closes the deferred "checkin by archive across the unlock resend" item.
- `OpResult::CheckedIn` gains `archive`, `deleted` (cut by `remove::preview` to `NAME_PREVIEW_BYTES`), `deleted_more` and `pruned`.
- CLI: `lokr checkin [--prune] <ID|ARCHIVE>`; output in `crates/lokr/src/checkin.rs` `render`. With `--prune`: `<archive>: pruned N` and the deleted names. Without it and with losses: `N deleted in the checkout are still in the archive:`, the names, and `lokr rm <archive> <names>`, each word shell-quoted when needed (a leading `~/` left bare), with `--` when a name starts with `-`. The archive goes through `shown`.
- Tests: engine `write_back` (prune with subtree and edit, deletion-only, changed archive, missing archive, names already gone, `covers`, no prune never removes), `stamp` (`current`, `mtime_ns`), `extract` (the stamp), manifest (round trip, a manifest without the new fields), `tree::lost`, daemon `checkout/tests/prune.rs` (13 tests, below), the daemon server test for the cold-key prune by archive, IPC round trips and the wire line, client resend tests, `checkin.rs` render tests, e2e `crates/lokr/tests/prune.rs` (6 tests) and `journey_9_clean_up_through_a_checkout_with_prune`.
- Mutation checks, each restored by copying the saved file back:
  - Stamp guard off (`existing.filter(|_| true)` in `pruned_entries`): `prune_refuses_an_archive_changed_since_the_checkout` (engine), 3 daemon prune tests and e2e `checkin_prune_refuses_an_archive_changed_during_the_checkout` fail.
  - `lokr_unlinked` guard off (`if manifest.lokr_unlinked && false`): `prune_refuses_after_lokr_unlinked_files_itself` and e2e `checkin_prune_refuses_after_keyless_expiry_removed_files` fail.
  - The keyless `mark_unlinked` call removed: the same two tests fail.
  - The no-op branch back to `spec.add.is_empty()`: `a_deletion_only_prune_writes` and e2e `a_deletion_only_prune_on_a_cold_key_asks_once_and_prunes` fail.
- README: the usage line and a short `--prune` paragraph in **checkin.**. The full pass is Phase 11.

### Deviations
- The prune guards apply only when the checkout lost something. `checkin --prune` with nothing deleted is a plain checkin and refuses nothing. Refusing a no-op prune would ask for a password or exit 1 with nothing at stake.
- The `lokr_unlinked` check runs under the checkout's op lock (`settle_locked`), and again before the password in `needs_key`, not under the archive write lock. Only settles of this checkout set the flag, and they hold the same op lock, so the check cannot race them. The stamp check is under the archive lock, as specified.
- `archive_stamp` also moves after this checkout's own write-back, when the archive was still at the recorded stamp. The doc says it is kept through reuse and extension; it says nothing about the checkout's own writes. Without the move, a SIGTERM save or an uncertain publish would make every later prune refuse.
- `lokr_unlinked` is set before the finishing `unlink_saved` too, not only before keyless expiry's, per the doc's wider rule ("before lokr itself removes any file from the checkout dir").
- `archive-stamp` is optional and `lokr-unlinked` defaults to false when loading. A manifest from a pre-Phase-9 daemon still loads, so the checkout stays tracked across the upgrade; with no stamp, prune refuses (`checkout <id> was made by an older lokr that kept no record of <archive> at checkout; pruned nothing`).
- `pruned` is a `u64` on the wire, like `rm`'s `removed`, not `usize`. It counts archive entries removed (a deleted dir's entries included); the names listed are the deleted names, a dir standing for its subtree. The list's overflow count is `deleted_more`, not the doc's bare `more`.
- With `--prune` the output is `<archive>: pruned N` plus the names, matching `rm`'s `<archive>: removed N`. The doc names no exact line for it.
- `checkin --prune` of a checkout that already finished (an expiry checked it in during the unlock, say) exits 1 with `checkout <id> is already checked in; pruned nothing`, while a plain checkin of one still succeeds as before. That expiry pruned nothing, so a success would claim a prune that never happened.
- The "retry after an uncertain publish" test is a daemon unit test using the new `CheckoutSeams.write` hooks (`after_rename` fails), not an e2e: the env seam reader has no write-back point, and adding one would add release-excluded code the unit test does not need.
- Criterion 3's e2e checks two refusals. `checkin --prune` on the cold key is refused before the password (`lokr removed files from this checkout itself; pruned nothing`). After `lokr unlock`, the waiting expiry may check the checkout in before the prune arrives, so that second refusal is either the same message or `already checked in; pruned nothing`. The test asserts exit 1 and the `pruned nothing` suffix, then that every archived entry survives with its hash.

### Tradeoffs
- A `NeedPassword.checkout` field vs a separate resolve request: one more optional field on an existing reply keeps one round trip and one request shape. The client loop rewrites only a `Checkin`.
- A dedicated `SettleMode::FinishPruning` vs a `prune` flag on `settle`: the type makes "expiry and SIGTERM never prune" impossible to break by passing the wrong bool.
- Taking the lost set in round 1 only vs every round: later rounds would see lokr's own round-1 unlinks as deletions. Files the user deletes during a settle are not pruned and not listed; they stay in the archive.
- A deleted dir stands for its subtree in the list and the `rm` line, vs listing every file: the `rm` line is then short and removes the dir entry too, which listing the files would leave behind.

### Open questions
- Should `checkin --prune` of an already-finished checkout succeed when nothing was lost? Today it always exits 1, because the daemon keeps no record of what a finished checkout lost.

## Phase 10: Scenario suite
### Design decisions
- `crates/lokr/tests/scenarios/lib.sh` plus sixteen `NN-name.sh` scripts, each marked `# tier: fast` or `# tier: slow` on its second line (8 and 16 are slow). A `.shellcheckrc` beside them (`source-path=SCRIPTDIR`, `external-sources=true`) lets a bare `shellcheck crates/lokr/tests/scenarios/*.sh` follow `source lib.sh`.
- `otto scenarios [--slow]` (`.otto.yml`): fails if `jq` is missing, runs `cargo build --locked` with `CARGO_TARGET_DIR=<target_directory>/scenarios`, exports `LOKR_BIN_DIR=<target_directory>/scenarios/debug`, runs every fast script in order with `bash`, stops at the first failure, skips a slow one with a `SKIP` line unless `--slow`, and fails if no script ran. It prints `scenarios: N passed`. `ci.before` gains `scenarios`; `lint` gains `shellcheck crates/lokr/tests/scenarios/*.sh`. The scenario build has no `test-seams` (no `LOKR_TEST_` string in the binary): the feature comes only from `crates/lokr`'s dev-dependency.
- `lib.sh` `bins`: when `LOKR_BIN_DIR` is unset it builds the same way itself, so `bash crates/lokr/tests/scenarios/NN-*.sh` runs alone.
- `sandbox`: `W=$(mktemp -d /tmp/lokr-sc.XXXXXX)`; `HOME=$W/home`, `XDG_CONFIG_HOME=$W/config`, `XDG_DATA_HOME=$W/data`, `XDG_RUNTIME_DIR=$W/run` (0700), `RUST_LOG=debug` so the log grep covers debug lines; the socket path is checked under 108 bytes; `cd "$W"`. The EXIT trap stops the daemon, prints the daemon log tail on failure, removes `W`, and prints `PASS [name]` on success. An ERR trap names the failed command and the scenario line that led to it (`at lib.sh:98 lib.sh:103 05-tax-year.sh:31`).
- Calls: `lk` (`timeout ${LK_TIMEOUT:-30}`), `lkn` (`--password-stdin </dev/null`, for a call that must not prompt), `lk_add` (records each source path for `no_plaintext`), `sources` (records paths a watcher archives), `fails LABEL CMD` (exit 1, output kept in `$W/last.{out,err}`). Passwords go in with `<<<"$(pw ...)"`, never argv; a here-string is written before the command starts, so a client that exits without reading stdin cannot SIGPIPE the writer.
- `start_daemon` polls `lokr status` with a 10s deadline and fails with the daemon's output if it exits; `stop_daemon` sends SIGTERM, waits up to 10s, then SIGKILL, and reaps.
- Assertions: `eq`, `hash_tree` (sorted `relpath kind sha256`, empty dirs included), `same_tree`, `assert_ls` (sorted `name kind size` from `ls --format json`, failing if the listing was cut), `no_plaintext`, `wait_for`. Each failure prints `FAIL [scenario] <assertion> <label>: ...`, with a diff for `same_tree` and `assert_ls`.
- Fixtures: `gen FILE SEED SIZE` is AES-128-CTR of zeros under a key taken from the seed's sha256 (`openssl enc`), so every run writes the same bytes, fast. Each scenario generates its fixtures and snapshots or copies them (`snap NAME DIR`, or `cp -a` into `$W/expect`) before its first `lokr` call; expected trees for later steps are edited copies of that.
- Every scenario calls `assert_ls` after each change, and `no_plaintext` at the end (2 also after the expiry). Expected listings come from `ls_tree DIR PREFIX`, which prints what `add DIR` stores (the dir's own name, its subdirs as dir entries, file sizes).
- Results: `otto scenarios` exit 0, `PASS` for the 14 fast scripts and `scenarios: 14 passed`; `otto scenarios --slow` exit 0, all 16 PASS (8 took the bulk: LZMA2 on 1.1 GiB of incompressible data). Each script also passed run alone without `LOKR_BIN_DIR` (08 alone: 516 s), and two `otto scenarios` runs in parallel (alongside the `--slow` run) both passed.
- Mutation checks, in a scratch copy of the scenarios dir:
  - a byte flipped (`dd ... conv=notrunc`) in `2024/city/IMG_0130.jpg` right after `snap library` in 06: `FAIL [06-photo-library] same_tree snap:library out/library: the trees differ`, the diff naming that file's two hashes.
  - `rmdir "out/odd/empty dir"` before the round-trip compare in 07: `FAIL [07-odd-inputs] same_tree snap:odd out/odd: the trees differ` (`< empty dir dir -`).
  - an empty `$HOME/report.pdf.lokr-del-1234` before the final check in 04: `FAIL [04-remove] no_plaintext: lokr temp files left: .../report.pdf.lokr-del-1234`.
- Whole-commit reverts, each in a `git worktree add --detach` under the session scratchpad with the uncommitted suite and `.otto.yml` copied in, and `CARGO_TARGET_DIR` in the scratchpad:
  - `git revert --no-commit ece9b3f` (Phase 9) applied cleanly. `cargo build --locked` and `cargo check --all-targets --all-features` passed. `otto scenarios` passed 01-10, then exited 1 at 11: `lokr checkin --prune` exited 2 (clap has no `--prune`).
  - `git revert --no-commit 91ee1b4` (Phase 4) conflicted in five files, because Phases 5, 7 and 8 build on it. Resolved by dropping Phase 4's code and keeping the later phases': `engine.rs` exports `get::{GetReport, get}` (no `Placement`) with Phase 8's hook exports; `select.rs` keeps Phase 5's `shown` import and Phase 7's `paths`/`selected_paths`, and drops `SameTarget`, `PlaceError`, `place` and `place_names`; `select/tests.rs` drops the placement tests and keeps Phase 5's tilde test; `crates/lokr/tests/get.rs` and this notes file keep HEAD's text. `cargo build --locked` and `cargo check --all-targets --all-features` passed. `otto scenarios` passed 01-04, then exited 1 at 05: `FAIL [05-tax-year] eq out holds only w2.pdf: want <w2.pdf>, got <2025>`.
  - Both worktrees were removed with `git worktree remove --force`, after `git rerere clear` for the preimages the conflicted revert recorded.
- No scenario found an integrity bug, so this phase changes no Rust code.

### Deviations
- `same_tree A B` takes a directory or `snap:NAME` on either side. `add` deletes its sources, so the original side is a snapshot taken before the first `lokr` call (or an edited `cp -a` copy for a scenario whose expected tree changes). The prefix keeps a snapshot name from being read as a relative dir.
- Scenario 8 runs with `LK_TIMEOUT=1800`, not the 30s deadline: one 1.1 GiB add at about 2.9 MiB/s cannot finish in 30s. Every other call keeps 30s.
- Scenario 11 does not assert that a plain checkin *lists* the deleted entry: that is screen text (Non-Goals). It asserts the entry stays in `ls` with its original bytes. After the refused prune in run 3, a plain `checkin` finishes the checkout, so the final `no_plaintext` holds; the refused prune itself is checked by its exit code, the archive's unchanged sha256, and the checkout dir still being there.
- Additions beyond the listed steps, each one cheap and on files or exit codes: 4 checks a refused `get` writes nothing; 5 also gets the whole year; 6 checks that getting both `IMG_0001.jpg` at once is refused with `out` left empty, then gets each one alone; 13 checks `merge` leaves SRC's sha256 unchanged; 15 tries the wrong password on `ls`, `get` and `add` (the add's source survives); 16 runs `7z x` after an `add`, an `mv` and an `rm`, not only an `add`.
- Scenario 4 passes with Phase 4 reverted: it gets top-level names, where the old and new layouts agree. Scenario 5 is the Phase 4 guard, as the doc says.

### Tradeoffs
- `lib.sh` builds the binaries itself when `LOKR_BIN_DIR` is unset vs requiring `otto scenarios` first: the Codex criterion asks each script to run alone, and building into the same `target/scenarios` the task uses costs nothing once built.
- Seeded `openssl enc` fixtures vs a bash PRNG: deterministic and fast enough for 1.1 GiB; incompressible bytes are also the realistic case for photos and video.
- `RUST_LOG=debug` vs the default info: the password grep then covers debug lines too. Trace would also cover the codec's per-chunk lines and slow scenario 8.
- One `ERR` trap for every unassertioned failure vs wrapping every call: a step that should succeed reads as a plain command, and a failure still names the scenario line.

### Open questions
- `otto ci` now builds a second debug tree under `target/scenarios` (the separate target dir the doc requires); the first run after a clean costs a full build. The fast tier measured 38 s of wall time here (`otto scenarios`, binaries already built).

## Phase 11: Help, docs and skills explain every command
### Design decisions
- Help text lives in `crates/lokr/src/help.rs` (`<CMD>_LONG`, `<CMD>_EXAMPLES` consts), wired by `#[command(long_about = ..., after_long_help = ...)]` on each `Command` variant in `crates/lokr/src/bin/lokr.rs`: keeps the 900-line bin from growing by ~250 lines of prose. All 12 top-level subcommands have both; every example block starts with `Examples:`.
- Doc runner is `crates/lokr/tests/scenarios/docs.sh`, run by the `scenarios` task after the numbered scripts (its name does not match `[0-9][0-9]-*.sh`, so the loop skips it). It runs only fences marked ```` ```bash example ````; plain `bash` fences stay syntax (the skills' `lokr add [--replace] <ARCHIVE>` lines). Each block is self-contained: fresh dir with fixtures, `bash -e`, a `lokr` shell function that adds `--password-stdin` and feeds the fixture password for every prompt (a block that passes `--password-stdin` itself is left alone). Each doc must hold at least one example block, and every one of the ten skills is required, so deleting a block or a skill fails loudly. `no_plaintext` runs at the end.
- README `## Commands` restructured into one `### lokr <cmd>` section per subcommand (13), then `### Paths, passwords and prompts`, then a `## Recipes` section of runnable blocks (lock a folder, edit, rotate a password, reorganize, drop deleted files, lock up before leaving).
- Documented text was taken from running the built binary (probe sandbox), not the doc's draft: `<archive>: moved N` + `old -> new` lines, `<archive>: pruned N`, `changed since the checkout; pruned nothing`, `already exists in <archive>; nothing was moved`, `moving several entries needs a directory`, `get never overwrites` refusal, `lokr lock` of an uncached archive still prints `locked`, `get -o DIR` requires DIR to exist (`cannot resolve output directory`).
- The `checkout` skill lost its `ls` and `get` sections to the new `ls` and `get` skills, so one ask matches one skill description.
### Deviations
- The doc's "`### lokr <cmd>` sections each with purpose, usage, examples and refusals": refusals are bullets or a sentence per section rather than a separate sub-heading; `daemon` has no example block (it would write a systemd unit).
- `lokr:checkin` and `lokr:unlock` have no skill of their own, as the success criterion's list (`add checkout get lock ls merge mv passwd rm status`) says: checkin rides `checkout`, unlock rides `status`. `lokr.example.yml` got a comment only (lock/unlock effect on a watch archive); no key changed.
- The `passwd` skill tells the agent to hand off to the user rather than run it, because the command prompts for passwords and the plugin's hard rule is that the agent never handles one; its example block still runs in the doc runner with fixture passwords.
### Tradeoffs
- Fence marker ```` ```bash example ```` vs running every `bash` fence: syntax lines with placeholders exist in every skill, and an allowlist marker cannot run one by accident.
- One shared fixture password for every prompt vs per-example passwords: examples read like real use, and the `passwd` example rotates to the same password, so it checks the staging and publish path but not that the new password differs. Scenario 15 covers the differing-password case.
- Doc runner outside the numbered scenario loop vs a numbered script: it has its own loop and fixtures, and the slow-tier `# tier:` marker does not apply to it.
### Open questions
- None.

## Orchestrator decisions

- Phase 9 open question (checkin --prune of an already-finished checkout always exits 1): kept. The daemon keeps no record of what a finished checkout lost, so refusing is the fail-closed answer; a plain `lokr rm` covers the rare case.
- Phase 10 open question (otto ci keeps a second debug build in target/scenarios): kept. The doc's Runner section requires the separate CARGO_TARGET_DIR so the parallel `test` task's test-seams rebuild cannot swap binaries under a running scenario.
- Phase 2 notes were missing from 5ccc5d8: the `rails` hook denied the worker's `cat >>` append (voice.md gate) and the worker committed without retrying. Appended late in 74a0b4a. From Phase 6 on, every worker checked `git show --stat HEAD` for the notes file.

## Audit fixes (implementation audit round 2)

### Design decisions
- C7 (`crates/lokr/src/duration.rs` `checked`, `crates/lokr-daemon/src/checkout.rs` `Checkouts::duration`): the message is now exactly the doc's `bad duration "banana": use a number and a unit, like 30m, 2h or 1h 30m`. The phase 1 version used `with_context`, so `{err:#}` appended humantime's own text (`: expected number at 0`), the exact raw output C7 complained about. It is now `map_err` with no source, and the e2e asserts `expected number` is absent.
- C4 (`crates/lokr/src/bin/lokr.rs` `WatcherView::of`): the inactive watcher's `fix` now names the command the doc names, `systemctl --user restart lokr-daemon`. README, `help.rs` and the status skill match.

### Deviations
- C4 does not name the config path, where the doc says `fix the watch entry in <config>`. The CLI cannot know which config the daemon loaded: `lokr daemon install --config <path>` puts a different path in the unit. Naming it needs a new `StatusReport` field; a guessed default path would be wrong in exactly that case. The text says `the lokr config`.
- E6 (`lokr_core::runtime::check_socket_len`): the wording is `the socket path <sock> is N bytes, too long for a unix socket (the limit is 107); ...`, not the doc's `XDG_RUNTIME_DIR <dir> is too long for a unix socket: <sock> is N bytes, the limit is 107`. Same facts, and the criterion's substring `too long for a unix socket` matches. Undisclosed in the Phase 2 notes; recorded here.

### Tradeoffs
- None.

### Open questions
- None.

## Audit fixes (staff-engineer seat, Phases 6-9)

Each finding got a test first, run against 1dce925 to see it fail (or pass, for the two that are not bugs), then the fix. Each fix was then reverted on its own to see its tests fail again (the last column).

| # | Finding | Disposition | Test(s) | On 1dce925 | Fix reverted |
|---|---|---|---|---|---|
| 1 | P1 7/9: helper-named entry pruned from an untouched checkout | fixed | `an_entry_named_like_a_lokr_helper_is_not_lost_from_an_untouched_checkout` (daemon), `scan_lists_a_helper_named_file_the_archive_holds` (tree), e2e `checkin_prune_keeps_an_entry_moved_to_a_lokr_helper_name` | unit: `needs_key(id, true)` was true on an untouched checkout; e2e: `checkin --prune` exited 1 with `checkout <id> kept changing during checkin; it is kept` | all three fail |
| 2 | P1 9: deletion-only retry after `PublishedUncertain` skips the fsync | fixed | `a_deletion_only_retry_after_an_uncertain_prune_publish_confirms_durability_first` | the retry returned `CheckedIn` with 0 fsyncs (`left: 0, right: 1`) | fails |
| 3 | P1 8: stale unlock or probe caches the old key after `passwd` | fixed | `an_unlock_that_checked_the_old_password_before_passwd_does_not_cache_it`, `a_probe_that_opened_the_archive_before_passwd_does_not_cache_the_old_key`, `an_unlock_across_a_passwd_that_cached_nothing_does_not_cache_the_old_password`, keystore `key_version_moves_with_every_key_change_and_rekey` | `the stale unlock succeeded: Ok(())`; `the probe returned the old key` | unlock check off: both unlock tests fail; probe check off: the probe test fails; `rekeyed` call removed: the lock-during-passwd test fails |
| 4 | P1 8: watcher batch held forever after a rotation | fixed | `a_batch_that_failed_with_a_replaced_key_retries_when_the_key_changes`, inverted `no_key_holds_the_batch_until_the_key_changes` | `the held batch was not retried with the new key` | both fail |
| 5 | P2 9: plain-checkin hint names files lokr removed | fixed | `a_plain_checkin_after_lokr_unlinked_files_names_no_deleted_files`, render `deletions_lokr_cannot_tell_apart_name_nothing_and_say_why` | `CheckedIn { written: 1, deleted: {"d/b.txt"}, .. }`: `d/b.txt` was lokr's own keyless unlink | the daemon test fails |
| 6 | P2 9: deleted archived empty dir invisible to prune | won't fix | `prune_keeps_an_archived_empty_dir_removed_from_the_checkout` pins it | passes (confirms the finding as described) | n/a |
| 7 | Coverage 6: lock e2e cached the target first | test added | e2e `lock_of_an_uncached_archive_stops_a_sibling_probe` | passes (Phase 6's code was right; only the test was missing) | with `KeyStore::lock` marking only when a key was dropped, it fails (`ls a.7z` exits 0) |

### Design decisions
- Finding 1, `tree::scan(dir, archived)` (`crates/lokr-daemon/src/checkout/tree.rs`): a helper-named file (`is_lokr_internal`) is skipped only when the manifest does not hold its name. Extract, scan, `lost`, `unsaved` and `unlink_saved` now agree on what is in the checkout. Refusing reserved names on the write paths cannot close it alone: the daemon's `add` already skips helper-named sources (`add/plan.rs`), but `mv` and `merge` check only entry-name syntax, and any archive another tool wrote can hold `report.lokr-lock`. The scan seam covers all of them, archives that exist today included. A helper-named file the archive does not hold (a nested archive's temp file) is still skipped.
- Finding 2, manifest `publish-unconfirmed` (`checkout/manifest.rs`, `Checkouts::settle_locked`): set and saved with the error on `PublishedUncertain`, cleared after a write-back with no uncertain publish. While it is set, a settle runs `write_back` even with nothing to write or prune; an empty write-back is `confirm_unchanged`, the archive and dir fsync. `needs_key` returns true while it is set, so a cold-key checkin asks for the password instead of finishing unconfirmed. This covers every retry path (plain checkin, prune, expiry); keeping the pruned names in the manifest would have covered only a prune retry.
- Finding 3, a per-identity key version (`KeyStore::key_version`, `crates/lokr-daemon/src/keystore.rs`), bumped by every change to the identity's key (insert, a removal that removed something, `lock`, `lock_all`) and by `KeyStore::rekeyed`. `cache_new_key` calls `rekeyed` first, under the same mutex guard, whatever the publish outcome (cached, lock mark stands, uncertain). `custody::unlock` reads the version before checking the password and caches only if it is unchanged; otherwise it checks again against the archive now on disk (the old password then fails as a wrong password), up to `CHECK_ATTEMPTS` = 3. `resolve_key_with` checks the version beside the lock generation and retries on a change, which then finds `passwd`'s new key cached. `custody::unlock_with` is the test hook, the same shape as `resolve_key_with`.
- Finding 4, `Worker::held_version` (`watch/worker.rs`): the key version read right after the batch's key resolution. A tick skips a held batch only while the version is unchanged, so `passwd` caching the new key (or any unlock or probe insert) retries it once. A batch held for a reason other than the key retries at most once per key change, so it still cannot loop.
- Finding 5, `Settled::CheckedIn.deleted_unknown` and `OpResult::CheckedIn.deleted_unknown` (`lokr-ipc`): when the manifest has `lokr_unlinked` and files are missing, the settle names none. The manifest records that lokr unlinked files, not which, so lokr's removals and the user's deletions cannot be told apart. `checkin::render` prints `lokr removed unchanged files from this checkout itself, so it cannot tell which files you deleted; they are still in the archive (lokr ls <archive>)` and no `lokr rm` line. Under `--prune` the `check_prunable` refusal still comes first. The expiry log line says the same.
- Finding 6, won't fix. The checkout model tracks files both ways: an empty dir created in a checkout is not written back (Resolved Decision, asserted by scenario 7), and an archived empty dir removed from one is not pruned. It stays harmless: the dir holds no data, a dir with files under it is still pruned with them (`prune_removes_the_lost_names_with_the_edits`; `tree::lost` stands a gone dir for its subtree), and the failure keeps an entry, never removes one. Tracking dirs would add a second manifest map and its cases (a dir replaced by a file or a symlink) for an entry with no content. `lokr rm <archive> <dir>` removes it. README, `help.rs` and the checkout skill say so.
- Finding 7: the e2e runs nothing against `a.7z` before `lock a.7z`, as the spec's precondition says; `--password-stdin` with empty stdin is the spec's `</dev/null`.
- Published surfaces: README (`lokr checkin`), `help.rs` `CHECKIN_LONG` and `plugin/skills/checkout/SKILL.md` describe the `deleted_unknown` line and the empty-dir rule. The wire change (`deleted-unknown` on `checked-in`) changes both bins; the protocol is unreleased.

### Deviations
- Correction to Phase 8's Tradeoffs: "the next tick retries with the new key (the files stay pending)" was wrong at 1dce925. The failed add put the batch in `held`, and every tick skipped a held batch until a new file arrived or an unlock flushed it, so the plaintext stayed on disk with no end. Finding 4's key-version check makes the claim true.
- `no_key_holds_the_batch_until_a_flush` is inverted and renamed `no_key_holds_the_batch_until_the_key_changes`: it asserted that a key cached without a flush left the batch held, the behavior finding 4 removes.

### Tradeoffs
- Finding 4: release held batches on a key-version change vs `passwd` sending the watchers a `Flush` as `Unlock` does. A flush after the publish would also work, but the version covers every way the key changes (passwd, unlock, a probe) at the one place a held batch is skipped, and the worker test needs no daemon or thread.
- Finding 3: a per-identity version vs bumping the global lock generation on rekey. The generation alone fixes the probe and not the unlock, and an unrelated `lock` would make every in-flight unlock check again for nothing. The per-identity version fixes both, and only a change to that archive's key makes an unlock check twice.
- Finding 5: name none vs record the names lokr unlinked in the manifest and subtract them. Recording needs the names saved before each unlink and a second manifest set, for a hint. Naming none with the reason is fail-closed: no `lokr rm` line can name a file the user kept.

### Open questions
- None.
