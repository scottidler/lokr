---
name: status
description: Use when the user asks what lokr is holding or doing - "is the vault unlocked", "what's checked out", "any unsaved edits", "are my watchers running", "why isn't my download archived", "lokr status" - or when any lokr command fails with "no terminal to ask for the password" or "no lokr daemon at". Shows unlocked archives, checkouts with expiry and an unsaved-edits flag, watchers with their state, and whether daemon memory is locked, and covers the password hand-off to the user (the agent never handles lokr passwords).
user-invocable: true
argument-hint: "[--format yaml|json]"
---

# lokr:status

```bash
lokr status --format yaml
```

```bash example
lokr add box.7z notes.txt
lokr status --format yaml
```

YAML on a terminal, JSON when piped (the agent's default); `--format yaml|json` overrides. Three sections, then `memory`:

```
unlocked:
- ~/vault/statements.7z
checkouts:
- id: 7f9ce17c
  archive: ~/vault/statements.7z
  expires: 2026-11-28 17:07 PST
  unsaved-edits: true
watchers:
- path: ~/Downloads
  archive: ~/Downloads/statements.7z
  state: waiting for key
  pending: 1
  fix: lokr unlock ~/Downloads/statements.7z
memory: not locked (RLIMIT_MEMLOCK is 8 MiB; see README "Swap and hibernation")
```

- YAML and every text line write a path under the home dir as `~/...`; JSON keeps the full canonical path.

- `unlocked` lists archives whose key the daemon holds (names only, never keys).
- `unsaved-edits: true` means a checkout holds changes that exist only on tmpfs. They are lost on reboot, crash or power loss until `lokr checkin <archive>` runs. Tell the user.
- A checkout with `fix: lokr unlock <archive>` has no key cached (a lock, a sleep, a screen lock or a daemon restart dropped it). Edits made now are deleted at expiry unless the user runs the `fix` first. Hand it to the user.
- Expiry is local time.
- Each watcher has a `state`, `pending` (files waiting to be archived) and, when something needs doing, a `fix`:
  - `watching`: the daemon has the key; new files are archived.
  - `waiting for key`: no key; files stay in place. Hand the `fix` (`lokr unlock <archive>`) to the user.
  - `key error`: resolving the key failed; `reason` is the error and `fix` says to resolve it, then `lokr unlock <archive>`.
  - `inactive`: the watch never started (missing path, bad config entry); `reason` is why, and `fix` says to correct that watch entry in the lokr config, then `lokr daemon restart`.

- `memory` says whether the daemon's memory is locked out of swap: `locked`, or `not locked` with the hard `RLIMIT_MEMLOCK` (JSON: `"locked"` or `{"not-locked":{"limit":8388608}}`). `not locked` is the normal state on a stock desktop; it is not an error and needs no action from the agent.

## When the daemon has no key

Any lokr command run by the agent has no tty. If the daemon lacks the key, it fails with:

```
Error: no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin
```

Do not retry with `--password-stdin`, and never ask the user to paste a password into the chat. Ask the user to run this in their own terminal, then rerun the original command:

```bash
lokr unlock <archive>
```

The daemon also tries every key it already holds against a new archive before it asks, so one unlock often covers several archives that share a password. A daemon restart drops every key, and so does `lokr lock --all` (`lokr:lock`).

## When the daemon is down

```
Error: no lokr daemon at <socket>; run lokr daemon install, or lokr daemon start
```

`lokr daemon status` shows the unit state and whether the socket answers. Ask the user before running `lokr daemon install` (it writes and enables a systemd user unit); `lokr daemon start` starts an installed one, and `lokr daemon stop` and `lokr daemon restart` drop every cached key. There is no direct mode.
