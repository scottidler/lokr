---
name: ls
description: Use when the user wants to see what is inside a lokr/7z archive without taking anything out - "what's in statements.7z", "list the vault", "is march.pdf in the locker", "lokr ls". Lists entry names, kinds and sizes by reading only the archive header; nothing is decrypted to disk.
user-invocable: true
argument-hint: "[--format yaml|json] <archive.7z>"
---

# lokr:ls

```bash
lokr ls [--format yaml|json] <ARCHIVE>
```

Use this first, before `lokr:get`, `lokr:rm` or `lokr:mv`: it shows the exact entry names those commands take.

```bash example
lokr add box.7z notes.txt trip
lokr ls --format yaml box.7z
```

## Behavior

- Each entry has `name`, `kind` (`file` or `dir`) and, for a file, `size`. A directory has no size.
- YAML on a terminal, JSON when piped (the agent's default, with sizes in bytes); `--format yaml|json` overrides, in any case. YAML sizes are humanized in 1024 steps (`2.93 KiB`).
- Only the archive header is read, so nothing is written to disk and no block is decoded.
- An empty archive is `entries: []`. A list past 64 KiB is cut and ends with `more: M`, the count left out.
- Names are the stored names: a file added on its own is its file name, a file from a directory is `<dir>/<path>`.
- Needs the archive's password in the daemon. If it lacks the key, ask the user to run `lokr unlock <archive>` in their own terminal (see `lokr:status`). Never supply a password.

## Refusals (exit 1)

- `no archive at <path>`: ls never creates an archive.
- an archive lokr did not write (plaintext header, weak KDF): it is refused by name; tell the user.
