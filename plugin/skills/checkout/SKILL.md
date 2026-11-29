---
name: checkout
description: Use when the user wants to see, read, search, take out, open or edit files inside a lokr/7z archive - "what's in statements.7z", "pull the March statement out of the vault", "find the note in the locker", "open the archive", "edit the note in the locker", "lokr ls", "lokr get", "lokr checkout", "check it back in". Lists entries with lokr ls, writes chosen entries out with lokr get, or decrypts the archive to tmpfs for a set time and writes edits back with lokr checkin.
user-invocable: true
argument-hint: "ls <archive.7z> | get [-o <dir>] <archive.7z> <name>... | <archive.7z> [--for <duration>] | checkin <id|archive.7z>"
---

# lokr:checkout

Pick the lightest tool for the ask:

- What does it hold? `lokr ls` (nothing is decrypted to disk).
- One or a few files out, to keep: `lokr get`.
- Read, search or edit in place: `lokr checkout`, then `lokr checkin`.

If the daemon has no key for the archive, see `lokr:status`. Never supply a password.

## See what it holds

```bash
lokr ls --format yaml <ARCHIVE>
```

- Each entry has `name`, `kind` (`file` or `dir`) and, for a file, `size`. YAML sizes are humanized (`2.93 KiB`); `--format json` gives bytes, and is the default when piped.
- A cut list ends with `more: M`. An empty archive is `entries: []`.

## Take entries out

```bash
lokr get -o <DIR> <ARCHIVE> <NAME>...
```

- Names are literal, exactly as `lokr ls` prints them; a directory takes its subtree. A wrong name fails with `matches no entry ...; did you mean <name>?`.
- Lays entries out as `cp -r` does, each name under its last segment (default DIR: the cwd): `trip/x.jpg` writes `<DIR>/x.jpg`, `trip` writes `<DIR>/trip/...`. Files `0600`, dirs `0700`. Output: `<archive>: wrote N into <dir>` and the written paths.
- Two names with the same last segment (`a/IMG_0001.jpg b/IMG_0001.jpg`) are refused with `... would both be written to ...`; nothing is written. Run one `get` per name with different `-o` directories.
- Never overwrites: if anything is already at a target, nothing is written (`... already exists; lokr get never overwrites`). Pick another `-o`; do not delete the user's file.
- Refused when a target would land directly in a watched folder: the watch would archive it and delete it.
- This puts plaintext on disk for good. Only `get` what the user asked for, into the directory they named; never into the repo, `/tmp` or the scratchpad on your own.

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

## Check in

```bash
lokr checkin <ARCHIVE>
```

- Takes the archive path or the checkout id. An existing file is read as the archive.
- Unchanged files are removed. Edited and new files are written back. Deleted files never shrink the archive.
- If the archive entry also changed since checkout, both are kept and the edit is saved as `<stem>.lokr-<8 hex><.ext>`; the output says so.
- Output: `checked in <id>: N file(s) written back`.

Always check in when done, read-only or not, so the plaintext goes away now rather than at expiry. Until check-in, edits live only on tmpfs and are lost on reboot or crash; `lokr status` shows them as `unsaved-edits: true`.

## Errors

- `no archive at <path>`, `malformed checkout id`, `no checkout <id>`: exit 1, nothing changed.
- `<archive> has no checkout; run lokr checkout <archive> to make one`.
- `<archive> has N checkouts (<ids>); check one in by id`: an expired checkout waiting for its key sits beside a new one. Check in each by id.
- `a checkout duration must be longer than zero` / `... is too long`: fix `--for`.
