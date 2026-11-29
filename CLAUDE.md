# lokr

Encrypted 7z locker: a CLI (`lokr`) plus a user daemon (`lokr-daemon`) over AES-256 7z archives. User-facing docs are `README.md`. The designs are `docs/plan/2026-11-27-lokr.md` (the base), `docs/plan/2026-11-27-lokr-rm.md` (rm) and `docs/plan/2026-11-28-lokr-ease-of-use.md` (names, ls, get, checkout reuse, watch state, runtime-dir locks, errors, daemon install); every deviation from each is in its `-implementation-notes.md` beside it.

## Quick reference

```bash
otto ci          # lint, check, test (the gate)
otto interop     # #[ignore] tests that shell out to system 7z 26.00
otto scenarios   # bash scenario suite in crates/lokr/tests/scenarios against its own debug build, then docs.sh (the README and skill examples); `otto scenarios --slow` adds the slow tier; `otto ci` runs the fast tier
otto stress      # on demand only, runs for hours: #[ignore] stress suite in release, 30-min video (LOKR_STRESS_MIB=3584), daemon memory per step; never a routine or release step
otto install     # release build, install both bins to ~/.cargo/bin, restart lokr-daemon if it was running
```

`otto install` restarts a running daemon, which drops every cached key: the user has to `lokr unlock` again. The systemd user unit is written by `lokr daemon install` (rendered in `crates/lokr/src/service.rs`); there is no static unit file in the repo.

## Layout

| Crate | Role |
|---|---|
| `crates/lokr-ipc` | Wire types; one JSON object per line with `version` |
| `crates/lokr-core` | Archive engine over sevenz-rust2: write path, inventory gate, policy, names |
| `crates/lokr-daemon` | Socket server, KeyStore, add, checkouts, merge, watchers, hardening |
| `crates/lokr` | The two bins (`src/bin/lokr.rs`, `src/bin/lokr-daemon.rs`), `lokr daemon install`, and the e2e tests |

## Rules for changing it

- Crypto and keys live only in the daemon. Never add a direct mode to the CLI.
- Every write goes through `lokr_core::engine::write` and its inventory gate. No source is deleted unless the result is `Published`.
- Never log a password. `password_never_logged` greps the log files for the password bytes; keep it passing.
- Test seams (`LOKR_TEST_*`) compile only under the `test-seams` feature on `lokr-daemon`. Never reference them outside `#[cfg(feature = "test-seams")]`.
- E2E tests spawn a daemon against a temp `XDG_RUNTIME_DIR` and must own it through the `Daemon` drop guard in `crates/lokr/tests/common/mod.rs`. They run with `--test-threads=1`.
- The scenario suite in `crates/lokr/tests/scenarios` is the bar for done: user stories driven only through the `lokr` binary, on small files, one bash script each. The `NN-journey-*.sh` scripts also pin the exact lines a person reads. A user-visible feature gets a step in a scenario script, and that step must fail with the feature reverted.
- Nothing but the archive is written beside an archive. Archive locks live in `$XDG_RUNTIME_DIR/lokr/locks/` (`lokr_core::names::lock_path`); the engine takes the lock dir as a `LockDir` and never reads `XDG_RUNTIME_DIR` itself. Legacy `.lokr-lock` sidecars stay lokr-internal.
- Entry names come from the canonical path (`add/plan.rs`): a file is its file name, a directory its own name plus the paths under it. A cross-add clash keeps both unless the caller passes `ClashRule::Replace`; the watch never does.
- CLI errors go to stderr as `Error: {err:#}` and to the log as `{err:?}`. Never return a `Result` from `main`: that prints eyre's `Location:` block.
- The wire protocol is unreleased. A change to `lokr-ipc` changes both bins; bump `PROTOCOL_VERSION` once it ships.

## Published surfaces

A behavior change can touch four places. Grep all of them before a release:

1. CLI help: the clap structs in `crates/lokr/src/bin/lokr.rs` and `crates/lokr/src/bin/lokr-daemon.rs`, and the `--help` long text and examples in `crates/lokr/src/help.rs` (every subcommand has both)
2. `README.md`: a `### lokr <cmd>` section per subcommand under `## Commands`, plus the Recipes
3. `plugin/` (the Claude Code plugin: `plugin/skills/*/SKILL.md`, one skill per command except `unlock`, `checkin` and `daemon`, which ride `status` and `checkout`)
4. `lokr.example.yml` (a unit test parses it)
5. The examples: a fenced `bash example` block in `README.md` or a `SKILL.md` is run by `crates/lokr/tests/scenarios/docs.sh` inside `otto scenarios`; a plain `bash` fence is syntax and is not run. A new command needs a block in its README section and its skill

```bash
rg -n '<old string>' crates/ README.md plugin/ lokr.example.yml
```

## Gotchas

- rust-analyzer showed stale dead-code and unresolved-import errors throughout the build. `otto ci` is the truth.
- `7z` is a test oracle only; lokr never calls it.
- `lokr` without a tty and without `--password-stdin` fails with `no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin` when the daemon lacks a key. That is expected in agent sessions; the user runs `lokr unlock` in a terminal.
