---
name: add
description: Use when the user wants files locked away, encrypted, or moved into a lokr/7z archive - "lock these statements up", "add these PDFs to the vault", "encrypt this folder into statements.7z", "lokr add". Moves files into an AES-256 7z archive and DELETES the sources after verifying the archive holds them, so confirm the file list with the user first.
user-invocable: true
argument-hint: "[--replace] <archive.7z> <path|'glob'>..."
---

# lokr:add

```bash
lokr add [--replace] <ARCHIVE> <PATH|GLOB>...
```

```bash example
lokr add box.7z notes.txt trip
lokr add box.7z '*.pdf'
```

**This deletes the source files.** After the write is verified, each source is unlinked directly (no trash, no `rkvr`). Before running it, show the user the exact files that will go in and get a yes, unless they already named them.

## Behavior

- Creates the archive if missing, or adds to it. A new archive needs a password, typed twice (the password and a confirmation) in the user's own terminal: see `lokr:status` for the hand-off. The agent never supplies one. For a script, not the agent, `--password-stdin` reads those as two lines: `printf '%s\n' "$PW" "$PW" | lokr --password-stdin add box.7z notes.txt`; a mismatch is refused with `passwords do not match` and a missing second line with `no confirmation line`, before anything is written.
- Quote globs so lokr expands them: `lokr add vault.7z '*.pdf'`. No match is an error and nothing is written.
- Entry names come from the real path, not the typed one: a file is stored as its file name (`~/Downloads/IMG_0006.jpg` -> `IMG_0006.jpg`, `../notes.txt` -> `notes.txt`); a directory as its own name plus the paths under it (`~/Pictures/trip` -> `trip/IMG_0001.jpg`). `.` takes the directory's own name; `docs/` is the same as `docs`.
- A directory argument recurses. Empty directories are removed afterwards; the cwd never is.
- Same name and same content: no new entry (`unchanged`), the source is still deleted.
- Same name and different content: both kept. The new file is stored as `<stem>.lokr-<8 hex><.ext>` and the output says so. Pass `--replace` only when the user wants the archived version replaced.
- Output: `<archive>: added N, replaced N, unchanged N`, then one indented line per added entry, a kept-both one as `  notes.lokr-1170c893.txt  (kept both: notes.txt already held different bytes)`, then `... and M more` for a long list. These are the names `lokr ls`, `lokr get` and `lokr rm` take.

## Refusals (exit 1, nothing written)

- symlinks, FIFOs, sockets, devices, `/`, the archive itself
- two sources in one add with the same entry name (`a/notes.txt b/notes.txt`): add them in two runs to keep both
- a directory onto an archived file of the same name, unless `--replace`
- an archive or source under `$XDG_RUNTIME_DIR/lokr/`
- an archive lokr did not write (plaintext header, weak KDF)

## Partial outcomes (exit 1)

- `archive written, durability not confirmed`: every source is kept. Rerun the same command.
- A source that changed during the write is kept and named in the output. It was not deleted.

The archive is the only file lokr leaves next to it. An old empty `<archive>.lokr-lock` sidecar from an older build is safe to delete.
