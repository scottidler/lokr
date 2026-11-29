---
name: mv
description: Use when the user wants entries renamed or moved inside a lokr/7z archive - "rename notes.txt to todo.txt in the vault", "move the March statements into 2024/", "reorganize the archive", "lokr mv". Changes names in the archive header without decrypting any data; the files are never extracted.
user-invocable: true
argument-hint: "<archive.7z> <from>... <to>"
---

# lokr:mv

```bash
lokr mv <ARCHIVE> <FROM>... <TO>
```

Renames or moves entries inside the archive, as `mv` does, with no block decoded. Show the user the old and new names and get a yes unless they already named them; `lokr ls --format yaml <ARCHIVE>` shows the current names (`lokr:ls`).

```bash example
lokr add box.7z notes.txt todo.txt trip
lokr mv box.7z notes.txt memo.txt
lokr mv box.7z memo.txt todo.txt docs/
lokr mv box.7z trip photos
```

## Behavior

- `TO` ending in `/`, or naming a directory of the archive: each `FROM` moves into it under its last segment (`lokr mv box.7z trip/a.jpg 2024/` gives `2024/a.jpg`). The trailing `/` creates the directory if it is missing.
- Otherwise there is exactly one `FROM`, renamed to `TO`.
- A directory takes its subtree. Missing parent directories are created.
- Output: `<archive>: moved N`, then one `<old> -> <new>` line per entry (a moved directory lists each of its entries).
- Needs the archive's password in the daemon. If it lacks the key, ask the user to run `lokr unlock <archive>` (see `lokr:status`). Never supply a password.

## Refusals (exit 1, nothing written)

- `<name> already exists in <archive>; nothing was moved`: the target is taken. Pick another name; do not `lokr rm` the existing one without asking.
- `moving several entries needs a directory: <to> is not a directory of <archive>; end it with / to create one`.
- `<from> is already <to>`, and a directory moved into itself (`cannot move trip into itself`).
- `<a> and <b> would both move to <target>`, and overlapping sources (`<a/b> is inside <a>, which is also moved; name only <a>`).
- `<from> matches no entry in <archive>; did you mean <entry>?`: confirm the suggestion with the user before retrying.
- the archive has a live checkout (`has a live checkout (<id>); check it in first`): have the user check it in (`lokr:checkout`).
