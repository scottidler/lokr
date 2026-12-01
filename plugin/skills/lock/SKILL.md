---
name: lock
description: Use when the user wants lokr to forget a password now - "lock the vault", "lock everything before I leave", "drop the key for statements.7z", "lokr lock". Drops the daemon's cached key for one archive, or for every archive with --all. Unlocking again is the user's job, in their own terminal.
user-invocable: true
argument-hint: "<archive.7z> | --all"
---

# lokr:lock

```bash
lokr lock <ARCHIVE>
lokr lock --all
```

```bash example
lokr add box.7z notes.txt
lokr lock box.7z
lokr unlock box.7z
lokr lock --all
```

## Behavior

- `lokr lock <archive>` drops that archive's cached key and prints `locked <archive>`. The archive needs `lokr unlock <archive>` before its next operation, even when another unlocked archive shares its password. Those other archives keep their keys.
- `lokr lock --all` drops every key. With none cached it prints `nothing to lock`.
- A watcher of a locked archive goes to `waiting for key`, as after a daemon restart. `lokr status` shows it (`lokr:status`). It resumes after the next `lokr unlock <archive>`.
- A checkout of a locked archive is deleted at expiry, edits included, unless the archive is unlocked again first. Check it in before locking (`lokr:checkout`) when the user has edits to keep.
- The daemon also drops every key on its own when the machine sleeps, when the user's screen locks (after saving each checkout's edits), and after `keys.idle-timeout` (default 60m) without use. The idle timeout never drops a running watch's archive key. An archive can already be locked when the user did not ask; the next command then needs `lokr unlock`.
- Naming neither an archive nor `--all`, or both, is a usage error (exit 2).

## After locking

Unlocking needs the password, which the agent never handles. Tell the user to run this in their own terminal when they want the archive back:

```bash
lokr unlock <archive>
```

Do not lock on your own initiative: it interrupts watchers and the user's other work. Run it when the user asks.
