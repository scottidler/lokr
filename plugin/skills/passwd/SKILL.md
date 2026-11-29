---
name: passwd
description: Use when the user wants to change or rotate the password of a lokr/7z archive - "change the vault password", "rotate the password on statements.7z", "lokr passwd". Re-encrypts every block under a new password. The agent never handles a password: the user types it in their own terminal.
user-invocable: true
argument-hint: "<archive.7z>"
---

# lokr:passwd

```bash
lokr passwd <ARCHIVE>
```

**The agent cannot run this to completion.** It prompts for passwords, and the agent never types, reads, stores or pipes one. Tell the user to run `lokr passwd <archive>` in their own terminal. Without a tty the command fails with `no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin`; do not retry with `--password-stdin`.

```bash example
lokr add box.7z notes.txt
lokr passwd box.7z
```

## What the user will see

- The current password first, only when the daemon has no key for the archive; then the new password twice. A mismatch is refused with `passwords do not match`. (A script, not the agent, can pipe the lines `old` (only when no key is cached), `new`, `new` with `--password-stdin`.)
- Output: `changed the password of <archive>`.
- Every block is decoded to a private staging directory on tmpfs under `$XDG_RUNTIME_DIR/lokr/`, re-encrypted under the new password, and checked against the original hashes before the new archive replaces the old one. A failure leaves the old archive and the old key.

## Tell the user

- Other archives that shared the old password keep it and still open with it. Run `lokr passwd` on each to rotate them all.
- The old encrypted bytes stay in free space until overwritten; there is no secure erase.

## Refusals (exit 1, nothing changed)

- `not enough space in <dir> ...`: tmpfs lacks the archive's unpacked size. Free space in `$XDG_RUNTIME_DIR`; there is no disk fallback because plaintext never goes to disk.
- the archive has a live checkout: have the user check it in first (`lokr:checkout`).
- `no archive at <path>`, and an archive lokr did not write (plaintext header, weak KDF).
