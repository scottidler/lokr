# lokr

Drive the `lokr` CLI from Claude Code. lokr keeps files in AES-256 7z archives; a user daemon (`lokr-daemon`) holds the passwords, ssh-agent style.

Skills:

- `lokr:add` - move files into an archive; the sources are deleted after verification
- `lokr:ls` - list what an archive holds, reading only its header
- `lokr:get` - write chosen entries out of an archive, laid out the way `cp -r` does; never overwrites
- `lokr:checkout` - decrypt an archive to tmpfs to read or edit it, then check it back in (`--prune` also removes what you deleted)
- `lokr:merge` - dedupe-merge one or more archives into the first one named (DST first)
- `lokr:mv` - rename or move entries inside an archive without extracting
- `lokr:passwd` - change an archive's password (the user types it; the agent hands off)
- `lokr:lock` - drop the daemon's cached key for one archive or all of them
- `lokr:rm` - remove entries from an archive; confirm the names first, and never retry blindly after `durability not confirmed`
- `lokr:status` - show unlocked archives, checkouts and watchers, and hand off a password the daemon lacks

## Password rule (every skill)

The agent never types, reads, stores or pipes a lokr password. `--password-stdin` is for scripts and tests, not for the agent. When the daemon has no key for an archive, the command fails with `no terminal to ask for the password of <archive>; run lokr unlock <archive> in a terminal, or pass --password-stdin`, and the agent asks Scott to run `lokr unlock <archive>` in his own terminal, then retries.

## Prerequisites

- `lokr` and `lokr-daemon` on PATH (`otto install` in the lokr repo).
- `lokr-daemon` running as a systemd user unit: `lokr daemon install` (once; `lokr daemon status` checks it).
- Linux, a systemd user session, `$XDG_RUNTIME_DIR` on tmpfs.
