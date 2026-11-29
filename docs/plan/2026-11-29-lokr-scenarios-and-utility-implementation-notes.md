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
