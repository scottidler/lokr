---
name: merge
description: Use when the user wants two lokr/7z archives combined or deduplicated - "merge old-vault.7z into vault.7z", "fold this archive into the main one", "dedupe these archives", "lokr merge". Decrypts SRC and merges it into DST under DST's password, keeping both versions of any conflicting entry. SRC is never modified or deleted.
user-invocable: true
argument-hint: "<src.7z> <dst.7z>"
---

# lokr:merge

```bash
lokr merge <SRC> <DST>
```

```bash example
lokr add inbox.7z todo.txt
lokr add box.7z notes.txt
lokr merge inbox.7z box.7z
```

- Dedupe key is entry name plus SHA-256 of contents. Same name and same content: one entry (`deduped`).
- Same name, different content: both kept; the incoming one is saved as `<stem>.lokr-<8 hex><.ext>` and the output names it.
- A re-merge of the same pair is a no-op (`added 0, renamed 0, deduped N`), and DST is not rewritten.
- Output: `merged <SRC> into <DST>: added N, renamed N, deduped N`.
- SRC and DST may have different passwords. Each one the daemon lacks needs `lokr unlock <archive>` from the user (see `lokr:status`). Never supply a password.
- SRC is never written or deleted. If the user wants SRC gone after the merge, that is a separate, explicit step for them.

## Refusals (exit 1, nothing written)

- DST missing (`no archive at`): merge never creates DST. Create it with `lokr:add` first if the user wants that.
- SRC and DST are the same archive.
- DST is not an archive lokr accepts (plaintext header or weak KDF).
- An incoming entry that would sit under a DST file of the same name.
