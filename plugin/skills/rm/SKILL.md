---
name: rm
description: Use when the user wants entries removed from a lokr/7z archive - "take that statement out of the vault", "delete old/ from statements.7z", "lokr rm". Removes entries from an AES-256 7z archive through the daemon. It is destructive and there is no undo, so confirm the exact names with the user first.
user-invocable: true
argument-hint: "[--glob] <archive.7z> <name|pattern>..."
---

# lokr:rm

```bash
lokr rm [--glob] <ARCHIVE> <NAME|PATTERN>...
```

```bash example
lokr add box.7z notes.txt todo.txt trip
lokr rm box.7z notes.txt
lokr rm --glob box.7z 'trip/*.jpg'
```

**This removes entries from the archive for good.** There is no undo and no secure erase (the old encrypted bytes stay in free space). Before running it, show the user the exact entry names, or for `--glob` the pattern and what it would take, and get a yes, unless they already named them. `lokr ls --format yaml <ARCHIVE>` shows the names.

## Behavior

- Operands are literal entry names by default. `*`, `?` and `[` are ordinary characters, so `report[1].pdf` removes only that file. Add `--glob` to treat every operand as a pattern, and quote it so the shell leaves it alone: `lokr rm --glob vault.7z 'statements/*.pdf'`.
- Names are the stored names, as `lokr ls` prints them: a file added on its own is its file name, a file from a directory is `<dir>/<path>`. Archives from older builds may hold long tar-style paths.
- Removing a path removes its subtree: `lokr rm vault.7z docs` takes `docs` and everything under `docs/`, never `docs2/`.
- `*`, `?` and `[...]` stay in one path segment, `**` crosses segments. `dir/**` takes everything under `dir` but not a `dir` entry itself; use the literal `dir` for the whole subtree. A hidden name (leading `.`) needs a literal `.` in the pattern, even under `**`.
- An operand that matches nothing is an error and nothing is written, even if other operands matched.
- Output: `<archive>: removed N`, one line per removed name, then `... and M more` for a long list.
- Needs the archive's password in the daemon. If it lacks the key, ask the user to run `lokr unlock <archive>` (see `lokr:status`). The agent never supplies one.

## Refusals (exit 1, nothing written)

- `no archive at <path>`: rm never creates an archive.
- the archive has a live checkout: have the user check it in first (`lokr:checkout`). Otherwise the entry would come back at checkin.
- `<operand> matches no entry in <archive>; did you mean <name>?`: confirm the suggested name with the user before retrying with it. Also `<operand> is not a valid entry name`.
- an archive lokr did not write (plaintext header, weak KDF), or one under `$XDG_RUNTIME_DIR/lokr/`

## Partial outcomes (exit 1)

- `archive written, durability not confirmed`: the entries are already gone. Do NOT rerun the same command: a retry fails with `matches no entry`. Check what the archive holds (`lokr ls`) and tell the user.

Removing the last entry leaves a valid empty archive; the file is not deleted.
