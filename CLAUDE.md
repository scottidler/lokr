# lokr

Encrypted 7z locker: a CLI (`lokr`) plus a user daemon (`lokr-daemon`) over AES-256 7z archives. User-facing docs are `README.md`; the design is `docs/plan/2026-11-27-lokr.md`, and every deviation from it is in `docs/plan/2026-11-27-lokr-implementation-notes.md`.

## Quick reference

```bash
otto ci          # lint, check, test (the gate)
otto interop     # #[ignore] tests that shell out to system 7z 26.00
otto stress      # on demand only, runs for hours: #[ignore] stress suite in release, 30-min video (LOKR_STRESS_MIB=3584), daemon memory per step; never a routine or release step
otto install     # cargo install --path crates/lokr (both bins)
```

After an install: `systemctl --user restart lokr-daemon`. A restart drops every cached key, so the user has to `lokr unlock` again.

## Layout

| Crate | Role |
|---|---|
| `crates/lokr-ipc` | Wire types; one JSON object per line with `version` |
| `crates/lokr-core` | Archive engine over sevenz-rust2: write path, inventory gate, policy, names |
| `crates/lokr-daemon` | Socket server, KeyStore, add, checkouts, merge, watchers, hardening |
| `crates/lokr` | The two bins (`src/bin/lokr.rs`, `src/bin/lokr-daemon.rs`) and the e2e tests |

## Rules for changing it

- Crypto and keys live only in the daemon. Never add a direct mode to the CLI.
- Every write goes through `lokr_core::engine::write` and its inventory gate. No source is deleted unless the result is `Published`.
- Never log a password. `password_never_logged` greps the log files for the password bytes; keep it passing.
- Test seams (`LOKR_TEST_*`) compile only under the `test-seams` feature on `lokr-daemon`. Never reference them outside `#[cfg(feature = "test-seams")]`.
- E2E tests spawn a daemon against a temp `XDG_RUNTIME_DIR` and must own it through the `Daemon` drop guard in `crates/lokr/tests/common/mod.rs`. They run with `--test-threads=1`.
- The wire protocol is unreleased. A change to `lokr-ipc` changes both bins; bump `PROTOCOL_VERSION` once it ships.

## Published surfaces

A behavior change can touch four places. Grep all of them before a release:

1. CLI help (the clap structs in `crates/lokr/src/bin/lokr.rs` and `crates/lokr/src/bin/lokr-daemon.rs`)
2. `README.md`
3. `plugin/` (the Claude Code plugin: `plugin/skills/*/SKILL.md`)
4. `lokr.example.yml` (a unit test parses it)

```bash
rg -n '<old string>' crates/ README.md plugin/ lokr.example.yml
```

## Gotchas

- rust-analyzer showed stale dead-code and unresolved-import errors throughout the build. `otto ci` is the truth.
- `7z` is a test oracle only; lokr never calls it.
- `lokr` without a tty and without `--password-stdin` fails with `no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin` when the daemon lacks a key. That is expected in agent sessions; the user runs `lokr unlock` in a terminal.
