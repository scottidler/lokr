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

**This removes entries from the archive for good.** There is no undo and no secure erase (the old encrypted bytes stay in free space). Before running it, show the user the exact entry names, or for `--glob` the pattern and what it would take, and get a yes, unless they already named them. A checkout shows the names; there is no `ls`.

## Behavior

- Operands are literal entry names by default. `*`, `?` and `[` are ordinary characters, so `report[1].pdf` removes only that file. Add `--glob` to treat every operand as a pattern, and quote it so the shell leaves it alone: `lokr rm --glob vault.7z 'statements/*.pdf'`.
- Names are the stored paths, tar-style (no leading `/`).
- Removing a path removes its subtree: `lokr rm vault.7z docs` takes `docs` and everything under `docs/`, never `docs2/`.
- `*`, `?` and `[...]` stay in one path segment, `**` crosses segments. `dir/**` takes everything under `dir` but not a `dir` entry itself; use the literal `dir` for the whole subtree. A hidden name (leading `.`) needs a literal `.` in the pattern, even under `**`.
- An operand that matches nothing is an error and nothing is written, even if other operands matched.
- Output: `<archive>: removed N`, one line per removed name, then `... and M more` for a long list.
- Needs the archive's password in the daemon. If it lacks the key, ask the user to run `lokr unlock <archive>` (see `lokr:status`). The agent never supplies one.

## Refusals (exit 1, nothing written)

- `no archive at <path>`: rm never creates an archive.
- the archive has a live checkout: have the user check it in first (`lokr:checkout`). Otherwise the entry would come back at checkin.
- `<operand> matches no entry in <archive>`, or `<operand> is not a valid entry name`
- an archive lokr did not write (plaintext header, weak KDF), or one under `$XDG_RUNTIME_DIR/lokr/`

## Partial outcomes (exit 1)

- `archive written, durability not confirmed`: the entries are already gone. Do NOT rerun the same command: a retry fails with `matches no entry`. Check what the archive holds (`lokr:checkout`) and tell the user.

Removing the last entry leaves a valid empty archive; the file is not deleted. A `<archive>.lokr-lock` file next to the archive is lokr's lock file. Leave it.
