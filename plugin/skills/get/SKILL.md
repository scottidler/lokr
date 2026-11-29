---
name: get
description: Use when the user wants one or a few files out of a lokr/7z archive, to keep - "pull the March statement out of the vault", "get trip/x.jpg from photos.7z", "lokr get". Writes the named entries into a directory the user names, laid out the way cp -r does, and never overwrites. The archive keeps its copy.
user-invocable: true
argument-hint: "[-o <dir>] <archive.7z> <name>..."
---

# lokr:get

```bash
lokr get [-o <DIR>] <ARCHIVE> <NAME>...
```

**This puts plaintext on disk for good.** Only `get` what the user asked for, into the directory they named. Never into the repo, `/tmp` or the scratchpad on your own. To read or edit in place use `lokr:checkout`; to see the names first use `lokr:ls`.

```bash example
lokr add box.7z notes.txt trip
mkdir out
lokr get -o out box.7z trip/sub/x.jpg
lokr get -o out box.7z trip
```

## Layout

Each name lands under its last segment, as `cp -r` does. DIR is `-o`, default the cwd, and must exist.

| Name | Lands at |
|---|---|
| `trip/sub/x.jpg` | `<DIR>/x.jpg` |
| `trip/sub` | `<DIR>/sub/...` |
| `trip` | `<DIR>/trip/...` |

- Names are literal, exactly as `lokr ls` prints them. A directory name takes its subtree.
- Files are written `0600`, directories `0700`.
- Output: `<archive>: wrote N into <dir>`, then the written paths relative to DIR.
- Needs the archive's password in the daemon. If it lacks the key, ask the user to run `lokr unlock <archive>` (see `lokr:status`). Never supply a password.

## Refusals (exit 1, nothing written)

- `<name> matches no entry in <archive>; did you mean <entry>?`: confirm the suggestion with the user before retrying.
- Two names with the same last segment (`a/IMG_0001.jpg b/IMG_0001.jpg`): the error says `... would both be written to ...`. Run one `get` per name with different `-o` directories.
- `... already exists; lokr get never overwrites, so nothing was written`: pick another `-o`, or ask the user. Never delete the user's file to make room.
- `cannot resolve output directory <dir>`: DIR does not exist; make it (with the user's say-so) or pick another.
- A target directly inside a watched folder: the watch would archive the file and delete it. Pick another directory.
