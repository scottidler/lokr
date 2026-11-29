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
