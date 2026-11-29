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
