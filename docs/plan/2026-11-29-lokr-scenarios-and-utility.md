# Design Document: lokr scenarios and utility

**Author:** Scott Idler
**Date:** 2026-11-29
**Status:** Implemented
**Review Passes Completed:** 5/5

## Summary

Two hands-on cycles found ergonomics problems after the code was green, and two first-cycle findings were dropped and came back. This doc does three things:

- It maps every finding from both shakedowns to a fix or a recorded won't-fix.
- It adds the four commands a typical user of encrypted files lacks: `mv`, `passwd`, `lock` and `checkin --prune`.
- It adds a suite of bash scenario scripts that drive the `lokr` binary through realistic tasks and prove byte-exact round trips.

## Problem Statement

### Background

- lokr is on branch `lokr`, HEAD baa5d76. It is unreleased and has no tags.
- Three designs are Implemented:
  - `docs/plan/2026-11-27-lokr.md`: the base
  - `docs/plan/2026-11-27-lokr-rm.md`: rm
  - `docs/plan/2026-11-28-lokr-ease-of-use.md`: names, `ls`, `get`, reuse, watch state, locks, errors, daemon install
- `main` holds only the initial commit (dfd9902, an ancestor of `lokr`). Every "Observed on main" line below was therefore run at baa5d76.
- `docs/shakedown-v0.1.0.md` was the first shakedown.
  - Its C3 (`~` left unexpanded in `status`) never made it into the ease-of-use doc, and is still open.
  - So did its Observation 1 (unlock of a missing archive takes one unconfirmed stdin line).
- `docs/shakedown-ease-of-use.md` was the second shakedown, plus a trial of human ergonomics. Findings E1-E6 and C1-C7 are all open at baa5d76.
- What Scott asked for, 2026-11-29:
  - "I can about the files input and output, the roundtrip ability of a file to maintain its integrity. and the utility of all of the subcommands/functions. are they useful for a typical user managing files that must be kept encrypted?"
  - Scripts "that run individual lokr subcommands in a particular order, passing files, paths, and pwds as needed", led by four scenarios:
    - watch, then merge in one command with no password when both archives share one
    - checkout with automatic cleanup
    - list
    - remove
  - "if its one planning doc, put everything in it".

### Problem

- **Thin integrity proof at the user level.** `crates/lokr/tests/journeys.rs` byte-checks `get` and one checkout round trip (journey 2), on small generated files. Merge and watch round trips, large or odd inputs, and whole-tree round trips have no byte check against the original files.
- **Findings get lost.** Nothing ties a shakedown finding to a fix, so findings drop out between cycles.
- **Common tasks lack a command.**
  - Renaming or moving an entry (the workaround is checkout, `mv`, checkin, `rm`).
  - Changing an archive's password.
  - Dropping a cached key before the daemon exits.
  - Making a deletion in a checkout reach the archive.
- **Rough output and errors:** E1-E6 and C1-C7 (see the Finding ledger).

### Goals

- **G1 Scenarios:** sixteen bash scripts under `crates/lokr/tests/scenarios/`. Each runs `lokr` subcommands in order, with realistic files, paths and stdin passwords. Each proves three things:
  - every file that goes in comes out byte-identical
  - no plaintext is left behind
  - entries a step does not touch keep their sha256
- **G2 Ledger:** every finding from both shakedown reports has a row here, either fixed-by-phase or won't-fix with a reason.
- **G3 Fixes:** E2, E3, E6 and C1-C7.
- **G4 Reversals:**
  - E1: show `~` paths
  - E4: `get` uses the `cp -r` layout
  - E5: stdin confirms a new password
- **G5 Commands:** `lokr mv`, `lokr passwd`, `lokr lock` and `lokr checkin --prune`.

### Non-Goals

- **Excluded:** a direct (no-daemon) mode. Crypto stays in the daemon (CLAUDE.md).
- **Excluded:** testing what the screen looks like. 2026-11-29 Scott: "i dont care what the user sees on screen".
  - Scenarios assert on files, hashes and exit codes.
  - Text is asserted only where a fix is about text (C1-C7, E2, E3, E6), or where a phase's own e2e test needs it.
- **Excluded:** skipping editor temp names on write-back. See Resolved Decisions.
- **Parked:** the deferred audit items (except checkin by archive across the unlock resend, which Phase 9 fixes) in `docs/plan/2026-11-28-lokr-ease-of-use-implementation-notes.md`. Revisit one if a scenario fails on it.
  - a vanished checkout stays tracked
  - startup recovery deletes a dir whose manifest is gone
  - the stamp is not carried after publish
  - `otto install` ignores `CARGO_TARGET_DIR`
  - the AC3 wording
  - the format of expiry times in the status JSON

## Proposed Solution

### Overview

| Phases | What they do |
|---|---|
| 1-2 | Text fixes and error fixes |
| 3-5 | The three reversals |
| 6-9 | The four new commands |
| 10 | The scenario suite |
| 11 | The published surfaces |

- The scenario suite comes last so that scenarios 14 and 15 exercise `mv`, `passwd` and `lock`.
- Every phase that changes user-visible behavior adds an e2e test that fails with the phase reverted. Phase 10 adds the scenario step on top of that.

### Finding ledger

| Source | Finding | Disposition |
|---|---|---|
| v0.1.0 cosmetic 1 | eyre `Location:` under errors | Fixed at baa5d76 (`crates/lokr/src/bin/lokr.rs:140-149`) |
| v0.1.0 cosmetic 2 | the no-tty error does not name `--password-stdin` | Fixed at baa5d76 (`crates/lokr/src/password.rs:76-83`) |
| v0.1.0 cosmetic 3 | an inactive watch shows `~/missing-dir` | Phase 1 (same as C3) |
| v0.1.0 obs 1 | unlock of a missing archive takes one unconfirmed line | Phase 3 (same as E5) |
| v0.1.0 obs 2 | an absolute path gives a deep tar-style name | Fixed at baa5d76 (ease-of-use G1) |
| v0.1.0 obs 3 | a `.lokr-lock` sits beside every archive | Fixed at baa5d76 (locks moved to the runtime dir) |
| v0.1.0 obs 4 | tty prompts untested | Covered by the ease-of-use shakedown's pty runs |
| v0.1.0 format | no `--format` | Fixed at baa5d76 (`ls`, `status`) |
| E1 | the full canonical path on every line | Phase 5 |
| E2 | `checkin bx.7z` says `malformed checkout id` | Phase 2 |
| E3 | an unmatched glob-shaped `rm` operand gets no `--glob` hint | Phase 2 |
| E4 | `get trip/x` writes `out/trip/x` | Phase 4 |
| E5 | stdin takes one unconfirmed line for a new archive | Phase 3 |
| E6 | a long `XDG_RUNTIME_DIR` gives a raw SUN_LEN error | Phase 2 |
| C1 | `1 files written back` | Phase 1 |
| C2 | a `KB` label on 1024 steps | Phase 1 |
| C3 | an inactive watcher's path shows `~` | Phase 1 |
| C4 | an inactive watcher's `fix:` holds a reason (KeyError too) | Phase 2 |
| C5 | the checkout hint names `checkin <id>` | Phase 1 |
| C6 | `--password-stdin` shows on `daemon` subcommand help | Phase 1 |
| C7 | `--for banana` prints raw humantime text | Phase 1 |
| ease-of-use note | `ls` YAML takes 3 lines per entry | Won't fix: the house format rule (YAML on a tty, JSON when piped) |
| ease-of-use note | `daemon status` under a fake runtime dir says the bus is unreachable | Won't fix: correct, since no user bus exists there |

### Architecture

No new crate and no new process.

- **`lokr-ipc`:**
  - new `Request` variants: `Move`, `Passwd`, `Lock` and `Ready` (resolve a key without an operation, for `passwd`'s password order)
  - `Checkin` gains `prune: bool`
  - new `OpResult` variants: `Moved`, `Rekeyed` and `Locked`; `CheckedIn` gains `deleted` and `pruned`
  - an `is_checkout_id` helper
- **`lokr-core`:**
  - `engine::write`: `WriteSpec` gains a rename map
  - `engine::rekey`: new
  - `engine::get`: takes `(entry name, relative target)` pairs
  - `runtime::check_socket_len`: new
  - `display::shown`: new
- **`lokr-daemon`:**
  - `KeyStore::remove`, a per-identity `locked` mark, and a generation counter that `resolve_key` re-checks before it inserts a probed key
  - the checkout manifest gains `archive_stamp` and `lokr_unlinked`
  - handlers for `Move`, `Passwd` and `Lock`, plus prune in checkin settlement
  - `NoMatch.glob_hint`
  - `shown()` in daemon-built messages
- **`lokr`:**
  - clap structs, client calls and output
  - stdin confirmation in `StdinPasswords`
  - the scenario suite and its otto task

### Data Model

- **`WriteSpec.rename: BTreeMap<String, String>`** maps old name to new name.
  - Raw-copied entries are renamed through `push_raw_block`'s rename closure (`sevenz-rust2` `writer.rs:298-304`). `crates/lokr-core/src/engine/write.rs:408` already passes one, for the `hooks.raw_name` test seam.
  - Decoded survivors and no-data entries are renamed too.
  - The inventory gate's expected inventory is keyed on the new names.
  - Each expected entry also carries its source position: the block index and the ordinal inside the block. It is read from the source header, independently of the rename closure, and the gate checks it. Today's gate checks name, kind, size, CRC32 and block only (`crates/lokr-core/src/engine/inventory.rs:157-199`), so two equal-size, equal-CRC entries in one solid block could swap names unnoticed.
  - A rename never decodes a block.
- **`Request::Move { archive, from: Vec<String>, to: String }`** follows `mv` semantics:
  - If `to` ends in `/` or names an existing dir entry, each `from` moves into it under its last segment.
  - Otherwise exactly one `from` is allowed, and it is renamed to `to`.
  - A dir moves with its subtree. Missing parent dirs are created as dir entries.
  - Refused before any write: a target that already exists, `from == to`, or a dir moved into itself.
- **`Request::Ready { archive }`** returns `OpResult::Ready`, or `NeedPassword` through the usual loop. `passwd` sends it first.
- **`Request::Passwd { archive, new_password: Zeroizing<String> }`.**
  - `Debug` redacts the password, following `crates/lokr-ipc/src/lib.rs:85-92`.
  - Sent only after `Ready` succeeded. If the daemon answers `NeedPassword` anyway (a `lock` raced it), the CLI exits 1 with `the key for <archive> was dropped; run lokr passwd again`, and never resends the new password.
- **`Request::Lock { archive: Option<String>, all: bool }`.** Exactly one of the two is set.
- **KeyStore lock state:**
  - `locked: HashSet<PathBuf>`: identities that `lock` marked. `resolve_key` never probes a marked identity. Only `unlock <archive>` clears the mark. The marks live in memory, like the keys, so a restart clears both.
  - `generation: u64`: bumped by every `lock`. `resolve_key` reads it before probing and inserts a probed key only if the generation is unchanged and the identity is unmarked, under the mutex.
- **`Request::Checkin { id_or_archive, prune: bool }`.** The daemon resolves `id_or_archive` to one checkout id before the password exchange, and the resend carries that id. This fixes the deferred "checkin by archive across the unlock resend" item for this path.
- **Checkout manifest** (`crates/lokr-daemon/src/checkout/manifest.rs:30-45`, `deny_unknown_fields`) gains:
  - `archive_stamp`: the archive's `(dev, ino, size, mtime_ns)` at extract. Immutable through reuse and expiry extension. Every lokr write publishes by rename, so any change to the archive changes the stamp.
  - `lokr_unlinked: bool`: set and persisted before lokr itself removes any file from the checkout dir (keyless expiry cleanup, `checkout/expiry.rs:51-83`). Never cleared.
- **`OpResult::CheckedIn`** gains:
  - `archive: String`: so a checkin by id can print the `lokr rm <archive>` hint
  - `deleted: Vec<String>`: manifest entries whose files are gone from the checkout, cut to a byte budget with `more: M`, like `remove.rs`'s preview
  - `pruned: usize`
- **`OpResult::Moved`** uses the same byte-budgeted preview, so a large `mv` stays under the client's 1 MiB reply limit.
- **`NoMatch.glob_hint: bool`.** Set only for `rm`, when the operand is literal and contains `*`, `?` or `[`.

### API Design

- **`lokr mv <ARCHIVE> <FROM>... <TO>`**
  - Prints `moved N`, then one `  <old> -> <new>` line per entry.
  - Refused while the archive has a live checkout, the same rule as `rm`.
- **`lokr passwd <ARCHIVE>`**
  - It sends `Ready` first. If no key is cached, that asks for the current password.
  - Then it asks for the new password twice: on a tty, or as two lines on stdin. The stdin order is therefore old (only when not cached), new, new.
  - It re-encrypts every block, keeping the source block boundaries: one output block per source block.
  - The gate checks the result against the sha256 inventory taken while decoding the source, before publish. A staged file that changed is refused, and the old archive survives.
  - It caches the new key for this archive only, and only after the result is `Published`.
  - Refused while the archive has a live checkout.
  - Refused with `not enough space in <runtime dir>` when `statvfs` free space is below the unpacked size.
  - Prints `changed the password of <archive>`.
- **`lokr lock <ARCHIVE>` | `lokr lock --all`**
  - `lock <ARCHIVE>` drops that archive's cached key, if any, and marks the identity locked. Archives that share its password keep their keys, so their watchers and checkouts are untouched.
    - Reason for the mark: the probe in `crates/lokr-daemon/src/custody.rs` `resolve_key` would otherwise re-open the archive with a sibling's key on the next op. This holds even when the target had no key cached.
  - `lock --all` drops every key and marks every identity it dropped.
  - Prints `locked <archive>` per archive. `lock --all` with nothing cached prints `nothing to lock` and exits 0.
  - A watcher or checkout on a locked archive goes to `waiting for key`, as at a restart.
- **`lokr checkin [--prune] <ID|ARCHIVE>`**
  - **Without `--prune`:** writes back as today. If the checkout lost entries, it then prints:
    - `N deleted in the checkout are still in the archive:`
    - the names
    - the `lokr rm <archive> <names>` line
  - **With `--prune`:**
    - also removes those entries in the same write (`WriteSpec.remove` plus the adds)
    - only if both hold, checked under the archive write lock:
      - the archive's current stamp equals the manifest's `archive_stamp`
      - the manifest's `lokr_unlinked` is false, so every missing file was removed by the user, not by lokr
    - otherwise it exits 1 with `<archive> changed since the checkout; pruned nothing`, or `lokr removed files from this checkout itself; pruned nothing`, and writes nothing back
    - a deletion-only checkout still writes: the engine's no-op branch (`crates/lokr-core/src/engine/write_back.rs:172`) checks `spec.remove` as well as `spec.add`
  - Expiry and SIGTERM never prune.
- **`lokr get`, `cp -r` layout**
  - Each operand's last segment becomes the root under `-o`:

    | Operand | Written to |
    |---|---|
    | `trip/x.jpg` | `out/x.jpg` |
    | `trip/sub` | `out/sub/...` |
    | `trip` | `out/trip/...` |

  - Refused before any write: two operands that land on one target.
  - The watched-dir check uses the new target's parent.
- **`--password-stdin` on create**
  - Reads a second line and refuses a mismatch with `passwords do not match`. It applies to:
    - `add` that creates an archive
    - `unlock` of a missing archive
    - `passwd`'s new password
  - `unlock` of a missing archive prints `unlocked <archive> (new: the first add creates it with this password)`.
- **Path display (E1)**
  - `lokr_core::display::shown(path)` collapses a `$HOME` prefix to `~`. Any other path prints canonical.
  - Used for every archive path in CLI lines and in daemon-built messages.
  - These stay canonical, for scripts:
    - JSON fields (`ls`, `status --format json`)
    - `checkout`'s stdout dir
- **Text fixes**

  | Finding | Fix |
  |---|---|
  | C1 | `1 file written back` |
  | C2 | `KiB`/`MiB`/`GiB`/`TiB` |
  | C3 | the inactive watcher path goes through `expand_home` |
  | C4 | `WatcherView` gains `reason`; `fix` holds an action: `fix the watch entry in <config>, then systemctl --user restart lokr-daemon` |
  | C5 | the hint names `lokr checkin <archive>` |
  | C6 | `--password-stdin` drops `global = true` and stays top-level only; `--config` stays global |
  | C7 | `bad duration "banana": use a number and a unit, like 30m, 2h or 1h 30m`, parsed in the CLI before any password round trip |

- **Error fixes**

  | Finding | Fix |
  |---|---|
  | E2 | a `checkin` operand that is neither a file nor 8 hex digits gets `no archive at <shown path>` |
  | E3 | appends `; pass --glob to match it as a pattern` |
  | E6 | `XDG_RUNTIME_DIR <dir> is too long for a unix socket: <sock> is N bytes, the limit is 107`, checked in both bins before connect and bind |

### Scenario suite

- **Layout**
  - `crates/lokr/tests/scenarios/lib.sh`: shared helpers
  - `crates/lokr/tests/scenarios/NN-name.sh`: one scenario per file
  - Cargo ignores the directory, because it is not a test target. `shellcheck` and `whitespace -r` lint it.
- **Runner: the `otto scenarios` task**
  - Runs `cargo build --locked` with its own `CARGO_TARGET_DIR=<target_directory>/scenarios`. Reason: the parallel `test` task runs `cargo test --all-features -p lokr` (`.otto.yml:68-72`), which rebuilds `target/debug/lokr{,-daemon}` with `test-seams` on, while a scenario could be running them.
  - Exports `LOKR_BIN_DIR=<target_directory>/scenarios/debug`.
  - Runs each fast-tier script in order and stops at the first failure.
  - With `--slow`, it also runs the scripts marked `# tier: slow`.
  - Fails loudly if `jq` is missing.
  - `otto ci` gains `scenarios`, fast tier, in `before:`.
- **`lib.sh` sandbox**
  - Every script sets `set -euo pipefail`.
  - `sandbox`:
    - creates `W=$(mktemp -d /tmp/lokr-sc.XXXXXX)`
    - points `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_RUNTIME_DIR` (mode 0700) under it
    - asserts the socket path is under 108 bytes
    - `cd "$W"`, so relative paths and the `./lokr.yml` config fallback never reach the caller's directory
  - Every `lokr` call runs under `timeout 30`, because the client has no read timeout (`crates/lokr/src/client.rs:64-67`).
  - A call that must not prompt uses `--password-stdin </dev/null`. A redirect alone still reaches the tty path.
  - `start_daemon` starts the daemon, then polls `lokr status` with a 10s deadline.
  - `stop_daemon` sends SIGTERM and waits up to 10s, then sends SIGKILL and reaps.
  - A `trap` on EXIT stops the daemon and removes `W`.
- **`lib.sh` assertions**
  - `eq LABEL WANT GOT`
  - `hash_tree DIR`: prints sorted `relpath kind sha256` lines, so dirs (empty ones included) are compared too
  - `same_tree A B`
  - `assert_ls ARCHIVE EXPECTED`: compares `ls --format json` names, kinds and sizes with an expected set. Every scenario calls it after each change.
  - `no_plaintext`, which checks:
    - `$XDG_RUNTIME_DIR/lokr/checkouts` and `$XDG_RUNTIME_DIR/lokr/merge` hold no files
    - no file under `W` matches `*.lokr-tmp-*` or `*.lokr-del-*`, which covers the leading-dot temp beside an archive (`.box.7z.lokr-tmp-N`) and the delete staging beside an input (`crates/lokr-core/src/names.rs`)
    - the source paths of every add are gone
    - no fixture password appears in `$XDG_DATA_HOME/lokr/logs/*`
  - `wait_for LABEL SECONDS CMD`: polls observable state until a deadline, then fails with the label. No bare sleeps.
- **`lib.sh` fixtures**
  - `pw` prints the password lines for stdin. Passwords never go in argv.
  - Fixtures are generated from fixed seeds.
  - Every fixture is hashed before the first `lokr` call.
- **Scenarios.** All are fast tier except 8 and 16.
  1. **Download, watch, merge** (Scott's scenario 1)
     - Config: watch `~/dl` for `*.pdf` into `archive.7z`, with `debounce: 1s`.
     - Seed `vault.7z` with `add`, using password P.
     - Restart the daemon. Then `unlock ~/dl/archive.7z` with P: two lines, since the archive is new.
     - Write five PDFs as `.part` files, then rename each one.
     - Wait until `~/dl` holds only `archive.7z`.
     - Run `lokr merge ~/dl/archive.7z ~/vault.7z` with stdin from `/dev/null`: exit 0.
     - `get` all six entries from `vault.7z`: every hash matches, and the seeded entry is unchanged.
     - After another restart, the same merge with one stdin line exits 0.
  2. **Checkout with automatic cleanup** (Scott's scenario 2)
     - `checkout box.7z --for 10s`. Edit one file and add one at once. The expiry clock starts before extraction, so 10s leaves room on a slow runner.
     - Wait up to 30s until the dir is gone. `get` shows the edit and the new file. `no_plaintext` passes.
     - Second run: checkout, edit, then `checkin box.7z`. Same result, and the dir is gone at once.
  3. **List** (Scott's scenario 3): a self-contained run of add, watch, merge, checkout and rm, with `assert_ls` after each step. Every other scenario also calls `assert_ls` after each change.
  4. **Remove** (Scott's scenario 4)
     - `rm` one file, then a dir, then `--glob 'logs/*.log'`.
     - Removed names are absent from `ls`, and `get` of a removed name exits 1.
     - Every other entry keeps its hash.
  5. **Tax year**
     - `add taxes.7z ~/taxes/2025`. The source dir is gone.
     - `get -o out taxes.7z 2025/w2.pdf` writes `out/w2.pdf`, byte-identical.
  6. **Photo library**
     - 300 photos of a few KiB each in nested dirs, including two `IMG_0001.jpg` files in different dirs.
     - `get` of the root dir, then `same_tree` against the original snapshot.
  7. **Odd inputs**
     - An empty file, an empty dir, and names with spaces and unicode, round-tripped through `add` and `get`.
     - A file named `-x.txt` is added as `./-x.txt`.
     - A new empty dir created in a checkout is not written back. That is a won't-fix, asserted here.
  8. **Large file** (slow): one 1.1 GiB file, added and retrieved with the same hash.
  9. **Twelve monthly adds:** after each add, the earlier statements keep their hashes.
  10. **Duplicate and changed adds**
      - The same file again gives `unchanged`, and the source is removed.
      - Changed content with the same name, from another dir, keeps both entries (`<stem>.lokr-<8hex><.ext>`). Both hashes are retrievable.
      - With `--replace`, the new bytes win.
  11. **Checkout edit, new and delete**
      - Plain `checkin` keeps the deleted entry and lists it.
      - A second run with `checkin --prune` removes it.
      - A third run changes the archive with `add` during the checkout. `checkin --prune` then exits 1 and the archive's sha256 is unchanged.
  12. **Editor saves**
      - In a checkout, write `x.tmp`, then `mv x.tmp report.ods`: an atomic save.
      - Also write a vim-style `report.ods~`, then delete it before checkin.
      - After checkin, `report.ods` has the final bytes, and no temp name is in `ls`.
  13. **Merge with different passwords and a clash**
      - Merge `old.7z` (password Q) into `vault.7z` (password P), with stdin giving both.
      - A same-named entry with different content is kept as `.lokr-<8hex>`.
      - Every source file is retrievable from `vault.7z`.
  14. **Reorganize**
      - `mv vault.7z scans/ documents/`, then `mv vault.7z a.pdf b.pdf` (a rename).
      - Hashes are unchanged under the new names. The old names are absent.
  15. **Wrong password and rotation**
      - A wrong password exits 1 and changes nothing.
      - Restart the daemon, so no key is cached. `passwd vault.7z`, fed old, new, new on stdin, succeeds.
      - `lock vault.7z`. Then `ls` with the old password fails, and with the new password succeeds.
      - Every hash is unchanged.
  16. **7z interop** (slow): `7z x` of `vault.7z`, with the password fed on 7z's stdin as `crates/lokr-core/tests/interop.rs` does (never `-p<P>` in argv), gives files whose hashes equal the originals.

### Implementation Plan

#### Phase 1: Text fixes (C1, C2, C3, C5, C6, C7)
**Model:** sonnet
- C1: plural at `crates/lokr/src/bin/lokr.rs:340`.
- C2: units at `crates/lokr/src/output.rs:40`. Update the `output.rs` tests and `crates/lokr/tests/ls.rs`.
- C3: the path at `crates/lokr-daemon/src/watch.rs:278` goes through `expand_home`.
- C5: `durability_line` (`lokr.rs:295-299`) takes the shown archive and names `lokr checkin <archive>`.
- C6: `lokr.rs:30-32` drops `global = true`.
- C7: the message at `crates/lokr-daemon/src/checkout.rs:202`. The CLI parses `--for` before sending.
- **Success criteria:**
  - `target/debug/lokr daemon install --help | grep -c password-stdin` prints `0`.
    - Observed on main (lokr@baa5d76): `1` (release build at baa5d76). Built by Phase 1.
  - `rg -n '"KB"' crates/lokr/src` prints nothing.
    - Observed on main (lokr@baa5d76): `crates/lokr/src/output.rs:40:    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];`. Built by Phase 1.
  - `cargo test -p lokr --test checkout` passes, asserting `1 file written back`.
    - Observed on main (lokr@baa5d76): `println!("checked in {id}: {written} files written back")` at `lokr.rs:340`. The tests assert `1 files` (`crates/lokr/tests/checkout.rs:363,539,561`). Built by Phase 1.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Tests assert C3 (inactive watcher path expanded), C5 (hint names `lokr checkin <archive>`) and C7 (`like 30m`) directly.
    - `output.rs` tests assert `1024` bytes shows `1.00 KiB`, and an `ls --format json` test asserts `size` stays in bytes.
    - An e2e test asserts `lokr add --password-stdin ...` (flag after the subcommand) exits 2 with a clap usage error, the decided behavior once `global` is dropped.
    - Journey 1's `: 1 files written back` assertion (`crates/lokr/tests/journeys.rs:157`) changes in this phase's commit.
    - Observed on main (lokr@baa5d76): `journeys.rs:157` asserts `": 1 files written back"`; `--password-stdin` is `global = true` (`lokr.rs:30-32`). Built by Phase 1.

#### Phase 2: Error fixes (E2, E3, E6, C4)
**Model:** sonnet
- E2: `lokr_ipc::is_checkout_id`. `cmd_checkin` (`lokr.rs:331-336`) returns `no archive at` for an operand that is neither a file nor an id.
- E3: `NoMatch.glob_hint` (`crates/lokr-daemon/src/select.rs:48-56,157-165`), set by `rm` only. `get` shares this code and has no `--glob`.
- E6: `runtime::check_socket_len`, called from `lokr.rs:534-537` and from the daemon bind (`crates/lokr-daemon/src/instance.rs:105`).
- C4: `WatcherView.reason`, plus an action in `fix` for Inactive and KeyError (`lokr.rs:591-592`). Update `README.md`'s status table.
- **Success criteria:**
  - An e2e test runs `lokr checkin bx.7z` with no such file. It exits 1, and stderr contains `no archive at`.
    - Observed on main (lokr@baa5d76): `Error: malformed checkout id "bx.7z"` (docs/shakedown-ease-of-use.md, E2). Built by Phase 2.
  - An e2e test runs `lokr rm box.7z 'trip/*.png'` with no match. Stderr ends with `pass --glob to match it as a pattern`. The same operand to `get` gets no `--glob` in stderr.
    - Observed on main (lokr@baa5d76): `Error: trip/*.png matches no entry in <archive>`, with no hint (shakedown E3). Built by Phase 2.
  - A `runtime.rs` unit test sets a 120-byte `XDG_RUNTIME_DIR`. The error contains `too long for a unix socket`.
    - Observed on main (lokr@baa5d76): `path must be shorter than SUN_LEN` (shakedown E6). Built by Phase 2.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Tests assert `reason` and a cause-matched `fix` for both watcher states. A key error unrelated to the watch config (`crates/lokr-daemon/src/watch/worker.rs:252`) gets a fix about the key, not the config.
    - Both bins are tested with socket paths of exactly 107 and 108 bytes: 107 works, 108 is refused with the E6 message.
    - The daemon checks the socket length before startup recovery and watcher startup, which run before bind today (`crates/lokr-daemon/src/lib.rs:69`). A test asserts a too-long runtime dir leaves the checkouts dir untouched.
    - Observed on main (lokr@baa5d76): recovery and watchers start before bind (`lib.rs:69`); no length check exists. Built by Phase 2.

#### Phase 3: Stdin confirms a new password (E5)
**Model:** sonnet
- `StdinPasswords::password` (`crates/lokr/src/password.rs:43-72`): when `create` is set, read a second line and refuse a mismatch.
- `unlock` of a missing archive prints the `(new: ...)` wording (`lokr.rs:226-231`).
- Update every e2e create through stdin:
  - the `line()` helpers in `ls.rs`, `get.rs`, `remove.rs`, `lifecycle.rs` and `stress.rs`
  - `add.rs`, custody and journeys
  - the unit test at `password.rs:131-136`
- **Success criteria:**
  - An e2e test runs `printf 'a\nb\n' | lokr --password-stdin add m.7z m.txt`. It exits 1, stderr contains `passwords do not match`, `m.txt` exists, and `m.7z` does not.
    - Observed on main (lokr@baa5d76): one line is read and the second ignored. The archive is created and the source deleted (shakedown E5). Built by Phase 3.
  - An e2e test runs the same with `printf 'a\na\n'`. It exits 0, and `m.txt` is gone.
    - Observed on main (lokr@baa5d76): a single line already succeeds, so the two-line form is untested there. Built by Phase 3.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Stdin ends after the first line of a create: exit 1, `passwords do not match` or `no confirmation line`, nothing written.
    - `unlock` of a missing archive with two matching lines prints the `(new: ...)` line; with one line it exits 1.
    - An existing archive still takes one line for `unlock`, `ls`, `get` and `checkout`.
    - A merge needing two different passwords reads them from stdin in the order SRC, DST, and both reach the right prompt.
    - The watch test helper's one-line unlock of a new archive (`crates/lokr/tests/watch.rs:72-76`) moves to two lines in this commit.
    - Observed on main (lokr@baa5d76): `watch.rs:72-76` unlocks with `format!("{PASSWORD}\n")`, one line. Built by Phase 3.

#### Phase 4: `get` uses the `cp -r` layout (E4)
**Model:** opus
- `select.rs` returns `(entry name, relative target)` pairs, with the operand's last segment as the root.
- `crates/lokr-core/src/engine/get.rs`: `check_targets` and `write_chosen` take the target. A collision between operands is refused before any write.
- `crates/lokr-daemon/src/get.rs`: `check_unwatched` uses the target's parent.
- Update:
  - the `lokr-ipc` doc comment (`lib.rs:65-73`)
  - `crates/lokr/tests/get.rs:157-175,212`
  - `engine/get/tests.rs:76-96,162-172`
- **Success criteria:**
  - An e2e test runs `lokr get -o out box.7z trip/x.jpg`. It writes `out/x.jpg` with the original hash, and `out/trip` does not exist.
    - Observed on main (lokr@baa5d76): writes `out/trip/x.jpg` (shakedown E4). Built by Phase 4.
  - An e2e test runs `lokr get -o out box.7z a/IMG_0001.jpg b/IMG_0001.jpg`. It exits 1, and `out` stays empty.
    - Observed on main (lokr@baa5d76): both files land at distinct paths (`out/a/...`, `out/b/...`), so nothing collides. Built by Phase 4.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Tests for: a dir operand and its implicit parents, overlapping operands (`trip` and `trip/x.jpg`), a file sitting where a target's parent dir goes, a watched destination refused under the new target names, and rollback removing only the mapped targets it created.
    - Selection keeps which operand each entry came from. Today it unions the source names and loses that (`select.rs:139`).
    - Observed on main (lokr@baa5d76): `select.rs:139` returns a union of names; rollback at `engine/get.rs:91` works on entry names. Built by Phase 4.

#### Phase 5: `~` paths everywhere (E1)
**Model:** opus
- Add `lokr_core::display::shown`. Replace the canonical display at:
  - `lokr.rs`: lines 229-231, 266, 318-321, 368-379, 407, 485 and 589
  - daemon messages: `select.rs:50` and `crates/lokr-daemon/src/server.rs:307,342-352,646`
- JSON fields and checkout's stdout stay canonical.
- `crates/lokr/tests/common/mod.rs` `Env::command` sets `HOME` to the test root. A `shown()` test helper builds the expected strings, for about 41 assertion lines.
- **Success criteria:**
  - A journey asserts that the `add` result line names the archive as `~/box.7z`.
    - Observed on main (lokr@baa5d76): the line names the full canonical path. Some `status` lines run past 250 characters (shakedown E1). Built by Phase 5.
  - An e2e test asserts that `lokr status --format json`'s `unlocked[]` holds the canonical path, with no `~`.
    - Observed on main (lokr@baa5d76): canonical at baa5d76 (ease-of-use G7). Phase 5 must keep it that way.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Tests for: a daemon-built error showing `~/`, YAML `status` showing `~/`, JSON checkout and watcher fields staying canonical, checkout stdout staying canonical, and a sibling path that only starts with the `$HOME` string (`/home/u2` when `HOME=/home/u`) staying unchanged.
    - The wire carries the canonical identity. `cmd_unlock` (`lokr.rs:224`) stops sending the string it prints.
    - Observed on main (lokr@baa5d76): `cmd_unlock` sends and prints the same string (`lokr.rs:224`). Built by Phase 5.

#### Phase 6: `lokr lock`
**Model:** opus
- In `crates/lokr-daemon/src/keystore.rs`: `KeyStore::remove`, the `locked` set, the `generation` counter.
- `resolve_key` (`custody.rs:89-101`) skips marked identities and re-checks generation and mark under the mutex before inserting a probed key. `unlock` clears the mark.
- The `Request::Lock` handler, and CLI `lock <ARCHIVE> | --all`.
- **Success criteria:**
  - An e2e test: `a.7z` and `b.7z` share a password and only `b.7z` is unlocked, then `lock a.7z`. `ls a.7z` with `--password-stdin </dev/null` exits 1, and `ls b.7z` the same way exits 0.
    - Observed on main (lokr@baa5d76): `lokr --help | grep -E '^  (mv|lock|passwd) '` prints nothing, exit 1. Built by Phase 6.
  - A daemon unit test, with a new `test-seams` hook holding a `resolve_key` probe mid-flight while `lock` runs: the probe returns `NeedPassword`, and the store holds no key for the identity afterwards.
    - Observed on main (lokr@baa5d76): `keystore.rs` has no `remove`. Its `pub fn` list is `insert`, `key`, `has_key`, `unlocked` and `distinct_passwords`. Built by Phase 6.
  - An e2e test runs `lock --all`. `status --format json` then shows the watcher state `waiting for key`.
    - Observed on main (lokr@baa5d76): no `lock` subcommand. Built by Phase 6.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Archives with different passwords are untouched by `lock` of one.
    - `lock` twice on the same archive exits 0 both times.
    - The watcher's `waiting for key` state is awaited with a deadline, since `status` reports the worker's last published state (`watch.rs:280`).
    - Observed on main (lokr@baa5d76): `status` returns the last published watcher state (`watch.rs:280`). Built by Phase 6.

#### Phase 7: `lokr mv`
**Model:** opus
- `WriteSpec.rename`, applied to raw, decoded and no-data entries. The expected inventory keys on the new names, and `validate_spec` sees post-rename names.
- The expected inventory gains each entry's source position (block index, ordinal in block), and `inventory::verify` checks it.
- The `Request::Move` handler follows the `rm` shape: live-checkout refusal, under the archive lock.
- CLI `mv`.
- **Success criteria:**
  - An engine test renames one entry in a multi-block archive. It reports `source_blocks_decoded == 0`, and every entry's bytes are unchanged under its new name.
    - Observed on main (lokr@baa5d76): Phase 7 builds `WriteSpec.rename`. Today `swapped_raw_names_not_published` (`engine/tests.rs:267`) proves the gate binds names to content with differing CRCs.
  - An engine test puts two entries of equal size and equal CRC32 in one solid block, then swaps their names through the `hooks.raw_name` seam. The result is not `Published`.
    - Observed on main (lokr@baa5d76): the gate checks name, kind, size, CRC32 and block only (`inventory.rs:157-199`), so this swap would pass. Built by Phase 7.
  - An e2e test runs `lokr mv box.7z trip/a.jpg 2024/`.
    - `ls --format json` then lists `2024/a.jpg` and not `trip/a.jpg`.
    - `get` returns the original hash.
    - Observed on main (lokr@baa5d76): no `mv` subcommand (the `--help` check under Phase 6). Built by Phase 7.
  - An e2e test runs `mv` onto an existing name. It exits 1, and the archive's sha256 is unchanged.
    - Observed on main (lokr@baa5d76): no `mv` subcommand. Built by Phase 7.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Tests for: explicit and implicit dir entries, empty files and empty dirs, two sources landing on one target, overlapping sources (`a` and `a/b`), moving a dir into its own subtree, and refusal while a live checkout exists.
    - A trailing `/` on `TO` is read before entry-name normalization, which strips it today (`normalize_entry_name("a//b/")` gives `a/b`, `crates/lokr-core/src/entry.rs:58`).
    - Observed on main (lokr@baa5d76): `entry.rs` test asserts `normalize_entry_name("a//b/") == "a/b"`. Built by Phase 7.

#### Phase 8: `lokr passwd`
**Model:** opus
- `Request::Ready` and its handler, and the CLI order: `Ready`, then prompt new twice, then `Passwd`.
- `engine::rekey`:
  - decode each source block, hashing every entry (sha256) while decoding, and stage it to tmpfs as `EntrySource::Staged`, the way merge does, never buffering the whole archive in RAM
  - encode under the new key, one output block per source block
  - run the inventory gate against the decode-time sha256 inventory, before publish (merge checks only after publish, `engine/merge.rs:223-233`, which is safe there because its source survives)
  - publish with the stamp check
- A `statvfs` check before staging. Its error names the free space and the size needed.
- Cache the new key only after `Published`.
- Replace only this archive's key in the KeyStore, under the archive lock. A watcher on this archive reads the new key on its next batch, because it resolves the key per batch.
- Refuse while a live checkout exists.
- `Debug` redacts the new password. Extend `password_never_logged` to cover it.
- **Success criteria:**
  - An e2e test under `otto interop` runs `passwd`. Then `7z t -p<new> vault.7z` reports `Everything is Ok`, and `7z t -p<old>` fails.
    - Observed on main (lokr@baa5d76): no `passwd` subcommand. Built by Phase 8.
  - An engine test changes one staged file through a new `test-seams` hook between staging and encode. `rekey` returns an error, the archive's sha256 is unchanged, and it still opens with the old password.
    - Observed on main (lokr@baa5d76): no `rekey`. Built by Phase 8.
  - An e2e test on a cold cache feeds stdin `old\nnew\nnew\n` to `lokr --password-stdin passwd vault.7z`. It exits 0, and `ls` with `new` succeeds.
    - Observed on main (lokr@baa5d76): no `passwd` subcommand. Built by Phase 8.
  - `cargo test -p lokr --test custody password_never_logged` passes, with the new password in the checked set.
    - Observed on main (lokr@baa5d76): the test passes in `otto ci` at baa5d76, without the new password. Built by Phase 8.

  - Codex's additions (approved by Scott, 2026-11-29):
    - After rotation, the full inventory (names, kinds, sizes) and every entry's bytes equal the originals, compared by lokr `get`, not only `7z t`.
    - Tests for: `statvfs` refusal (via a small tmpfs or a seam), daemon memory staying under the bound on a 64 MiB archive, the cache holding the old key after a failed publish, and the old archive surviving a publish failure.
    - `otto interop` runs the CLI interop test too. Today it runs only `cargo test -p lokr-core --test interop` (`.otto.yml:281-285`).
    - Observed on main (lokr@baa5d76): `.otto.yml` `interop` runs only the `lokr-core` interop target. Built by Phase 8.

#### Phase 9: `checkin --prune` and the deleted-names hint
**Model:** opus
- Manifest fields `archive_stamp` (written at extract, kept through reuse and extension) and `lokr_unlinked` (set and fsynced before keyless expiry removes any file, `checkout/expiry.rs:51-83`).
- Settlement (`crates/lokr-daemon/src/checkout.rs:575-602`) computes `deleted`: manifest entries missing from `tree::scan`. A missing dir takes its subtree with it.
- With `prune`, under the archive write lock, add them to `WriteSpec.remove` only when the current stamp equals `archive_stamp` and `lokr_unlinked` is false. Otherwise refuse, writing nothing.
- The write-back no-op branch (`engine/write_back.rs:172`) also checks `spec.remove`.
- `checkin <archive>` resolves to the checkout id before the password exchange.
- Expiry and SIGTERM pass `prune: false`.
- Plain checkin prints the names and the `lokr rm` line.
- **Success criteria:**
  - An e2e test deletes `one.log` in a checkout and runs `checkin --prune box.7z`. `ls --format json` then lacks `one.log`.
    - Observed on main (lokr@baa5d76): `checkin` keeps the deleted `one.log` (docs/shakedown-v0.1.0.md, checkout table). No `--prune` in `lokr.rs`. Built by Phase 9.
  - An e2e test changes the archive during the checkout. `checkin --prune` exits 1, and the archive's sha256 is unchanged.
    - Observed on main (lokr@baa5d76): no `--prune` flag. Built by Phase 9.
  - An e2e test: checkout, then restart the daemon so no key is cached, let the checkout expire (keyless expiry removes the unchanged files), then `unlock` and `checkin --prune`. It exits 1, and every archived entry survives with its hash.
    - Observed on main (lokr@baa5d76): keyless expiry removes unchanged files and keeps the manifest (`checkout/expiry.rs:51-83`); no `--prune` flag. Built by Phase 9.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Tests for: a deletion-only checkout checked in on a cold key, plain checkin keeping deleted names and listing them, expiry and SIGTERM never pruning, a partial cleanup, a reused checkout keeping its original `archive_stamp`, and retry after an uncertain publish.
    - On every refusal, the checkout dir contents and the manifest survive unchanged.
    - Observed on main (lokr@baa5d76): no `--prune`; `checkout.rs:269` shows keyless expiry's state. Built by Phase 9.

#### Phase 10: Scenario suite
**Model:** opus
- `lib.sh` and scenarios 1-16, as specified under Scenario suite.
- The `otto scenarios` task with a `--slow` param. Add `scenarios` to `ci.before`.
- If a scenario finds an integrity bug, fix it in this phase, use that scenario step as its test, and record it in the implementation notes.
- **Success criteria:**
  - `otto scenarios` exits 0, and its log has a PASS line for each fast-tier script.
    - Observed on main (lokr@baa5d76): `crates/lokr/tests/scenarios` does not exist, and `grep -c 'scenarios:' .otto.yml` prints `0`. Built by Phase 10.
  - Mutation check in a scratch worktree:
    - with Phase 9's commit reverted, `otto scenarios` exits non-zero at scenario 11
    - with Phase 4's commit reverted, it exits non-zero at scenario 5
    - Observed on main (lokr@baa5d76): no suite exists. Built by Phase 10.
  - `shellcheck crates/lokr/tests/scenarios/*.sh` exits 0.
    - Observed on main (lokr@baa5d76): `shellcheck` is at `/usr/bin/shellcheck`, and no scripts exist yet. Built by Phase 10.

  - Codex's additions (approved by Scott, 2026-11-29):
    - Each script also runs alone (`bash crates/lokr/tests/scenarios/NN-*.sh`) and passes, and two runs of the suite in parallel both pass.
    - Mutation checks: inject a wrong byte, a missing empty dir, and a leftover `.lokr-del-*` file. Each fails the intended assertion (`same_tree` or `no_plaintext`), shown by its label in the output.
    - The whole-commit revert checks above run in a scratch worktree and must compile; a revert that fails to build does not count.
    - Observed on main (lokr@baa5d76): no suite exists. Built by Phase 10.

#### Phase 11: Help, docs and skills explain every command
**Model:** sonnet
- **CLI help** (`crates/lokr/src/bin/lokr.rs`): every subcommand gets a `long_about` that says what it does and when to use it, and an `after_long_help` with 2-3 worked examples. `lokr <cmd> --help` shows them. New and changed commands get full coverage:
  - `mv`: rename, move into a dir, move several, the trailing `/` rule, refusals
  - `passwd`: the prompt order, the two-line stdin form, the tmpfs space rule, what happens to other archives with the same password
  - `lock`: one archive vs `--all`, that siblings keep their keys, how `unlock` undoes it, the effect on watchers and checkouts
  - `checkin --prune`: what counts as deleted, when prune refuses, the `lokr rm` alternative
  - `get`: the `cp -r` layout table
  - `add`/`unlock`: the two-line stdin create
- **README.md:** a `### lokr <cmd>` section per subcommand, each with purpose, usage, examples and refusals. Update the task recipes (lock a folder, edit, rotate a password, reorganize, lock up before leaving), the `~` display, `KiB`, and `checkin <archive>`.
- **Plugin skills** (`plugin/skills/`): new `mv`, `passwd`, `lock`, `get` and `ls` skills; `checkout` covers `--prune`; `add` covers the two-line stdin create. Each skill says when to use the command, its exact syntax, and what to tell the user when it refuses.
- **`lokr.example.yml`** and **`CLAUDE.md`**: the scenario suite in Quick reference, `otto scenarios [--slow]`, and the new published-surface checklist entries.
- **Doc test:** a script runs every fenced `lokr ...` example in README and the skills against a sandbox daemon (reusing `lib.sh`), so a stale example fails `otto scenarios`.
- **Success criteria:**
  - `rg -n 'checkin <id>|\bKB\b' README.md plugin/` prints nothing.
    - Observed on main (lokr@baa5d76): Phases 1-3 change this text first. At baa5d76 README documents a one-line stdin create (`README.md:120,144`). Built by Phase 11.
  - `rg -c '^### lokr ' README.md` prints one section per subcommand under `## Commands`: `13` (`add checkout checkin merge rm unlock ls get status mv passwd lock daemon`).
    - Observed on main (lokr@baa5d76): `## Commands` has no per-command `### lokr` headings (`rg -c '^### lokr ' README.md` prints nothing). Built by Phase 11.
  - For each of `mv passwd lock checkin get add`, `lokr <cmd> --help` contains `Examples:`.
    - Observed on main (lokr@baa5d76): only the top-level `after_help` (logs path, `lokr.rs:23`). Built by Phase 11.
  - `ls plugin/skills` lists `add checkout get lock ls merge mv passwd rm status`.
    - Observed on main (lokr@baa5d76): `add checkout merge rm status`. Built by Phase 11.
  - The README and skill example runner exits 0 inside `otto scenarios`, and fails when one example's archive name is changed to a missing file.
    - Observed on main (lokr@baa5d76): no runner exists. Built by Phase 11.

## Acceptance Criteria

- [ ] `otto ci` exits 0 and runs exactly the 14 fast-tier scenarios (1-7, 9-15). `otto scenarios --slow` exits 0 and runs all 16.
  - Observed on main (lokr@baa5d76): `otto ci` at baa5d76 printed `✅ All CI checks passed!`, rc 0. It has no `scenarios` task.
- [ ] `lokr --help` lists `mv`, `lock` and `passwd`, and `lokr checkin --help` lists `--prune`.
  - Observed on main (lokr@baa5d76): `lokr --help | grep -E '^  (mv|lock|passwd) '` prints nothing, exit 1.
- [ ] Every Finding ledger row is a won't-fix, fixed at baa5d76, covered elsewhere (the pty row), or names a phase with a test that asserts that finding's behavior. The ledger has a row for each of E1-E6, C1-C7 and the 8 v0.1.0 items.
  - Observed on main (lokr@baa5d76): E1-E6 and C1-C7 are open at baa5d76 (docs/shakedown-ease-of-use.md). The v0.1.0 statuses were checked against the code for this doc.
- [ ] No scenario passes with a mismatched hash, a missing empty dir, or a leftover temp file. Mutation checks: flip one byte of a fixture after hashing, drop an empty dir, leave a `.lokr-del-*` file; each makes its scenario exit non-zero with the matching assertion label.
  - Observed on main (lokr@baa5d76): no suite exists. Built by Phase 10.

## Resolved Decisions

- **2026-11-29: a merge with a shared password needs no new code.** A sandbox probe at baa5d76 proved it:
  - It ran `unlock archive.7z` only; five watched PDFs were archived.
  - `merge archive.7z vault.7z </dev/null` printed `added 5` and exited 0. All six hashes matched.
  - With a cold cache: no stdin exits 1 (no terminal), and one stdin line exits 0.
  - The mechanism is `custody.rs` `resolve_key`, which probes the cached passwords. Scenario 1 pins it.
- **2026-11-29: one doc carries everything** (Scott).
- **E1: collapse `$HOME` to `~` with one function, used by the CLI and the daemon.**
  - Not "as typed": daemon-built errors would stay canonical, so the CLI and daemon would disagree.
  - JSON stays canonical for scripts.
- **E4: the `cp -r` rule**, over "flatten single files only". One rule covers files and dirs.
- **E5: confirm with a second stdin line.**
  - Refusing a stdin create would break scripted setup.
  - Detecting an extra line is impossible. The reader deliberately stops at one line, so that merge's second prompt works (`password.rs:19-20`).
- **`lock` marks the identity; it does not evict siblings** (panel round 1, must-fix 3, superseding the draft's sibling eviction).
  - Eviction failed three ways: an uncached target has no password to find siblings by; a probe in flight re-inserted after `lock` returned; and siblings' watchers and checkouts were stranded.
  - The mark plus a generation re-check under the mutex closes all three. It is new in-memory state, cleared by restart like the keys.
- **`--prune` authorization is durable** (panel round 1, must-fix 1). The draft's `at_checkout` archive digest did not exist in the manifest, and keyless expiry would have made lokr's own cleanup look like user deletions. `archive_stamp` plus `lokr_unlinked` fix both.
- **`passwd` gates before publish** (must-fix 2), and sends `Ready` before collecting the new password (must-fix 5).
- **The rename gate binds each name to its source position** (must-fix 4).
- **The four new commands and the full `cp -r` get rule are in scope.** Scott, 2026-11-29: "keep all commands; make the help and docs and skills fully explain how to use them".
- **Codex's additional per-phase tests are in scope.** Scott, 2026-11-29: "approve codex's additional tests". Folded into each phase as "Codex's additions".
- **Pushed back: disk-backed staging when tmpfs is too small** (Architect). Staging plaintext on disk breaks the tmpfs-only custody rule (`README.md`). A loud `statvfs` refusal is fail-closed.
- **`passwd` stages plaintext on tmpfs**, the same exposure merge already accepts. Re-encoding in RAM would break the memory bound B + L/2 (`2026-11-27-lokr-rm-implementation-notes.md:189`).
- **Checkin deletion stays opt-in (`--prune`)**, and applies only when the archive is unchanged since the checkout.
  - The base doc's reason for never shrinking still holds for the default: a missing file is ambiguous (`2026-11-27-lokr.md:247`, `2026-11-27-lokr-rm.md:285-289`).
- **No skip list for editor temp names on write-back.**
  - A user file named `notes~` would silently go unsaved.
  - Scenario 12 proves that atomic saves land the final bytes.
- **An empty dir created in a checkout is not written back: won't fix.**
  - It carries no data, and `tree::scan` writes back regular files only (`crates/lokr-daemon/src/checkout/tree.rs:31-60`).
  - Scenario 7 asserts it.
- **A leading-dash name needs `--` or `./`: won't fix.** It is the standard clap and POSIX rule. Scenario 7 asserts that the `./` form works.
- **The fast tier runs in `otto ci`.**
  - The journeys already set the precedent for user-level tests in ci.
  - The >1 GiB case and 7z interop are slow tier, like `interop` and `stress`. LZMA2 runs at about 2.9 MiB/s (`2026-11-27-lokr-rm-implementation-notes.md:181`).

## Alternatives Considered

### Alternative 1: Scenarios as Rust tests beside `journeys.rs`
- **Description:** more `#[test]` functions on the `Env` harness.
- **Pros:** one test runner, and the harness already exists.
- **Cons:** Scott asked for scripts that run subcommands in order. A script reads top to bottom and runs by hand against any build, through `LOKR_BIN_DIR`.
- **Why not chosen:** the request named scripts.

### Alternative 2: Split into a fixes doc and a features doc
- **Why not chosen:** Scott: "if its one planning doc, put everything in it".

### Alternative 3: `lokr mv` through extract and re-encode
- **Cons:**
  - It decodes every block it touches.
  - The raw-copy rename closure already exists, and the gate already binds names to content.
- **Why not chosen:** it costs more and is no safer.

### Alternative 4: Checkin deletes by default
- **Why not chosen:** a crash or a stray `rm` in the checkout dir would destroy archived data.

## Technical Considerations

### Dependencies
- No new crates.
- The scripts need `bash`, `jq`, `sha256sum` and `mktemp`. `jq` is installed (mise).
- The slow tier also needs `7z` 26.00, already the interop oracle at `/usr/bin/7z`.

### Blast Radius
- This repo only. lokr is unreleased, so there are no consumers.
- The wire protocol is unreleased, so `PROTOCOL_VERSION` stays 1 (CLAUDE.md).
- Operator steps after release: `otto install`, then `lokr unlock` for each archive, since the restart drops the keys.

### Performance
- `mv` decodes no block.
- `passwd` decodes and re-encodes everything, at about 2.9 MiB/s per core. It stages up to the archive's unpacked size on tmpfs, so it checks `statvfs` first.
- The fast-tier scenarios use files from KiB to a few MiB.

### Security
- `passwd`'s new password follows the existing custody rules: `Zeroizing`, redacted `Debug`, and never logged. The test is extended to cover it.
- `lock` lets the user end a key's lifetime before the daemon exits. Dropping a `SecretBox` zeroes it.
- Scenario passwords are fixtures. They go in on stdin and never in argv, and `no_plaintext` greps the logs for them.

### Testing Strategy
- Each phase brings unit tests, plus e2e tests in `crates/lokr/tests/*.rs` for its criteria. The journeys stay.
- The scenarios are the bar for integrity and utility.
- Baseline: `otto ci` at baa5d76 exited 0.

### Rollout Plan
- Build on `lokr`, one commit per phase.
- After `/plan:release`:
  - `otto install`
  - `lokr unlock` for each archive
  - a `/cli-shakedown`, with its findings recorded in a ledger like this doc's
  - a live probe of the installed build (Codex's release criterion): run scenarios 1, 2 and 15 with `LOKR_BIN_DIR=~/.cargo/bin`, after the author's yes on `otto install`

## Risks and Mitigations

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| A misapplied rename map binds an entry to the wrong bytes | Low | High | The gate keys on new names and checks each entry's source position; an equal-size, equal-CRC swap test is refused; scenario 14 checks hashes |
| A `lock` is undone by a probe | Low | High | Per-identity mark; generation re-check under the mutex; a mid-flight probe test |
| `--prune` deletes files lokr itself removed | Low | High | `lokr_unlinked` persisted before any lokr unlink; keyless-expiry test |
| `passwd` staging fills tmpfs | Med | Med | A `statvfs` check before staging; the existing startup recovery clears the staging dir |
| The E1 assertion rewrite misses a site | Med | Low | A shared `shown()` test helper; `Env` sets `HOME`, so results do not depend on where the tempdir is |
| A scenario flakes on timing (watch, expiry) | Med | Med | `wait_for` with deadlines on observable state, never bare sleeps |
| `--prune` removes an entry the user still wanted | Low | High | Opt-in only, guarded by the digest check, and the names are printed; expiry and SIGTERM never prune |

## Open Questions

None.

## References
- `docs/shakedown-v0.1.0.md`, `docs/shakedown-ease-of-use.md`
- `docs/plan/2026-11-27-lokr.md`, `docs/plan/2026-11-27-lokr-rm.md`, and `docs/plan/2026-11-28-lokr-ease-of-use.md` with its implementation notes
