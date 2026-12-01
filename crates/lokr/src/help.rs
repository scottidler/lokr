//! The `--help` text for every subcommand: what it does, when to use it, and worked examples.
//! `lokr <cmd> --help` shows the long form. The wording here, the README's `### lokr <cmd>`
//! sections and the plugin skills describe the same behavior; the doc runner in
//! `tests/scenarios/docs.sh` runs the README's and the skills' examples.

pub const ADD_LONG: &str = "\
Move files into an archive and delete each source once the archive is proven to hold it.

Creates the archive if it does not exist (you type its password twice), or adds to it. A file is
stored as its file name, a directory as its own name plus the paths under it. A quoted glob that
matches no existing path is expanded by lokr. Same name and same content adds no entry; same name
and different content keeps both, the new one as <stem>.lokr-<8 hex><.ext>, unless --replace.

Refused before anything is written: a symlink, FIFO, socket or device, the archive itself, two
sources with one entry name, and a glob with no match. The sources are deleted, not trashed.";

pub const ADD_EXAMPLES: &str = "\
Examples:
  lokr add box.7z notes.txt trip          lock a file and a folder away
  lokr add box.7z '*.pdf'                 quote a glob so lokr expands it
  lokr add --replace box.7z notes.txt     overwrite the archived notes.txt with this one
  printf '%s\\n' \"$PW\" \"$PW\" | lokr --password-stdin add box.7z notes.txt
                                          a new archive reads the password and its confirmation";

pub const CHECKOUT_LONG: &str = "\
Decrypt an archive to a directory on tmpfs for a set time, and print only that directory.

The daemon deletes the plaintext at expiry (--for, default from the config), writing back edited
and new files first. No plaintext outlives its expiry: when the key is not cached at expiry (after
`lokr lock` or a daemon restart), or the write-back fails, the checkout is deleted, edits
included. An archive has one live checkout: a second checkout returns the same directory, edits
included, and only ever extends the expiry. Edits are safe only after `lokr checkin` or an
expiry write-back; until then they live on tmpfs.";

pub const CHECKOUT_EXAMPLES: &str = "\
Examples:
  cd \"$(lokr checkout box.7z)\"           work in the checkout directory
  lokr checkout box.7z --for 2h 30m       keep it for two and a half hours
  lokr checkin box.7z                     write the edits back and remove the plaintext now";

pub const CHECKIN_LONG: &str = "\
Write a checkout back and remove it now, as expiry would.

Takes the checkout id (8 hex digits) or the archive whose one checkout to check in. Unchanged
files are removed; edited and new files are written back. A file deleted in the checkout stays
in the archive: checkin lists it (a deleted directory stands for its subtree) and prints the
`lokr rm` line that removes it. When lokr itself removed unchanged files from the checkout
(a checkin that gave up because files kept changing), it cannot tell those from yours, so it
names none and says so. Only files are
tracked: an empty directory removed from the checkout stays in the archive.

--prune removes those files in the same write instead. It refuses, exits 1 and writes nothing
back (`pruned nothing`) when the archive changed since the checkout or when lokr itself removed
files from the checkout. A checkout that already finished has nothing to
prune: `lokr checkin` says there is no checkout, and `lokr rm <archive> <name>` removes the
file by hand. Expiry and daemon shutdown never prune.";

pub const CHECKIN_EXAMPLES: &str = "\
Examples:
  lokr checkin box.7z                     check in by archive
  lokr checkin 7f9ce17c                   check in by checkout id (printed by lokr checkout)
  lokr checkin --prune box.7z             also remove what you deleted from the checkout";

pub const MERGE_LONG: &str = "\
Merge each SRC into DST, in order, deduplicating. DST comes first and is the archive that remains.
Each SRC is read with its own password and deleted once DST durably holds every entry of it.

With several SRCs, each is one merge, run in the order given. The first SRC that fails stops the
run: the SRCs before it are merged and deleted, the ones after it are untouched, and the error
reads stopped at <SRC>; not merged: <SRC>...: <reason>. A SRC given twice is refused before
anything is written.

The dedupe key is the entry path plus the SHA-256 of its contents. Same name and same content is
one entry. Same name and different content keeps both, the incoming one renamed
<stem>.lokr-<8 hex><.ext>. DST must already exist; SRC and DST may differ in password, and the
daemon tries its cached keys before it asks.

If SRC cannot be deleted it is kept, the merge line still prints, the error reads
<SRC> merged but not deleted: <reason> (or <SRC> merged but not deleted (now at <left_at>): <reason>
when it was left under another name), and the exit is 1.

Refused before any password, nothing written: a symlink or non-regular SRC or DST, a lokr-internal
SRC, SRC or DST under the runtime dir, the same archive twice, a missing archive, a plaintext DST
header. Refused after the passwords, under both locks, nothing written: SRC with a live checkout,
an archive holding a delete marker, a DST holding one name twice or an invalid entry name.
A hard-linked SRC loses only the name given. SRC's cached key stays, so a later add or watch batch
at that path reuses SRC's password.";

pub const MERGE_EXAMPLES: &str = "\
Examples:
  lokr merge box.7z inbox.7z              fold the watch archive into box.7z, then delete it
  lokr merge box.7z a.7z b.7z             fold a.7z, then b.7z, into box.7z, deleting each
  lokr unlock inbox.7z && lokr merge box.7z inbox.7z
                                          give the daemon inbox.7z's key first";

pub const RM_LONG: &str = "\
Remove entries from an archive, through the same verify-after-write gate as add. No undo.

Operands are literal entry names, as `lokr ls` prints them; --glob makes every operand a
pattern. Removing a path removes its subtree. An operand that matches nothing is an error and
nothing is written. Refused while the archive has a live checkout (check it in first). Removing
the last entry leaves a valid empty archive.";

pub const RM_EXAMPLES: &str = "\
Examples:
  lokr rm box.7z notes.txt                remove one file
  lokr rm box.7z trip                     remove a directory and everything under it
  lokr rm --glob box.7z 'trip/*.jpg'      remove by pattern (quote it)";

pub const MV_LONG: &str = "\
Rename or move entries inside an archive, as mv does. No block is decoded: only the header names
change, and the verify-after-write gate checks every entry against its source position.

TO ends in `/` or names a directory of the archive: each FROM moves into it under its last
segment, so `lokr mv box.7z trip/a.jpg 2024/` gives 2024/a.jpg. Otherwise there is exactly one
FROM, renamed to TO. A directory takes its subtree, and missing parent directories are created.
Several FROMs need a TO that is a directory or ends in `/`.

Refused before any write, naming the entries: a target that already exists, a FROM equal to its
target, a directory moved into itself, two sources landing on one target, overlapping sources
(`a` and `a/b`), a FROM that matches no entry, and a live checkout of the archive.";

pub const MV_EXAMPLES: &str = "\
Examples:
  lokr mv box.7z notes.txt todo.txt       rename a file
  lokr mv box.7z notes.txt zz.txt docs/   move two files into docs (made if missing)
  lokr mv box.7z trip photos              rename a directory and its subtree";

pub const UNLOCK_LONG: &str = "\
Hand the daemon the password for an archive without doing an operation.

This is how a watch archive gets its key. It also works for an archive that does not exist yet:
the key is cached and used when the first add creates it, and the output says so. A new archive
reads its password twice; with --password-stdin that is two lines that must match.

The daemon drops the key after keys.idle-timeout (default 60m) without use, or at once on
lokr lock. The key of an archive a running watch writes into is kept past the idle timeout. It drops every key when the machine sleeps and when your screen locks, after saving
each checkout's edits; unlock again afterwards.";

pub const UNLOCK_EXAMPLES: &str = "\
Examples:
  lokr unlock ~/Downloads/statements.7z   key a watch archive after a daemon restart
  lokr unlock fresh.7z                    key an archive that add will create";

pub const PASSWD_LONG: &str = "\
Change an archive's password. Every block is decoded to a private staging directory under
$XDG_RUNTIME_DIR/lokr/ (tmpfs), hashed, re-encrypted under the new password one block per source
block, and checked against those hashes before the new archive replaces the old one. A failure
leaves the old archive and the old key.

Prompt order: the current password first, only when the daemon has no key for the archive; then
the new password twice. With --password-stdin those are the lines old (only when no key is
cached), new, new. A mismatch is refused with `passwords do not match`. The staging needs the
archive's unpacked size free on tmpfs, or it is refused with `not enough space in <dir>`.
Refused while the archive has a live checkout. Only this archive's cached key changes: other
archives that shared the old password keep it, and still open with it.";

pub const PASSWD_EXAMPLES: &str = "\
Examples:
  lokr passwd box.7z                      prompts for the new password twice
  printf '%s\\n' \"$OLD\" \"$NEW\" \"$NEW\" | lokr --password-stdin passwd box.7z
                                          the three-line form, when no key is cached";

pub const LOCK_LONG: &str = "\
Drop an archive's cached key now, instead of when the daemon exits.

The archive needs `lokr unlock` before its next operation, even when another unlocked archive
shares its password; those other archives keep their keys. `--all` drops every key (`nothing to
lock` when none is cached). A watcher of a locked archive goes to `waiting for key`, as after a
daemon restart, and picks up again after the next `lokr unlock` of that archive. A checkout of a
locked archive is deleted at expiry, edits included, unless the archive is unlocked again first;
check it in before locking to keep its edits.

Locking by hand is for when you leave a running session. The daemon also drops every key by
itself when the machine sleeps and when your screen locks, after saving each checkout's edits,
and after keys.idle-timeout (default 60m) without use. The idle timeout never drops the key of an
archive a running watch writes into.";

pub const LOCK_EXAMPLES: &str = "\
Examples:
  lokr lock box.7z                        lock one archive
  lokr lock --all                         lock up before leaving the machine
  lokr unlock box.7z                      undo it";

pub const LS_LONG: &str = "\
List an archive's entries: name, kind (file or dir) and size. Only the header is read, so
nothing is decrypted to disk.

YAML on a terminal, JSON when piped; --format overrides. YAML sizes are humanized in 1024 steps
(2.93 KiB), JSON sizes are bytes, and a directory has no size. An empty archive prints
`entries: []`; a list cut at 64 KiB ends with `more: M`.";

pub const LS_EXAMPLES: &str = "\
Examples:
  lokr ls box.7z                          yaml on a terminal
  lokr ls --format json box.7z | jq -r '.entries[].name'
                                          names for a script";

pub const GET_LONG: &str = "\
Write entries out of an archive into a directory, the way `cp -r` lays them out: each name lands
under its last segment. The archive keeps them. Only the blocks that hold a selected entry are
decoded. DIR (-o, default the cwd) must exist.

  name           lands at
  trip/x.jpg     <DIR>/x.jpg
  trip/sub       <DIR>/sub/...
  trip           <DIR>/trip/...

Names are literal, as `lokr ls` prints them. A directory name takes its subtree; a selected
directory entry is created empty. Files are written 0600, directories 0700.

Refused, writing nothing: two names with the same last segment (get them one at a time with
different -o directories); anything already at a target (get never overwrites); a target
directly inside a watched folder.";

pub const GET_EXAMPLES: &str = "\
Examples:
  lokr get -o out box.7z trip/x.jpg       writes out/x.jpg
  lokr get -o out box.7z trip             writes out/trip/...
  lokr get box.7z notes.txt zz.txt        two files into the current directory";

pub const STATUS_LONG: &str = "\
Show what the daemon holds and does: unlocked archives (names only), checkouts (id, archive,
expiry in local time, unsaved-edits), watchers, and whether its memory is locked out of swap.

YAML on a terminal, JSON when piped; --format overrides. A checkout whose archive has no key
cached (after a lock, a sleep, a screen lock or a restart) has `fix: lokr unlock <archive>`:
without it, edits made now are deleted at expiry. Each watcher has a state: watching,
waiting for key (run `lokr unlock <archive>`), key error, or inactive (fix the watch entry, then
lokr daemon restart). `pending` counts files waiting to be archived. `memory` is `locked`, or
`not locked` with the hard RLIMIT_MEMLOCK (the daemon calls mlockall only when it is unlimited).";

pub const STATUS_EXAMPLES: &str = "\
Examples:
  lokr status                             what is unlocked, checked out, watched
  lokr status --format json | jq '.checkouts'";

pub const DAEMON_LONG: &str = "\
Manage the lokr-daemon systemd user unit. `install` writes the unit for the lokr-daemon beside
the lokr you ran, then enables and starts it; run the installed lokr, not a target/ build.
`start`, `stop` and `restart` act on the installed unit; `stop` and `restart` end the daemon
process, so every cached key is dropped and each archive needs `lokr unlock` again. Restart
after a config change. `status` shows the unit state and whether the socket answers. An
unreachable user bus (ssh without a session) is a named error.";

pub const DAEMON_EXAMPLES: &str = "\
Examples:
  lokr daemon install                     once, after installing the binaries
  lokr daemon status                      is it running, and does the socket answer
  lokr daemon restart                     pick up a config change; then lokr unlock again
  lokr --config ~/lokr.yml daemon install the unit starts the daemon with that config";
