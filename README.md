# lokr

An encrypted 7z locker. A CLI plus a user daemon over AES-256 7z archives.

- `add` moves files into an archive and deletes the sources once the archive is proven to hold them.
- `ls` lists what an archive holds; `get` writes chosen entries out of it.
- `mv` renames and moves entries inside an archive; `passwd` changes its password; `lock` drops its cached key.
- `checkout` decrypts an archive to tmpfs for a set time. The daemon deletes the plaintext at expiry.
- `merge` dedupes one or more archives into the first one named, deleting each one merged in.
- `rm` removes entries from an archive.
- The daemon watches folders and archives new files.
- You type the password once. The daemon holds it, ssh-agent style, and later steps reuse it.

This is per-file custody while the machine is unlocked. Both disks are expected to be LUKS, so it is not about disk theft. Windows and macOS are not supported: it needs Linux, a systemd user session, and `$XDG_RUNTIME_DIR` on tmpfs.

## Install

Run these in order:

1. `otto install` builds a release and installs `lokr` and `lokr-daemon` into `~/.cargo/bin`. If `lokr-daemon` is running it is stopped first and started again after, which drops every cached key (`keys dropped: run lokr unlock <archive>`). A tagged release ships both binaries in Linux amd64 and arm64 tarballs.
2. Write `~/.config/lokr/lokr.yml`. Start from `lokr.example.yml`.
3. `lokr daemon install` writes `~/.config/systemd/user/lokr-daemon.service` pointing at the `lokr-daemon` beside the `lokr` you ran, then enables and starts it. With `lokr --config <file> daemon install`, the unit starts the daemon with `--config <file>` (resolved to an absolute path), so the service reads the same config. Run the installed `lokr`, not a `target/` build: that is refused. Re-running it overwrites the unit, and `lokr daemon uninstall` removes it. `lokr daemon status` shows the unit state and whether the socket answers.
4. Run `/cli-shakedown` against the installed service.

The unit holds no secrets and no `Environment` line. It sets `TimeoutStopSec=5min` to give the daemon a longer window to write back edits at stop. That widens the window; it does not close it (see the durability boundary).

If the daemon is not running, `lokr` exits 1 with `no lokr daemon at <socket>; run lokr daemon install, or lokr daemon start`. There is no direct mode: crypto and keys live only in the daemon.

## Commands

```
lokr add [--replace] <ARCHIVE> <PATH|GLOB>...
lokr ls [--format yaml|json] <ARCHIVE>
lokr get [-o|--output <DIR>] <ARCHIVE> <NAME>...
lokr checkout <ARCHIVE> [--for <DURATION>]
lokr checkin [--prune] <ID|ARCHIVE>
lokr merge <DST> <SRC>...
lokr rm [--glob] <ARCHIVE> <NAME|PATTERN>...
lokr mv <ARCHIVE> <FROM>... <TO>
lokr unlock <ARCHIVE>
lokr passwd <ARCHIVE>
lokr lock <ARCHIVE> | --all
lokr status [--format yaml|json]
lokr daemon install|uninstall|start|stop|restart|status
global: --config <FILE>
before the command: --password-stdin (lokr --password-stdin add ...)
```

`lokr <command> --help` shows the same material with worked examples. Errors are one line on stderr, `Error: <what went wrong; what to do>`, exit 1. The full report, with its source location, goes to the log file. Archive paths are shown canonical (no `..`), and times in local time (`2026-11-28 17:07 PST`).

Fenced `bash example` blocks in this README and in `plugin/skills/*/SKILL.md` are run against a sandbox daemon by `otto scenarios`, so a stale example fails the build. A block is self-contained: it runs in a fresh directory holding `notes.txt`, `todo.txt`, `report.pdf`, `docs/a.txt` and `trip/` (`IMG_0001.jpg`, `IMG_0002.jpg`, `sub/x.jpg`), and every password prompt is answered with the same fixture password.

### lokr add

Moves files into an archive and deletes each source once the archive is proven to hold it. It creates the archive if it is missing, without extracting anything to disk.

```bash example
lokr add box.7z notes.txt trip
lokr add box.7z '*.pdf'
echo changed >notes.txt
lokr add --replace box.7z notes.txt
```

- A quoted argument that is not an existing path and contains `*`, `?` or `[` is expanded by lokr against its cwd. Zero matches is an error and nothing is written.
- Entry names come from where the file really is, never from how you typed it. A file is stored as its file name; a directory as its own name and the paths under it:

  | Argument | Entry name |
  |---|---|
  | file `~/Downloads/IMG_0006.jpg` | `IMG_0006.jpg` |
  | directory `~/Pictures/trip` | `trip/IMG_0001.jpg`, `trip/sub/x.jpg` |
  | `.` in `~/Pictures/trip` | `trip/...` (the directory's own name) |
  | `docs/` (trailing slash) | same as `docs` |
  | `../notes.txt` | `notes.txt` |
  | `/` | refused: it has no name |

- A new archive reads its password twice (the password and a confirmation). `--password-stdin` reads those as two lines: `printf '%s\n' "$PW" "$PW" | lokr --password-stdin add box.7z notes.txt`. A mismatch is refused with `passwords do not match`, a missing second line with `no confirmation line`, and nothing is written.
- Refusals, all before anything is written: two sources in one add with the same entry name (`a/notes.txt b/notes.txt`, naming both; so is one file given twice, directly and through its directory), a symlink, a FIFO, socket or device, the archive itself, lokr temp files, anything under `$XDG_RUNTIME_DIR/lokr/`. The archive itself may not live under `$XDG_RUNTIME_DIR/lokr/` either (the daemon clears its staging there); the same holds for a merge SRC or DST and a watch archive.
- Same name and same content adds no entry (`unchanged`); the source is still deleted.
- Same name and different content keeps both. The incoming file is stored as `<stem>.lokr-<first 8 hex of sha256><.ext>`, or the full 64-hex hash if that name is taken too. A name that would pass 255 bytes has its stem cut to fit.
- `--replace` replaces the entry instead: the file on disk wins regardless of mtime. A directory added onto an archived file of the same name is refused unless `--replace` is given.
- Output: `<archive>: added N, replaced N, unchanged N`, then one indented line per added or kept-both entry, so you see the names to use with `ls`, `get` and `rm`. A kept-both one reads `  notes.lokr-1170c893.txt  (kept both: notes.txt already held different bytes)`. Replaced entries are counted, not listed. The list stops at 64 KiB of names with `... and M more`.
- Before any source is deleted, lokr re-opens the new archive and checks that its inventory equals what it meant to write. Each source is renamed to a private name, hashed, and unlinked only if it matches what the archive holds. A source that changed meanwhile is kept, named, and `lokr add` exits 1.
- If the archive was written but the directory fsync failed, every source is kept and `lokr add` exits 1 with `archive written, durability not confirmed`.
- Deletes are direct unlinks. They are not `rkvr`, and there is no secure overwrite: it does not work on SSD or journaled ext4.
- lokr writes only to archives it accepts: an encrypted header and AES with a key-derivation cost of 2^19 or more on every block. Anything else is refused by name.
- The archive is the only thing lokr leaves beside it. The per-archive write lock lives in `$XDG_RUNTIME_DIR/lokr/locks/`, named by a hash of the archive's path.

### lokr ls

Lists every entry: name, kind (`file` or `dir`) and size. It reads only the archive header, so nothing is decrypted to disk. Output is YAML on a terminal and JSON when piped; `--format yaml|json` (any case) overrides. YAML sizes are humanized in 1024 steps (`2.93 KiB`), JSON sizes are bytes, and a directory has no size. An empty archive prints `entries: []`. Past 64 KiB of entries the list is cut and `more: M` says how many were left out.

```bash example
lokr add box.7z notes.txt trip
lokr ls box.7z
lokr ls --format yaml box.7z
```

```
entries:
- name: notes.txt
  kind: file
  size: 2 B
- name: trip
  kind: dir
- name: trip/IMG_0002.jpg
  kind: file
  size: 2.93 KiB
```

### lokr get

Writes the named entries into DIR (`-o`/`--output`, default the cwd; it must exist), the way `cp -r` lays them out: each name lands under its last segment.

| Name | Lands at |
|---|---|
| `trip/sub/x.jpg` | `<DIR>/x.jpg` |
| `trip/sub` | `<DIR>/sub/...` |
| `trip` | `<DIR>/trip/...` |

```bash example
lokr add box.7z notes.txt trip
mkdir out
lokr get -o out box.7z trip/sub/x.jpg
lokr get -o out box.7z trip
lokr get box.7z notes.txt
```

- Names are taken literally, as `ls` prints them. A directory name takes its subtree; a selected directory entry is created empty.
- Two names with the same last segment (`a/IMG_0001.jpg` and `b/IMG_0001.jpg`) would land on one target, so the whole `get` is refused (`... would both be written to ...`) and nothing is written. Get them one at a time with different `-o` directories.
- Files are written 0600, directories 0700.
- It never overwrites. Every target is checked before the first write; if anything is already at a target, or a non-directory is in the way of one, nothing is written (`... already exists; lokr get never overwrites, so nothing was written; ...`). A file that appears after the check is still never overwritten, and whatever this `get` already wrote is removed.
- A target whose parent directory is a watched folder is refused: the watch would archive the file and delete it.
- Only the compressed blocks holding a selected entry are decoded.
- Prints `<archive>: wrote N into <dir>` and the written paths, relative to DIR.

### lokr checkout

Extracts to `$XDG_RUNTIME_DIR/lokr/checkouts/<id>/` (tmpfs). It prints only the directory on stdout, so `cd "$(lokr checkout x.7z)"` works. The id, the expiry (local time) and the durability line go to stderr. `--for` takes a humantime duration (`30m`, `2h 30m`); the default comes from the config. A failed extract removes the partial directory and exits 1.

No plaintext outlives its expiry. At expiry the daemon writes edited and new files back, then deletes the directory. When it cannot write them back (no key cached after `lokr lock` or a daemon restart, or a write-back that fails), it deletes the directory anyway, edits included, and logs how many files were lost. Check in before locking an archive or restarting the daemon to keep the edits.

```bash example
lokr add box.7z notes.txt
dir=$(lokr checkout box.7z --for 30m)
echo more >>"$dir/notes.txt"
lokr checkin box.7z
```

An archive has at most one live checkout. A second `lokr checkout` of the same archive returns the same directory, edits included, and moves its expiry to the later of the current one and now plus `--for`; it never shortens it. A checkout that has expired is not reused. `rm`, `mv` and `passwd` refuse an archive that has a live checkout (`has a live checkout (<id>); check it in first`).

### lokr checkin

Takes a checkout id, or the archive path: an argument that names an existing file is the archive, an 8-hex-digit argument is an id, and anything else is `no archive at <path>`. An archive with no checkout, or with more than one (an expired one still being written back beside a new one), is an error that says what to run. It runs the expiry action now: unchanged files are unlinked, edited and new files are written back, then the directory is removed. Prints `checked in <id>: N file(s) written back`.

Files you deleted from the checkout stay in the archive: checkin lists them (a deleted directory stands for its subtree) and prints the `lokr rm` line that removes them. If lokr itself removed unchanged files from the checkout (a checkin that gave up because files kept changing does), it cannot tell your deletions from its own, so it names none and says so (`lokr removed unchanged files from this checkout itself, so it cannot tell which files you deleted; ...`); check with `lokr ls`. Only files are tracked: an empty directory you remove from the checkout stays in the archive even with `--prune`, as one you create is not written back. If the archive entry also changed since checkout, both are kept and the checked-out version is renamed `<stem>.lokr-<first 8 hex of sha256><.ext>`.

With `--prune`, checkin removes the deleted files in the same write instead, and prints `<archive>: pruned N` and their names:

```bash example
lokr add box.7z docs trip
cd "$(lokr checkout box.7z)"
rm docs/a.txt
cd "$OLDPWD"
lokr checkin --prune box.7z
```

`--prune` refuses, writes nothing back and exits 1 (`... changed since the checkout; pruned nothing`) when the archive changed since the checkout, or when lokr itself removed a file from the checkout. Expiry and shutdown never prune. A finished checkout cannot be pruned afterwards (`has no checkout`): the daemon keeps no record of what it lost, so remove the file with `lokr rm <archive> <name>`.

### lokr merge

Merges each SRC into DST, in the order given, and deletes each SRC once DST durably holds every entry of it. DST comes first: it is the archive that remains, under its own key. Each SRC is decrypted with its own password. The dedupe key is path plus SHA-256 of contents. Same name and same content is one entry. Same name and different content keeps both, the incoming entry renamed `<stem>.lokr-<first 8 hex><.ext>`; if that name is also taken by other content, the full 64-hex hash is used. Merging again after SRC is gone fails with `no archive at`.

```bash example
lokr add inbox.7z todo.txt
lokr add box.7z notes.txt
lokr merge box.7z inbox.7z
lokr add a.7z report.pdf
lokr add b.7z docs
lokr merge box.7z a.7z b.7z
```

- Several SRCs are one merge each, run in order; the output is one merge line per SRC. The first SRC that fails stops the run: the SRCs before it are merged and deleted, the ones after it are untouched, and the error reads `stopped at <SRC>; not merged: <SRC>, ...: <reason>`, exit 1. A SRC given twice is refused before anything is written.

- DST must exist and must be an archive lokr accepts. A missing DST is an error, not a new archive.
- SRC may be any readable 7z. SRC is deleted after a verified merge: lokr re-reads DST, checks it holds every SRC entry, then unlinks SRC. A merge that adds nothing (every entry already in DST) deletes SRC too.
- If SRC cannot be deleted, or changed during the merge, it is kept: the merge line prints, then `<SRC> merged but not deleted: <reason>`, or `<SRC> merged but not deleted (now at <left_at>): <reason>` when it was left under another name, and the exit is 1. DST already holds the entries.
- Refused before any password, with nothing written: a symlink or non-regular SRC or DST, a lokr temp or delete staging file as SRC, SRC or DST under `$XDG_RUNTIME_DIR/lokr/`, SRC and DST being the same archive, a missing SRC or DST (`no archive at`), and a DST with a plaintext header.
- Refused after the passwords, under both archive locks, with nothing written: SRC with a live checkout (`check it in first`), an archive holding a delete marker (anti-item), a DST holding one name twice or an entry name lokr cannot read out, and a DST lokr does not accept (weak KDF).
- A hard-linked SRC loses the one name you gave; the other links and their data stay.
- SRC's cached key stays in the daemon until it idles out, so a later `lokr add` or watch batch at SRC's path reuses SRC's password with no create prompt. The watch inbox flow relies on this.
- You are prompted at most once per archive: each merge asks for SRC's password first, then DST's, and a cached key is never asked for again. `--password-stdin` reads those lines in the same order.
- Decrypted SRC entries are staged under `$XDG_RUNTIME_DIR/lokr/merge/` (tmpfs) and removed when the merge ends.

### lokr rm

Removes entries from an archive through the same write path and verify-after-write gate as `add`.

```bash example
lokr add box.7z notes.txt todo.txt trip
lokr rm box.7z notes.txt
lokr rm --glob box.7z 'trip/*.jpg'
lokr rm box.7z trip
```

- Operands are classified by syntax alone. Without `--glob`, each operand is a literal entry name, and `*`, `?` and `[` are ordinary characters: `report[1].pdf` removes only itself. With `--glob`, each operand is a pattern. Names are normalized (leading `/` and `.` segments dropped); a `..` segment is refused.
- Selecting a path removes its subtree: the entry itself and everything under `<path>/`, whether or not the archive holds a dir entry for it. `docs` never takes `docs2/x`.
- `--glob` syntax: `*`, `?` and `[...]` stay within one path segment, `**` crosses segments. `dir/**` removes everything under `dir` except a hidden name (leading `.`) directly under it and that name's subtree, and not a `dir` entry itself: it keeps `dir/.private` but removes `dir/visible/.private`, because `dir/visible` is selected and takes its whole subtree. Use the literal `dir` for the whole subtree, hidden names included. A hidden segment (leading `.`) is matched only by a pattern segment with a literal leading `.`, `**` included, so `--glob '*.pdf'` keeps `.hidden.pdf` and `--glob '.*.pdf'` removes it.
- An operand that matches no entry is an error naming it, and nothing is written, even if other operands matched. A retry of a finished `rm` therefore fails with `matches no entry`. A literal operand that looks like a pattern (`*`, `?` or `[`) also gets `; pass --glob to match it as a pattern`; `get` has no `--glob` and never says so. A literal operand gets a hint: `; did you mean <name>?`, an entry with the same file name first (this finds an entry stored under a long path by an older build), else the closest name. `get` and `mv` give the same hint.
- Refused while the archive has a live checkout (`lokr checkin` it first): otherwise the removed entry would come back at checkin. Also refused: a missing archive and a plaintext-header archive (both before any password prompt).
- Prints `<archive>: removed N` and the removed names, up to 64 KiB of them, then `... and M more`.
- Removing the last entry leaves a valid empty archive; the archive file is never deleted.
- No secure erase. The old archive's encrypted bytes stay in free space until overwritten, same as deleted sources.

### lokr mv

Renames or moves entries inside an archive, as `mv` does, without decoding a block: only the header names change, and the verify-after-write gate checks every entry against its source position. A directory takes its subtree, and missing parent directories are created.

```bash example
lokr add box.7z notes.txt todo.txt trip
lokr mv box.7z notes.txt memo.txt
lokr mv box.7z memo.txt todo.txt docs/
lokr mv box.7z trip photos
lokr mv box.7z photos/sub/x.jpg photos/
```

- `TO` ending in `/`, or naming a directory of the archive, moves each `FROM` into it under its last segment: `lokr mv box.7z trip/a.jpg 2024/` gives `2024/a.jpg`. The trailing `/` also creates the directory when it is missing.
- Otherwise there is exactly one `FROM`, renamed to `TO`. Several `FROM`s with a `TO` that is neither a directory nor ends in `/` is refused (`moving several entries needs a directory: ... end it with / to create one`).
- Refused before any write, naming the entries: a target that already exists (`zz.txt already exists in <archive>; nothing was moved`), `FROM` equal to its target, a directory moved into itself, two sources landing on one target (`a/n.txt and n.txt would both move to x/n.txt`), overlapping sources (`a/n.txt is inside a, which is also moved; name only a`), a `FROM` that matches no entry (with the `did you mean` hint), and a live checkout.
- Prints `<archive>: moved N` and one `<old> -> <new>` line per entry, up to 64 KiB of them.

### lokr unlock

Hands the daemon a key without doing an operation. This is how a watch archive gets its key. It also works for an archive that does not exist yet: the key is cached and used when the archive is created. The daemon drops the key after `keys.idle-timeout` (default `60m`) without use, except a running watch's archive key, and drops every key when the machine sleeps or your screen locks (after saving each checkout's edits); see the custody model. A missing archive prints `unlocked <archive> (new: the first add creates it with this password)`, and `--password-stdin` reads its password twice (two lines that must match).

```bash example
lokr unlock fresh.7z
lokr add fresh.7z notes.txt
lokr lock fresh.7z
lokr unlock fresh.7z
```

### lokr passwd

Changes an archive's password and prints `changed the password of <archive>`.

```bash example
lokr add box.7z notes.txt
lokr passwd box.7z
lokr lock box.7z
lokr unlock box.7z
```

- Prompt order: the current password first, only when no key is cached; then the new one twice. With `--password-stdin` that is the lines old (only when not cached), new, new: `printf '%s\n' "$OLD" "$NEW" "$NEW" | lokr --password-stdin passwd box.7z`. A mismatch is refused with `passwords do not match`.
- Every block is decoded to a private staging dir under `$XDG_RUNTIME_DIR/lokr/` (tmpfs), hashed, re-encrypted under the new password one block per source block, and checked against those hashes before the new archive replaces the old one; a failure leaves the old archive and its old key.
- The staging needs the archive's unpacked size free, or it is refused with `not enough space in <dir> ...`. There is no disk fallback: plaintext never goes to disk.
- Refused while the archive has a live checkout.
- Only this archive's cached key changes: other archives that shared the old password keep it, and still open with it. Run `passwd` on each one to rotate them all.

### lokr lock

Drops an archive's cached key now, instead of at daemon exit, and prints `locked <archive>`. The archive needs `lokr unlock` again before its next operation, even when another unlocked archive shares its password; those other archives keep their keys. `lokr lock --all` drops every key (`nothing to lock` when none is cached).

```bash example
lokr add box.7z notes.txt
lokr lock box.7z
lokr unlock box.7z
lokr lock --all
lokr status
```

A watcher of a locked archive goes to `waiting for key`, as after a restart; `lokr unlock <archive>` resumes it. A checkout of a locked archive is deleted at expiry, edits included, unless the archive is unlocked again first; check it in before locking to keep its edits. Locking an archive that holds no key still prints `locked`; naming neither an archive nor `--all`, or both, is a usage error (exit 2).

### lokr status

Lists unlocked archives (names only), checkouts (id, archive, expiry in local time, `unsaved-edits`, and `fix: lokr unlock <archive>` when the archive has no key cached, since edits made then are deleted at expiry without one), watchers, and `memory`: whether the daemon's memory is locked out of swap (see Swap and hibernation). Same format rule as `ls`: YAML on a terminal, JSON when piped, `--format yaml|json` overrides. Each watcher has a `state`, a `pending` count of files waiting to be archived, and a `reason` line when it is `key error` or `inactive`, and a `fix` line when one applies:

| state | means | fix |
|---|---|---|
| `watching` | the daemon has the archive's key | none |
| `waiting for key` | no key cached; files stay in place | `lokr unlock <archive>` |
| `key error` | resolving the key failed | fix the key error in `reason`, then `lokr unlock <archive>` |
| `inactive` | the watch never started (missing path, bad entry) | fix that watch entry in the lokr config, then `lokr daemon restart` |

```
watchers:
- path: ~/Downloads
  archive: ~/Downloads/statements.7z
  state: waiting for key
  pending: 1
  fix: lokr unlock ~/Downloads/statements.7z
memory: not locked (RLIMIT_MEMLOCK is 8 MiB; see README "Swap and hibernation")
```

In JSON, `memory` is `"locked"` or `{"not-locked":{"limit":8388608}}`, the hard `RLIMIT_MEMLOCK` in bytes.

### lokr daemon

`lokr daemon install|uninstall|start|stop|restart|status` manages the systemd user unit (see Install), so you never need `systemctl --user` for lokr.

| Subcommand | What it does |
|---|---|
| `install` | writes the unit for the `lokr-daemon` beside this `lokr`, then enables and starts it |
| `uninstall` | disables and stops the unit, then removes it |
| `start` | starts the installed unit |
| `stop` | stops it; every cached key is dropped |
| `restart` | restarts it, to pick up a config change; every cached key is dropped |
| `status` | the unit state and whether the daemon's socket answers |

`start`, `stop` and `restart` refuse with `lokr-daemon is not installed: no <unit>; run lokr daemon install` when there is no unit. After a `stop` or `restart`, run `lokr unlock <archive>` again. An unreachable user bus (ssh without a session, a sandbox) is a named error.

### Paths, passwords and prompts

A path under your home directory reads `~/...` on every line lokr prints and in every error, the daemon's included. JSON (`ls`, `status`) and `checkout`'s stdout dir keep the full canonical path, for scripts.

**No terminal.** Without a tty and without `--password-stdin`, a command that needs a password the daemon lacks fails with `Error: no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin`.

**--password-stdin.** Reads one line per prompt, in prompt order, instead of the tty. A line longer than 4096 bytes is refused. A new archive reads two lines, the password and its confirmation, and refuses a mismatch (`passwords do not match`) or a missing second line (`no confirmation line`) before anything is written. An existing archive reads one line; `passwd` reads old (when no key is cached), new, new. It exists for scripts and the end-to-end tests. The tty prompt is the default.

Logs go to `~/.local/share/lokr/logs/lokr.log` and `lokr-daemon.log`, at info and above unless `RUST_LOG` says otherwise.

## Recipes

Lock a folder away, then take one file back out:

```bash example
lokr add photos.7z trip
lokr ls photos.7z
mkdir out
lokr get -o out photos.7z trip/sub/x.jpg
```

Edit a file in the archive:

```bash example
lokr add box.7z notes.txt
cd "$(lokr checkout box.7z --for 15m)"
echo more >>notes.txt
cd "$OLDPWD"
lokr checkin box.7z
```

Rotate a password:

```bash example
lokr add box.7z notes.txt
lokr passwd box.7z
```

Reorganize an archive without extracting it:

```bash example
lokr add box.7z notes.txt todo.txt trip
lokr mv box.7z notes.txt todo.txt docs/
lokr mv box.7z trip photos
lokr ls box.7z
```

Drop a file you deleted from a checkout:

```bash example
lokr add box.7z docs
cd "$(lokr checkout box.7z)"
rm docs/a.txt
cd "$OLDPWD"
lokr checkin --prune box.7z
```

Lock up before leaving the machine:

```bash example
lokr add box.7z notes.txt
lokr lock --all
lokr status
```

After `lock --all`, every archive needs `lokr unlock <archive>` again, and watchers wait for their keys.

## Config

`~/.config/lokr/lokr.yml`. `lokr.example.yml` in this repo is the annotated reference, and a unit test parses it, so it cannot drift from the code. Keys are kebab-case. A malformed file or an unknown key is an error, never silent defaults. With no config file at all, defaults apply.

- `checkout.default-duration`: how long a checkout lives (humantime). `lokr checkout --for` overrides it.
- `watch`: one entry per folder, each with `path`, `patterns` (globset, matched against the file name), `archive` (created in `path`), and `debounce`.

Watch behavior:

- Watching is non-recursive. Only files directly in `path` are archived, and entries are named by file name, as `add` names them.
- A file arriving under a name the archive already holds with different bytes is kept both ways, never replaced: a re-downloaded `statement.pdf` is stored as `statement.lokr-<8 hex>.pdf`, and the daemon log names it.
- `~` expands to the home directory in `path`.
- A file is archived only after its size and mtime have stayed unchanged for `debounce`. A file still being written, or one that a writer reopens, waits.
- Every configured watch archive, lokr temp files, and lokr's runtime dir are never archived, so a write does not retrigger itself and two watches on one folder never archive each other's archive.
- `archive` must land directly in `path`: an absolute path, `../x.7z` or `sub/x.7z` is logged as an error and `lokr status` shows that watcher `inactive`.
- On startup, and after an inotify queue overflow, the daemon scans and picks up files that had no event.
- A watch `path` that does not exist at startup is logged and skipped, and `lokr status` shows it `inactive`. The other watchers run.
- If the daemon has no key for the watch archive, the files stay in place, a warning is logged per batch, `lokr status` shows `waiting for key` with the pending count, and the batch is archived on the next `lokr unlock` of that archive. Run `lokr unlock <archive>` once after each daemon start.
- A batch that `add` refuses (for example a file that became a symlink) is logged and dropped from the pending set. Its files stay on disk and are tried again on their next event, a rescan, or a restart.

## Custody model

- The password goes from the tty or stdin into one message on a unix socket, `$XDG_RUNTIME_DIR/lokr/daemon.sock` (at most 107 bytes; a longer `XDG_RUNTIME_DIR` is refused by both bins with `too long for a unix socket`). The directory is mode 0700, the socket is 0600, and the daemon checks the peer's uid with `SO_PEERCRED` before reading a byte.
- All crypto runs in `lokr-daemon`, never in the CLI. It holds one key per archive in `mlock`ed, zeroizing memory.
- The daemon is non-dumpable (`PR_SET_DUMPABLE 0`) and sets `RLIMIT_CORE` to 0. If either call fails, it exits 1.
- Only one daemon runs per user: it takes an exclusive lock on `daemon.lock` first.
- On a cache miss for an archive, the daemon tries its cached keys against the archive header before it asks you. A match is cached for that archive. Otherwise you are prompted once. A wrong password is an error, not a retry loop.
- A key is dropped after `keys.idle-timeout` (default `60m`) without use. Any command that uses it, and each watch batch, restarts that clock. The key of an archive with a live checkout is kept until the checkout ends, because its write-back needs it. The key of a running watch's archive is never idled out either, so the watch keeps archiving with no one at the keyboard; `lokr lock`, sleep, the screen lock and a daemon stop still drop it. `lokr lock <archive>` (`lokr lock --all` for every key) drops keys at once, and stopping the daemon drops every key too.
- A watcher does not hold its key: with no batch for the timeout, the key goes and new files wait unarchived (`waiting for key`) until `lokr unlock`.
- sevenz-rust2 keeps the last derived AES key in a private static. The daemon overwrites it each time the last operation in flight ends, so no derived key outlives the operation that made it. A repeated command on one archive derives its key again.
- Sleep: the daemon holds a logind delay inhibitor. On `PrepareForSleep` it saves every live checkout's edits, then drops every key and refuses to cache a new one until the machine wakes. The save has a deadline (logind's `InhibitDelayMaxUSec` minus 5s), and the keys go at the deadline whether or not the save finished. A checkout not saved by then keeps its edits on tmpfs only; `lokr status` shows it with `fix: lokr unlock <archive>`, and with no key at its expiry it is deleted.
- Screen lock: when logind says your session is locked (`LockedHint`, or a `Lock` signal), the daemon saves every live checkout, then drops every key. Another user's session locking does nothing, but a lock on a session the daemon cannot read counts as yours, so it drops the keys too. After a sleep or a lock, run `lokr unlock <archive>` again.
- The daemon does not start without logind, and if it loses logind later it saves, drops every key and exits 1, so a restart (`Restart=always`) brings it back watching again.
- Freed memory is wiped: a global allocator zeroes every heap block before it is freed, so a dropped password or derived key does not linger in freed heap.
- Memory lock: the daemon calls `mlockall` at startup when the hard `RLIMIT_MEMLOCK` is unlimited, and `lokr status` says `memory: locked`. Under a finite limit it runs and says `memory: not locked` (see Swap and hibernation).
- The password is never logged. `Debug` output of an unlock or passwd request prints `<redacted>`, and a test checks the log files for the password bytes.
- Threat model: other local users and stray plaintext. Limits that stay: root can read the daemon's memory, and so can anyone who has your unlocked session (a debugger attached as you). Someone with physical control of the machine while it is running and unlocked has the same access you do. Dropping keys on sleep and lock shrinks the window to the time you are at the machine; it does not defend a running, unlocked one. A tampered boot chain and a weak password are out of scope too. An operation still running when keys drop keeps its own copy of the key until it ends; the copy is wiped when freed.

### Shared archives are not supported

The archive lock lives in your own `$XDG_RUNTIME_DIR`, so it serializes your daemon's writers only. Before it publishes a new archive or deletes a source, lokr checks that the archive is still the file it opened (device, inode, size, mtime); a change it sees is an error, and nothing is published or deleted. That check catches a change, it does not serialize: two writers in different lock domains (two users, or two hosts on a network share) can both pass it before either renames, and the later rename wins, losing the other's update. Keep each archive to one user on one machine.

### Swap and hibernation: an operator precondition

Keys leave the daemon before any sleep, hibernation included, and freed copies are zeroed, so what can still reach disk is data in use: checkout files on tmpfs, which swap can page out, and, when memory is not locked, a live derived key or cloned password buffer paged out in the middle of an operation. sevenz-rust2's cipher state is wiped only when it is freed. Non-dumpable plus a zero core limit keeps all of it out of core dumps.

`lokr status` shows `memory: locked` or `memory: not locked` with the limit. On a stock desktop the hard `RLIMIT_MEMLOCK` is 8 MiB, below the daemon's own size, so `mlockall` cannot succeed and the daemon runs `not locked`: it locks only the pages that hold its copy of the password. The residuals above are then live, and swap must stay encrypted. lokr cannot check any of this for you, so make sure of it:

- Swap is encrypted or absent. Swap on a LUKS root passes. zram with no backing device passes.
- Hibernation is disabled, or its image is on an encrypted device. Check that `/sys/power/disk` shows `[disabled]`.

If either fails, key material and checkout plaintext can reach unencrypted disk.

### Machine hardening

These are yours to do; lokr changes none of them:

- Lock memory: a root-owned drop-in, `/etc/systemd/system/user@.service.d/memlock.conf`, holding `[Service]` and `LimitMEMLOCK=infinity`. Then `systemctl daemon-reload`, log out and back in, and `lokr daemon restart`. `lokr status` should then say `memory: locked`. This closes the swap residual above.
- Encrypted swap, or none (see above).
- Hibernation off.
- A screen lock that sets logind's `LockedHint`, and a short auto-lock, since the screen lock is what drops the keys while you are away.
- A strong archive password: the KDF slows guessing, it does not stop it.
- Kernel lockdown in `confidentiality` mode (`lockdown=confidentiality` on the kernel command line, or Secure Boot with a kernel that enforces it), so root cannot read kernel or process memory through `/dev/mem`, `/proc/kcore` or kprobes.
- `kernel.yama.ptrace_scope=3` (a `sysctl.d` drop-in), so no process, yours or root's, can attach a debugger to the daemon. It cannot be lowered again without a reboot.
- AMD SME (Secure Memory Encryption) on in firmware where the CPU has it, so RAM contents are encrypted against a cold-boot read.
- LUKS unlocked by TPM plus a PIN (`systemd-cryptenroll --tpm2-device=auto --tpm2-with-pin=yes`), so a stolen, powered-off machine does not boot to a disk anyone can read.

## Checkout durability boundary

An edit in a checkout is safe only after a successful `lokr checkin <archive>` or an expiry write-back. Until then it lives on tmpfs, and it is lost on reboot, crash or power loss. `lokr checkout` prints this on every run, and `lokr status` flags checkouts with unsaved edits.

Expiry is not a guarantee either:

- On SIGTERM the daemon writes back edited and new files with the keys it has, then keeps the checkout. systemd can kill a long write at the stop timeout. The unit sets `TimeoutStopSec=5min`, which widens that window and does not close it.
- With no key cached at expiry (a daemon that restarted and was not unlocked, `lokr lock`, a screen lock or a sleep), or a write-back that fails (an unreadable archive, a full disk), the checkout is deleted anyway, edits included, and the daemon logs how many files were lost. Only a delete that fails keeps the checkout; it is logged and retried every 30 seconds. Run `lokr unlock <archive>` before a checkout expires to keep its edits.
- If the archive was deleted or moved while checked out, write-back recreates it at the old path holding only the edited and new files.

Run `lokr checkin <archive>` when you are done editing.

## Claude Code plugin

`plugin/` is a Claude Code plugin with ten skills that drive this CLI: `lokr:add`, `lokr:checkout`, `lokr:get`, `lokr:ls`, `lokr:lock`, `lokr:merge`, `lokr:mv`, `lokr:passwd`, `lokr:rm` and `lokr:status`. Its one hard rule: the agent never handles a lokr password. When the daemon lacks a key, the agent asks you to run `lokr unlock <archive>` in your own terminal. See `plugin/README.md`.

## Build and test

- `otto ci` runs lint, check and test. `otto interop` runs the `#[ignore]` tests that shell out to `7z` (26.00) and check that `7z t` passes, `7z l -slt` shows `7zAES:19`, a listing with no password shows no entry names, `7z x` extracts every entry byte-identical, and `7z t` passes after a remove and on an emptied archive. `7z` is a test oracle only; lokr does not call it.
- `otto stress` runs the stress suite on demand, in release, outside `ci`. It drives add, checkout, checkin, replace, merge, watch and rm with phone-sized files: a video of `LOKR_STRESS_MIB` MiB (default 3584, 30 minutes of 1080p30; at least 64 for a quick debugging run), a 10 MiB document, 2-5 MiB photos and small text notes. It also runs add, checkout, merge and rm on 5,000 small files. Every daemon runs under the systemd user open-file limit (soft 1024). Each step runs in a fresh daemon and prints its peak-memory growth and wall time. A step that streams must grow by less than the codec's own memory plus half the video. A checkin, replace or rm that rewrites a shared block holds that block's other files in daemon memory, so its growth is recorded and not bounded. The suite needs about 3 times `LOKR_STRESS_MIB` plus 1 GiB free in `/tmp`. It is an on-demand, one-time measurement, not a routine or pre-release step: at the default size it runs for hours.
- Known limits from the stress suite: adding a 30-minute video (3.5 GiB of already-compressed data) takes about 20 minutes, because LZMA2 compresses it at about 2.9 MiB/s on one core (measured: 1240 s for the video, document, photos and notes in one add). Daemon memory stayed at the codec's own 90 MiB. Only `stress_add_and_checkout_large_files` has run at the default 3584 MiB. The other six tests ran with a 256 MiB video. The default stays 3584.
- Re-encode memory: a checkin, replace or rm that changes part of a block holds every surviving entry of that block in daemon memory. The 256 MiB run measured about 1x the survivors. So removing a photo that shares a block with a 3.5 GiB video costs about 3.5 GiB of daemon memory. Removing a whole batch drops its block without decoding it.
- `otto scenarios` runs the bash scenario suite in `crates/lokr/tests/scenarios` against its own debug build (`--slow` adds the slow tier), then the doc runner `docs.sh`, which runs every fenced `bash example` block in this README and in `plugin/skills/*/SKILL.md` against a sandbox daemon. `otto ci` runs the fast tier and the doc runner. Add an example by fencing it as `bash example`; a plain `bash` fence is syntax and is not run.
- End-to-end tests spawn `lokr-daemon` against a temp `XDG_RUNTIME_DIR` and drive it with `lokr --password-stdin`. They run with `--test-threads=1`.
- The `NN-journey-*.sh` scripts in the scenario suite walk user journeys on small files, through the `lokr` binary only, and pin the exact lines a person reads: lock a photo folder then add, `ls`, `get` and `rm` one photo; edit a document through a reused checkout and check it in by archive; a download into a watched folder waiting for its key; a daemon restart; common mistakes; `~` paths on human lines and canonical paths for scripts; reorganizing with `mv`; changing a password with `passwd`; and cleaning up through a checkout with `checkin --prune`. They run in `otto ci` with the rest of the fast tier.
- The test-only seams (`LOKR_TEST_*`) compile only under the `test-seams` feature, which only the tests enable. A release build does not contain them.

## Layout

| Crate | Role |
|---|---|
| `crates/lokr-ipc` | Wire types, `PROTOCOL_VERSION`, line cap |
| `crates/lokr-core` | Archive engine over sevenz-rust2. No sockets, no prompts |
| `crates/lokr-daemon` | Socket server, key store, checkouts, watchers, hardening |
| `crates/lokr` | The `lokr` and `lokr-daemon` bins and the end-to-end tests |

The wire is one JSON object per line with a `version` field. A version mismatch is an error that names both versions. The protocol is unreleased and has changed between phases.

License: MIT.
