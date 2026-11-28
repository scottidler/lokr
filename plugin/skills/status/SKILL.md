---
name: status
description: Use when the user asks what lokr is holding or doing - "is the vault unlocked", "what's checked out", "any unsaved edits", "are my watchers running", "lokr status" - or when any lokr command fails with "cannot read the password" or "lokr-daemon is not running". Shows unlocked archives, checkouts with expiry and an unsaved-edits flag, and watchers, and covers the password hand-off to the user (the agent never handles lokr passwords).
user-invocable: true
argument-hint: ""
---

# lokr:status

```bash
lokr status
```

Output has three sections:

```
unlocked:
  /home/me/vault/statements.7z
checkouts:
  7f9ce17c /home/me/vault/statements.7z expires 2026-11-28T00:17:33Z (unsaved edits)
watchers:
  /home/me/Downloads/statements -> /home/me/Downloads/statements/statements.7z (active)
  ~/missing-dir -> ~/missing-dir/m.7z (inactive)
```

- `unlocked` lists archives whose key the daemon holds (names only, never keys).
- `(unsaved edits)` means a checkout holds changes that exist only on tmpfs. They are lost on reboot, crash or power loss until `lokr checkin <id>` runs. Tell the user.
- An `(inactive)` watcher has a missing path or a bad config entry; the reason is in `~/.local/share/lokr/logs/lokr-daemon.log`.

## When the daemon has no key

Any lokr command run by the agent has no tty. If the daemon lacks the key, it fails with:

```
Error: cannot read the password
Caused by:
    No such device or address (os error 6)
```

Do not retry with `--password-stdin`, and never ask the user to paste a password into the chat. Ask the user to run this in their own terminal, then rerun the original command:

```bash
lokr unlock <archive>
```

The daemon also tries every key it already holds against a new archive before it asks, so one unlock often covers several archives that share a password. A daemon restart drops every key.

## When the daemon is down

`lokr-daemon is not running: systemctl --user start lokr-daemon`. Run that start command, then `lokr status`. There is no direct mode.
