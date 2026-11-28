---
name: add
description: Use when the user wants files locked away, encrypted, or moved into a lokr/7z archive - "lock these statements up", "add these PDFs to the vault", "encrypt this folder into statements.7z", "lokr add". Moves files into an AES-256 7z archive and DELETES the sources after verifying the archive holds them, so confirm the file list with the user first.
user-invocable: true
argument-hint: "<archive.7z> <path|'glob'>..."
---

# lokr:add

```bash
lokr add <ARCHIVE> <PATH|GLOB>...
```

**This deletes the source files.** After the write is verified, each source is unlinked directly (no trash, no `rkvr`). Before running it, show the user the exact files that will go in and get a yes, unless they already named them.

## Behavior

- Creates the archive if missing, or adds to it. A new archive needs a password: see `lokr:status` for the hand-off. The agent never supplies one.
- Quote globs so lokr expands them: `lokr add vault.7z '*.pdf'`. No match is an error and nothing is written.
- Entry names are the paths as typed, tar-style. `cd` to the folder and pass relative paths for short names; an absolute path stores the full path minus the leading `/`.
- A directory argument recurses. Empty directories are removed afterwards; the cwd never is.
- Same name and same content: no new entry (`unchanged`). Same name and new content: the entry is replaced.
- Output: `<archive>: added N, replaced N, unchanged N`.

## Refusals (exit 1, nothing written)

- symlinks, FIFOs, sockets, devices, `..` segments, the archive itself
- an entry under a name the archive holds as a file (`a` then `a/b`)
- an archive or source under `$XDG_RUNTIME_DIR/lokr/`
- an archive lokr did not write (plaintext header, weak KDF)

## Partial outcomes (exit 1)

- `archive written, durability not confirmed`: every source is kept. Rerun the same command.
- A source that changed during the write is kept and named in the output. It was not deleted.

A `<archive>.lokr-lock` file next to the archive is lokr's lock file. Leave it.
