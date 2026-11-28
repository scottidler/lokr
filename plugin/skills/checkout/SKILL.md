---
name: checkout
description: Use when the user wants to read, search, open or edit files inside a lokr/7z archive - "what's in statements.7z", "find the March statement in the vault", "open the archive", "edit the note in the locker", "lokr checkout", "check it back in". Decrypts the archive to tmpfs for a set time, then writes edits back with lokr checkin.
user-invocable: true
argument-hint: "<archive.7z> [--for <duration>] | checkin <id>"
---

# lokr:checkout

```bash
dir=$(lokr checkout <ARCHIVE> --for 15m)
```

- stdout is the checkout dir only (`$XDG_RUNTIME_DIR/lokr/checkouts/<id>/`, tmpfs). The id is the dir's basename. stderr carries the id, the expiry and the durability warning.
- `--for` takes a humantime duration (`10m`, `1h 30m`). Default comes from `~/.config/lokr/lokr.yml`. Keep it short: plaintext lives until expiry.
- If the daemon has no key, see `lokr:status`. Never supply a password.

## Read or edit

Work on files inside `$dir` with the normal tools. Files are `0600`, dirs `0700`.

- Never copy plaintext out of the checkout dir (no `cp` to the repo, `/tmp`, the scratchpad, or a chat paste of whole files) unless the user asks for that exact copy.
- Quote only what the user asked about.

## Check in

```bash
lokr checkin <id>
```

- Unchanged files are removed. Edited and new files are written back. Deleted files never shrink the archive.
- If the archive entry also changed since checkout, both are kept and the edit is saved as `<stem>.lokr-<8 hex><.ext>`; the output says so.
- Output: `checked in <id>: N files written back`.

Always check in when done, read-only or not, so the plaintext goes away now rather than at expiry. Until check-in, edits live only on tmpfs and are lost on reboot or crash; `lokr status` flags them `(unsaved edits)`.

## Errors

- `no archive at <path>`, `malformed checkout id`, `no checkout <id>`: exit 1, nothing changed.
- `a checkout duration must be longer than zero` / `... is too long`: fix `--for`.
