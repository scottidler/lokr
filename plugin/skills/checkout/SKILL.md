---
name: checkout
description: Use when the user wants to read, search or edit files inside a lokr/7z archive in place - "open the archive", "edit the note in the locker", "lokr checkout", "check it back in", "lokr checkin". Decrypts the archive to tmpfs for a set time and writes edits back with lokr checkin; --prune also removes files deleted in the checkout. To only list or copy entries out, use lokr:ls and lokr:get.
user-invocable: true
argument-hint: "<archive.7z> [--for <duration>] | checkin [--prune] <id|archive.7z>"
---

# lokr:checkout

Pick the lightest tool for the ask:

- What does it hold? `lokr:ls` (nothing is decrypted to disk).
- One or a few files out, to keep: `lokr:get`.
- Read, search or edit in place: this skill, `lokr checkout` then `lokr checkin`.

If the daemon has no key for the archive, see `lokr:status`. Never supply a password.

## Read or edit

```bash
dir=$(lokr checkout <ARCHIVE> --for 15m)
```

- stdout is the checkout dir only (`$XDG_RUNTIME_DIR/lokr/checkouts/<id>/`, tmpfs). The id is the dir's basename. stderr carries the id, the expiry in local time and the durability warning.
- `--for` takes a humantime duration (`10m`, `1h 30m`). Default comes from `~/.config/lokr/lokr.yml`. Keep it short: plaintext lives until expiry.
- One live checkout per archive: a second `lokr checkout` of the same archive returns the same dir, edits included, and only ever extends the expiry.

Work on files inside `$dir` with the normal tools. Files are `0600`, dirs `0700`.

- Never copy plaintext out of the checkout dir (no `cp` to the repo, `/tmp`, the scratchpad, or a chat paste of whole files) unless the user asks for that exact copy. Use `lokr get` for a copy the user wants to keep.
- Quote only what the user asked about.

```bash example
lokr add box.7z notes.txt
dir=$(lokr checkout box.7z --for 15m)
echo more >>"$dir/notes.txt"
lokr checkin box.7z
```

## Check in

```bash
lokr checkin <ARCHIVE>
```

- Takes the archive path or the checkout id. An existing file is read as the archive.
- Unchanged files are removed. Edited and new files are written back. Deleted files stay in the archive by default: checkin lists them (a deleted directory stands for its subtree) and prints the `lokr rm <archive> <name>` line that removes them. If lokr itself removed unchanged files from the checkout (a checkin that gave up because files kept changing), checkin names none and says it cannot tell which files the user deleted; run `lokr ls` with the user to see what is left. Only files are tracked: an empty directory removed from the checkout stays in the archive, even with `--prune`.
- If the archive entry also changed since checkout, both are kept and the edit is saved as `<stem>.lokr-<8 hex><.ext>`; the output says so.
- Output: `checked in <id>: N file(s) written back`.

### `--prune`

```bash example
lokr add box.7z docs
cd "$(lokr checkout box.7z)"
rm docs/a.txt
cd "$OLDPWD"
lokr checkin --prune box.7z
```

- Removes the files the user deleted from the checkout, in the same write. Output adds `<archive>: pruned N` and the names. Only use it when the user says those deletions are meant: there is no undo.
- Refuses, writes nothing back and exits 1 (`... changed since the checkout; pruned nothing`) when the archive changed since the checkout, or when lokr itself removed a file from the checkout. Tell the user; do not retry. The checkout stays, so a plain `lokr checkin <archive>` saves the edits, and `lokr rm` removes a deleted file by hand.
- A checkout that already finished cannot be pruned (`has no checkout`): the daemon keeps no record of what it lost. Use `lokr rm <archive> <name>`.
- Expiry and daemon shutdown never prune.

Always check in when done, read-only or not, so the plaintext goes away now rather than at expiry. Until check-in, edits live only on tmpfs and are lost on reboot or crash; `lokr status` shows them as `unsaved-edits: true`. At expiry with no key cached (after `lokr lock` or a daemon restart), the checkout is deleted, edits included.

## Errors

- `no archive at <path>`, `malformed checkout id`, `no checkout <id>`: exit 1, nothing changed.
- `<archive> has no checkout; run lokr checkout <archive> to make one`.
- `has a live checkout (<id>); check it in first`: what `lokr rm`, `lokr mv` and `lokr passwd` say while a checkout is open. Run `lokr checkin <archive>`, then retry.
- `<archive> has N checkouts (<ids>); check one in by id`: an expired checkout still being written back sits beside a new one. Check in each by id.
- `a checkout duration must be longer than zero` / `... is too long`: fix `--for`.
