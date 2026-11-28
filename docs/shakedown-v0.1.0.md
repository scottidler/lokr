# CLI Shakedown Report: lokr v0.1.0

Run 2026-11-27 against `target/release/lokr` and `target/release/lokr-daemon`, built from branch `lokr` (not installed, not released). The binaries ran against a throwaway daemon in an isolated sandbox: a temp `HOME`, temp `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, `XDG_RUNTIME_DIR=/run/user/1000/lokr-shake` (tmpfs), and fixture files with throwaway passwords. No user data or user daemon was touched. 7-Zip 26.00 was the external oracle.

## Summary

| Metric | Count |
|---|---|
| Commands discovered | 6 subcommands + daemon |
| Commands tested | 7 of 7 |
| Unexpected failures | 0 |
| Bugs | 0 |
| Cosmetic issues | 3 |
| Suggestions | 3 |
| Skipped | tty password prompt (interactive), release validation (no release exists) |
| Pipelines tested | 3 |
| Edge cases tested | 24 |

## Command Results

### Daemon lifecycle and hardening

| Invocation | Exit | Result |
|---|---|---|
| `lokr status` with no daemon | 1 | `lokr-daemon is not running: systemctl --user start lokr-daemon` |
| second `lokr-daemon` | 1 | `another lokr-daemon is running (it holds .../daemon.lock)`; socket kept |
| `/proc/<pid>/mem` owner | - | `root` (non-dumpable) |
| `/proc/<pid>/limits` core | - | `Max core file size 0 0` |
| runtime dir | - | `daemon.sock` mode `srw-------`, dir `0700` |
| `kill -TERM` | - | daemon exits, socket removed, lock and checkouts dir kept |
| restart, `lokr status` | 0 | `unlocked: none` (keys gone, as designed) |

### add

| Invocation | Exit | Result |
|---|---|---|
| `add box.7z note.txt stmts empty.txt` (new archive) | 0 | `added 6`; sources and `stmts/` removed |
| `add box.7z '*.log'` (quoted glob, cached key) | 0 | `added 2`, no prompt |
| `add box.7z '*.nomatch'` | 1 | `no match for *.nomatch` |
| same content again | 0 | `unchanged 1`, source removed |
| changed content | 0 | `replaced 1` |
| file `clash`, then `clash/in` | 1 | `entry "clash/in" needs "clash" to be a directory`; `clash/in` kept |
| absolute path | 0 | stored tar-style (`media/.../abs.txt`) |
| symlink | 1 | `... is a symlink; lokr adds only regular files and directories` |
| `../work/target.txt` | 1 | `... has a \`..\` segment` |
| the archive itself | 1 | `... is the archive itself` |
| missing path | 1 | `No such file or directory` |
| archive under the runtime dir | 1 | `... under lokr's runtime dir ..., which the daemon clears` |
| no paths | 2 | clap usage |

7z oracle on the result: every entry with data shows `LZMA2:23 7zAES:19`. `7z l` with no password stops at `Enter password`, so entry names stay hidden.

### checkout and checkin

| Invocation | Exit | Result |
|---|---|---|
| `checkout box.7z --for 10m` | 0 | stdout is the dir only; stderr has id, expiry and the durability line |
| files in the checkout | - | files `0600`, dirs `0700`, under tmpfs |
| `status` after edits | 0 | checkout marked `(unsaved edits)` |
| `checkin <id>` after edit + new + delete | 0 | `2 files written back`; deleted `one.log` stays in the archive |
| `checkin <id>` again | 0 | `0 files written back` (documented Phase 5 behavior) |
| `checkin zzzz` | 1 | `malformed checkout id "zzzz"` |
| `checkin deadbeef` | 1 | `no checkout deadbeef` |
| `--for 2s`, new file, wait 4s | - | dir removed, new file written back |
| `--for 0s` | 1 | `a checkout duration must be longer than zero` |
| `--for 99999999y` | 1 | `... is too long`, before any extract |
| `--for banana` | 1 | `bad duration "banana": expected number at 0` |
| `checkout nope.7z` | 1 | `no archive at ...` |

### unlock, passwords, probing

| Invocation | Exit | Result |
|---|---|---|
| `checkout` after restart, no tty, no `--password-stdin` | 1 | `cannot read the password: No such device or address (os error 6)` |
| `--password-stdin unlock` wrong password | 1 | `wrong password for ...`, nothing cached |
| `--password-stdin unlock` empty stdin | 1 | `--password-stdin: no password for ...` |
| `--password-stdin unlock` right password | 0 | `unlocked ...` |
| `checkout p3.7z` (same password as an unlocked archive) | 0 | no prompt: the cached key probe matched |
| `--password-stdin unlock nope.7z` | 0 | `unlocked .../nope.7z` (see Observations) |
| logs grep for every test password | - | no match in `lokr.log` or `lokr-daemon.log` |

### merge

| Invocation | Exit | Result |
|---|---|---|
| `merge src.7z box.7z` (two passwords, both cached) | 0 | `added 2` |
| same again | 0 | `deduped 2`, idempotent |
| conflicting `s1.txt` | 0 | `renamed 1`, incoming saved as `s1.lokr-77b0395c.txt` |
| same conflict again | 0 | `deduped 1` |
| `merge box.7z box.7z` | 1 | `cannot merge ... into itself` |
| `merge src.7z missing.7z` | 1 | `no archive at ...` |
| after restart, SRC key not cached, `--password-stdin` | 0 | one password read, merge ran |

### watch

Config: one watch on `~/drop` (`*.pdf`, `drop.7z`, `debounce: 1s`) and one on a missing dir.

| Step | Result |
|---|---|
| `status` | drop watcher `(active)`, missing dir `(inactive)`; ERROR logged for the missing path |
| `a.pdf` and `b.txt` dropped, archive locked | both left on disk; WARN `no key for ...` logged |
| key handed over (by `add` creating `drop.7z`) | queued `a.pdf` flushed into the archive; `b.txt` untouched |
| 5 PDFs written at once | one `batch of 5` log line, one rewrite |
| logging with `RUST_LOG` unset | INFO and WARN lines present (47 INFO lines) |

## Output Format Matrix

lokr has no output format flags (`--json`, `--csv`). Output is plain text. `checkout` keeps stdout to the dir path alone, which makes it scriptable.

| Command | stdout | stderr |
|---|---|---|
| `checkout` | checkout dir only | id, expiry, durability line |
| everything else | result line(s) | errors |

## Failures and Bugs

No bugs found. Every refusal exited 1 with a message naming the cause. Every success exited 0.

| Severity | Command | Issue |
|---|---|---|
| cosmetic | every error | eyre prints `Location: crates/lokr/src/...:NN:NN` under each user-facing error |
| cosmetic | any prompt without a tty | `cannot read the password: No such device or address (os error 6)`; it does not suggest `--password-stdin` |
| cosmetic | `status` | an inactive watch shows its path unexpanded (`~/missing-dir`), while an active one shows the expanded path |

## Pipeline Recipes

```bash
# Work inside a checkout, then save it
dir=$(lokr checkout statements.7z --for 30m)
cd "$dir" && $EDITOR notes.txt
lokr checkin "$(basename "$dir")"

# Archive every PDF under a tree, NUL-safe
find ~/Downloads -name '*.pdf' -print0 | xargs -0 lokr add ~/vault/statements.7z

# Scripted unlock (one line per prompt)
pass show lokr/vault | lokr --password-stdin unlock ~/vault/statements.7z
```

The first two ran during the shakedown (exit 0, 12 files visible in the checkout, `added 2`). The third uses the same `--password-stdin` path the tests used, with `pass` swapped in.

## Edge Cases

All 24 are in the tables above. Every one exited cleanly with a specific message, and no partial state was left behind. The 2-second expiry removed the checkout dir and wrote back the new file. Restarting the daemon dropped every key, and the checkouts dir survived.

## Observations

- `lokr unlock` on an archive that does not exist caches the password and prints `unlocked`. That is how a watch archive gets its key before it exists (doc D3), but with `--password-stdin` it takes one unconfirmed line, so a typo becomes the new archive's password. Suggestion: make `unlock` of a missing archive ask for confirmation like `add` does on a tty, or print `will create` instead of `unlocked`.
- An absolute path argument gives a deep tar-style entry name (`media/saidler/.../seed.pdf`). This matches the doc. Suggestion: mention in the README that `cd` plus a relative path gives short names.
- Each archive leaves a `<archive>.lokr-lock` file beside it permanently. This is by design (the doc's lock name). Suggestion: mention it in the README so it is not mistaken for junk.
- Interactive tty prompting (including the twice-with-confirmation on create) was not tested: it needs a terminal.

## Release Validation

Skipped. lokr v0.1.0 has no tag and no GitHub release; the branch is local and unpushed. Run this section after `/plan:release`.
