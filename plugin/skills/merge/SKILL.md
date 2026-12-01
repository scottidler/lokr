---
name: merge
description: Use when the user wants two lokr/7z archives combined or deduplicated - "merge old-vault.7z into vault.7z", "fold this archive into the main one", "dedupe these archives", "lokr merge". DST comes first: each SRC after it is decrypted and merged into DST under DST's password, keeping both versions of any conflicting entry. Each SRC is deleted after a verified merge.
user-invocable: true
argument-hint: "<dst.7z> <src.7z>..."
---

# lokr:merge

```bash
lokr merge <DST> <SRC>...
```

```bash example
lokr add inbox.7z todo.txt
lokr add box.7z notes.txt
lokr merge box.7z inbox.7z
lokr add a.7z report.pdf
lokr add b.7z docs
lokr merge box.7z a.7z b.7z
```

- DST is the first argument and the archive that remains; every argument after it is a SRC that is merged in and deleted. Getting the order wrong deletes the archive the user meant to keep, so confirm which archive remains before running.
- Several SRCs run as one merge each, in order, with one output line per SRC. The first SRC that fails stops the run: earlier SRCs are merged and deleted, later ones untouched, and the error reads `stopped at <SRC>; not merged: <SRC>, ...: <reason>`. Report which SRCs are still on disk.

- Dedupe key is entry name plus SHA-256 of contents. Same name and same content: one entry (`deduped`).
- Same name, different content: both kept; the incoming one is saved as `<stem>.lokr-<8 hex><.ext>` and the output names it.
- A merge that adds nothing (every entry already in DST) still deletes SRC; DST is not rewritten.
- Output: `merged <SRC> into <DST>: added N, renamed N, deduped N`, one line per SRC.
- SRC and DST may have different passwords. Each one the daemon lacks needs `lokr unlock <archive>` from the user (see `lokr:status`). Never supply a password.
- SRC is deleted once DST durably holds every entry. Tell the user before merging, since it is not undoable; no separate delete step is needed.
- A hard-linked SRC loses only the name given. SRC's cached key stays in the daemon, so a later `lokr:add` or watch batch at that path reuses SRC's password with no create prompt.
- If SRC could not be deleted, the output ends with `<SRC> merged but not deleted: <reason>`, or `<SRC> merged but not deleted (now at <left_at>): <reason>` when SRC was left under another name, and the exit is 1. DST is already correct; report where SRC is and why.

## Refusals (exit 1, nothing written)

Before any password is asked for:

- DST missing (`no archive at`): merge never creates DST. Create it with `lokr:add` first if the user wants that. A missing SRC is refused the same way.
- SRC and DST are the same archive, or a SRC is given twice.
- DST has a plaintext header.
- SRC is a symlink or not a regular file, or DST is.
- SRC is a lokr temp or delete staging file.
- SRC or DST sits under `$XDG_RUNTIME_DIR/lokr/`.

After the passwords, under both archive locks:

- SRC has a live checkout (`check it in first`): run `lokr:checkout`'s checkin, then merge.
- SRC or DST holds a delete marker (anti-item), or DST holds one name twice or an invalid entry name (`merge refuses it`).
- DST is not an archive lokr accepts (weak KDF).
- An incoming entry that would sit under a DST file of the same name.
