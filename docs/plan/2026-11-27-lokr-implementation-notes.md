## Phase 1: Workspace skeleton
### Design decisions
- Config and logging live in `lokr-core` (`crates/lokr-core/src/config.rs`, `logging.rs`), not the `lokr` package: both bins and the daemon lib need them. `APP_NAME = "lokr"` is one pinned constant, never `CARGO_PKG_NAME`.
- Malformed config is a loud error: `Config::load` returns the parse error for an existing file (explicit path, `~/.config/lokr/lokr.yml`, or `./lokr.yml`). Defaults apply only when no file exists. `deny_unknown_fields` makes a typo'd key an error too. Scaffold's loader warned and fell through to defaults; that is gone. Tests: `malformed_yaml_is_a_loud_error_not_defaults`, `malformed_primary_config_is_a_loud_error`, and `malformed_config_is_loud_in_both_bins` (runs both bins).
- Wire framing in `lokr-ipc`: `Envelope<T> { version, #[serde(flatten)] body }`, `encode_line`, `decode_line` (enforces `MAX_LINE_BYTES` and `PROTOCOL_VERSION`; a version mismatch error names both versions). `Request` and `Response` are `#[serde(tag = "type")]`; `Response::Ok` carries an `OpResult` tagged `op`.
- `Request` has a hand-written `Debug` now (password prints `<redacted>`), test `unlock_debug_is_redacted`. The password is a plain `String` for now; Phase 3 moves it to a zeroizing buffer.
- `default-duration` and `debounce` parse with humantime. `lokr.example.yml` is parsed by a unit test (`example_config_parses`), so it cannot drift.
- `lokr` stubs bail `not implemented: lokr <subcommand>` (exit 1). `lokr-daemon` parses `--config`, loads config, calls `lokr_daemon::run`, which bails `not implemented`.
- `.otto.yml` lint grep retargeted from `src/` to `crates/`.

### Deviations
- Scaffold's `src/lib.rs`, `src/tests.rs`, sample `lokr.yml`, and the `colored` dependency are not carried over. The sample config is replaced by `lokr.example.yml`; the demo `run()` has no place in the split. Same effect, correct seam.
- Scaffold's `Config` fields (`name`, `age`, `debug`) are replaced by the doc's `checkout` and `watch` sections.
- Scaffold's `-v/--verbose` flag is dropped. The doc's CLI has `--password-stdin` as the only global, plus `--config`.
- Wire field names inside `OpResult` and the status structs are snake_case (`expires_at`); only variant tags are kebab-case. The doc fixes only the checkout manifest's `expires-at`.

### Tradeoffs
- Envelope with a flattened body vs a `version` field on every variant: one place owns the version, and a new variant cannot forget it.
- `Response::Ok { result: OpResult }` payloads are a first guess at "per op"; later phases may reshape them while the protocol is unreleased.

### Open questions
- `authors` is `["Scott Idler"]` with no email. Add one if wanted.

## Phase 2: Archive engine
### Design decisions
- Module layout in `lokr-core`: `engine` (pub API) over `engine/{source,write,add,inventory,crypto,lock,hooks,error}.rs`, plus `digest.rs` (SHA-256, `HashingReader`), `collision.rs` (`conflict_name`, `place_keep_both`), `names.rs` (temp, lock, delete-staging names and `is_lokr_internal`), `entry.rs` (entry-name normalization), `identity.rs` (`archive_identity`).
- `engine::add` (`engine/add.rs:add`) does the whole add under the archive lock: open + policy, hash only the colliding names (`OpenArchive::hash_entries`), decide Added / Replaced / Unchanged, then one write. Same name and hash writes nothing (`publish: None`). Phase 4 builds on it; `engine::write` (`WriteSpec { remove, add }`) is the lower-level primitive that checkout write-back and merge compose on.
- Expected set is built from the source header and the spec, not from what gets pushed (`engine/write.rs:build_verified`): a raw entry carries the source header's CRC32 and its raw block index; a re-encoded survivor carries the SHA-256 of its decoded bytes; an added file carries the SHA-256 its `HashingReader` took while feeding the encoder. An entry a push step drops is caught as `Missing`; an added file never fed to the encoder is `NotEncoded`.
- Gate (`engine/inventory.rs:verify`): block count, packed-stream SHA-256 of each raw block against its source block, per-entry `(name, kind, size)` + CRC32 + exact block for raw entries, duplicate names, missing names, then a full decode of the new block with SHA-256 per entry.
- Archive policy (`engine/source.rs:check_policy`, pure over a parsed header): header encrypted, and every block has an AES coder with `num_cycles_power` in `19..0x3F` (0x3F is 7z's raw-key mode). Header encryption is detected by parsing with an empty password: an encrypted header stops with `PasswordRequired` (`header_is_encrypted`).
- Crypto (`engine/crypto.rs`): content methods are `[AES-256 (num_cycles_power 19), LZMA2]`, set at writer creation, again before the new block, and again before `finish`, so every write (raw-copy-only included) encrypts the header. One salt per write (one KDF run, shared by block and header via sevenz's key cache), a fresh IV per encrypted stream.
- Typed errors (`engine/error.rs:EngineError`): `WrongPassword` (sevenz `MaybeBadPassword`), `PasswordRequired`, `Policy { violation }`, `InvalidSpec { problem }`, `Inventory { mismatch }`, and `NotPublished { cause }` wrapping every failure from temp creation through the rename. A dir-fsync failure after the rename is `Ok` with `Publish::PublishedUncertain { error }`.
- Seams: `WriteHooks` (`engine/hooks.rs`) with `after_temp_written`, `before_rename` (the failure-injection hook that fails before rename), `after_rename` (forces `PublishedUncertain`), `raw_entry_name` (swaps raw names for `swapped_raw_names_not_published`). Production passes `WriteHooks::none()`. The decode counter is `BlockDecodes` (`engine/source.rs`), the one place any block is decoded; counts come back as data (`AddReport::source_blocks_decoded`, `WriteReport::{source_blocks_decoded, raw_copied_blocks, verify_blocks_decoded}`).
- Lock (`engine/lock.rs:with_archive_lock`): exclusive `fd-lock` on `<archive>.lokr-lock`, mode 0600, never deleted (unlinking a lock file lets a second writer lock a fresh inode).
- New archives are created 0600; a rewrite keeps the original's mode. A stale temp of this pid is removed under the lock before `create_new`.
- Emptiness of a path source is decided by reading its first chunk, not by `stat`: a source that yields no bytes becomes an empty-file entry with no stream.
- `otto interop` (`.otto.yml`) runs `cargo test -p lokr-core --test interop -- --ignored --test-threads=1`. Not in `ci`. `crates/lokr-core/tests/interop.rs` shells out to `7z` with the password on stdin and a 60s wall-clock timeout; a missing `7z` fails, never skips.
- Break-on-purpose, each named test failed under one targeted mutant and passed again after restore: re-encode every block (append_keeps_existing_block_bytes, `left: 0` raw blocks); skip carrying empty entries (append_keeps_empty_files_and_dirs, gate `Missing("d")`); skip the gate (inventory_mismatch_fails_write, write published); skip the raw CRC32 compare (swapped_raw_names_not_published, published); hash every existing name on add (add_decodes_no_raw_copied_block, `left: 2`); skip the policy check (rejects_weak_or_plaintext_archive, published); set AES only for a new block (raw_copy_only_rewrite_keeps_header_encrypted, header plain); drop the `MaybeBadPassword` mapping (wrong_password_is_typed_error); rename before the hook (failed_write_leaves_original_untouched, original changed); short suffix for the second collision (conflict_name_second_collision, `FullHashNameTaken`). Interop: KDF 18 fails `seven_zip_shows_aes_19_on_every_block` with `7zAES:18`.

### Deviations
- `conflict_name(name, sha256)` is `conflict_name(name, sha256, SuffixForm)`; the resolver that applies the second-collision rules is `place_keep_both(name, sha256, slot)`. One function still produces both suffix forms. Same effect, correct seam.
- `7z l -slt` prints `7zAES` without `:19` on the archive's own summary record, for 7-Zip's own archives too (checked: `7z a -mhe=on -p` on 26.00 gives `Method = LZMA2:12 7zAES` in the summary, `7zAES:19` per entry). The interop test asserts `7zAES:19` on every entry with data and `7zAES` on the summary.
- `7z l` with no password exits 255 (`Break signaled` on EOF at the prompt); the interop test asserts a non-zero exit and that no entry name appears.
- The archive policy checks the header for encryption only; it does not read the header coder's KDF power (sevenz does not expose the encoded-header block). lokr always writes the header with the same AES-19 settings as its blocks.
- `entry::normalize_entry_name` lives in `lokr-core` (Phase 4 turns user paths into names with it). The engine itself only validates: a name that is not already normalized is an error, never silently corrected.

### Tradeoffs
- Re-encoded survivors are decoded into memory, not staged to disk: plaintext never lands on a non-tmpfs disk, at the cost of holding one replaced block's survivors in RAM. Replace is the only path that does this.
- Survivors and added files share one new solid block, rather than a block each: fewer blocks, better compression; a later replace of one of them decodes both groups.
- The header-encryption probe re-opens the file and parses with an empty password vs parsing the start header and encoded-header coders by hand: no hand-rolled 7z parser, one extra open per write.
- A dev-profile `opt-level` override for `sha2`/`aes` was considered for KDF speed and not added: `cargo test -p lokr-core` runs the engine tests in under 10s without it.

### Open questions
- `EntrySource::Path` follows symlinks (`File::open`, `ArchiveEntry::from_path`). Phase 4 rejects symlinks in the daemon per the doc; confirm the engine does not also need `O_NOFOLLOW`.

## Phase 3: Daemon, socket, key custody
### Design decisions
- `lokr-daemon` modules: `harden` (prctl + rlimit), `instance` (runtime dir, `daemon.lock`, socket), `peer` (`SO_PEERCRED` seam), `keystore` (`KeyStore`), `custody` (`unlock`, `resolve_key`), `server` (accept loop, connection, dispatch). `run` (`lib.rs`) orders them: harden, runtime dir, instance lock, bind, serve; on SIGTERM/SIGINT it removes the socket and exits 0.
- Runtime paths live in `lokr-core/src/runtime.rs` (`runtime_dir`, `socket_path`, `daemon_lock_path`), shared by both bins. No fallback: unset, empty or relative `XDG_RUNTIME_DIR` is an error.
- Single instance (`instance.rs:InstanceLock`): `flock(LOCK_EX|LOCK_NB)` through `nix::fcntl::Flock` on `daemon.lock` (0600, never deleted). `bind_socket` and `remove_socket` are methods of the lock, so only the holder can unlink a socket. A non-socket at the socket path is an error, never deleted. The runtime dir is created 0700; an existing one must be a directory (not a symlink) owned by our uid (a looser mode is tightened to 0700). The socket is chmod 0600 after bind.
- Peer check (`peer.rs:PeerCredentials`, production `SoPeerCred` = `getsockopt(SO_PEERCRED)`): runs before a byte is read. A foreign uid's connection is logged and closed unread, with no reply.
- Framing (`server.rs:read_request`): one request line per connection, one response line back. The line is read into one zero-filled `Zeroizing` buffer of `MAX_LINE_BYTES + 1` bytes that never reallocates and has no `BufReader` in front of it. A full buffer without a newline is refused. `IO_TIMEOUT` (10s, `lokr-ipc`) bounds the request read and both sides' writes.
- Work off the loop: every connection is its own tokio task. `Unlock` (KDF) and key resolution run on `spawn_blocking` (`server.rs:on_worker`). `status` answers inline from the KeyStore. The KeyStore mutex is never held across a KDF.
- Hardening (`harden.rs:harden`): `prctl::set_dumpable(false)` and `setrlimit(RLIMIT_CORE, 0, 0)`. Either failure is an error, so `lokr-daemon` exits 1. `harden_with` injects the two calls so both failure paths are tested.
- KeyStore (`keystore.rs`): `BTreeMap<identity, SecretBox<[u8]>>`, `region::lock` on each secret's pages through an injected `PageLock` fn. A lock failure returns `Error` and nothing is cached (`lock_failure_caches_nothing`, `unlock_lock_failure_returns_error_and_caches_nothing`). `Debug` prints names and `<redacted>`.
- Custody (`custody.rs`): `unlock` checks an existing archive's password by opening its encrypted header, and caches a key for a missing archive as its creation key. `resolve_key`: cached key, else probe each distinct cached password with `open_accepted`. That runs only when the header is encrypted and stops at the first non-`WrongPassword` error. A hit is cached for the new identity. Otherwise `NeedPassword { create }`.
- The daemon's `Add`/`Checkout`/`Merge` handlers already run key resolution, so `NeedPassword` and probing are live on the wire. Once keys are in hand they return `not implemented: lokr <op>` until Phases 4-6. `Checkin` returns `not implemented`.
- Never log a secret: `Request::Unlock.password` is now `Zeroizing<String>` (wire format unchanged), and `Request`'s hand-written `Debug` redacts it. The daemon formats a request for the log only through `server::request_log_line`. The CLI logs `send: {request:?}` through the same `Debug`.
- CLI (`crates/lokr/src/lib.rs`, new): `client.rs` (`Transport`, `SocketTransport`, `unlock`, `request_with_password`) and `password.rs` (`StdinPasswords`, `TtyPasswords`).
  - `--password-stdin` reads one byte at a time from an unbuffered dup of fd 0 into a `Zeroizing` buffer. Nothing past the line is consumed, and std's stdin buffer never holds the password.
  - The request line is built with the new `lokr_ipc::encode_line_into` into a `Zeroizing` buffer reserved at `MAX_LINE_BYTES + 1`.
  - `ENOENT`/`ECONNREFUSED` on connect is exactly `lokr-daemon is not running: systemctl --user start lokr-daemon`.
  - The loop prompts once per archive. A second `NeedPassword` for an archive just unlocked is an error, and a wrong password is an error with no re-prompt.
- `lokr unlock` absolutizes the path and decides `create` from whether the file exists. It sends a `Status` round trip first, so a missing daemon fails before any password is typed. `lokr status` prints `unlocked`, `checkouts` and `watchers` sections (`none` when empty).
- Tests: `cargo test -p lokr-daemon` (36), `cargo test -p lokr --test custody` (7: the three named plus `stale_socket_is_replaced_by_lock_holder`, `unlock_wrong_password_exits_1_and_caches_nothing`, `sigterm_removes_socket_and_exits_0`, `runtime_dir_and_socket_are_private`). Every spawned daemon is owned by a `Daemon` guard that kills and reaps it on drop.
- Break-on-purpose, each named test failed under one mutant and passed after restore:
  - `rejects_foreign_uid`: uid check disabled. A foreign peer got `{"op":"unlocked"}`.
  - `harden_sets_not_dumpable`: `set_dumpable` replaced by `Ok(())`. Fails with `PR_GET_DUMPABLE is not 0`.
  - `cached_key_unlocks_second_archive`: no probe candidates. Got `NeedPassword { create: false }`.
  - `unlock_debug_is_redacted`: `Debug` prints the password. Fails with `request: Unlock { archive: "/a.7z", password: "hunter2-secret" }`.
  - `password_never_logged`, mutant 1 (same `Debug` change): `password in .../lokr.log`.
  - `password_never_logged`, mutant 2 (daemon-only, password appended in `request_log_line`): `password in .../lokr-daemon.log`.
  - `no_daemon_exits_1_with_hint`: a different connect message. Fails with `Error: cannot connect`.
  - `second_daemon_exits_1_and_keeps_socket`: aka's unconditional unlink before the lock. Socket `NotFound`.

### Deviations
- `unlock_debug_is_redacted` in `lokr-daemon` tests the daemon's log line (`server::request_log_line`). The Phase 1 test of the same name in `lokr-ipc` stays.
- A foreign-uid peer gets no `Error` reply; its connection is closed unread. Closing a unix socket with unread data resets it (`ECONNRESET`, observed in the first test run), so a reply would not arrive reliably, and reading it would mean parsing a foreign peer's bytes.
- `lokr unlock` sends a `Status` liveness round trip before prompting. The doc does not say this; it exists so that, with no daemon, the CLI does not prompt for a password it cannot deliver.
- `Unlock` on an existing archive whose header is not encrypted is refused: a password cannot be checked against it without decoding a block.
- `otto test` is split: the workspace without `lokr` runs in parallel, and `-p lokr` runs with `--test-threads=1` (the doc's rule for the end-to-end tests). Serial for all crates took 44.8s against 11.8s parallel.
- One request per connection rather than a long-lived session. A session would sit idle across a tty prompt and hit the read timeout.

### Tradeoffs
- tokio (multi-thread runtime, `spawn_blocking` for archive work) vs std threads: Phase 5 needs tokio timers in the same daemon, so the server starts on tokio rather than being rewritten later.
- Locked pages are never `munlock`ed (the `region` guard is forgotten) vs unlocking on drop: `munlock` is not reference-counted, and two small secrets can share a page, so unlocking one would expose the other. A replaced key's copy is still zeroed. The locked total grows only with keys ever unlocked.
- The CLI's response read has no timeout vs a bounded wait: archive work takes as long as it takes, and Ctrl-C ends a hung wait. The CLI's write and the daemon's request read are bounded by `IO_TIMEOUT`.
- Known unzeroed copies, in addition to sevenz-rust2's in the design's Security section:
  - In the daemon, `decode_line` parses through a `serde_json::Value` and serde's flatten buffer.
  - In the CLI, `rpassword` builds a `String` before it is wrapped in `Zeroizing`.
  The daemon-side copies live only in the non-dumpable process.
- A probe that hits a non-`WrongPassword` error (policy, unreadable) stops probing and returns `NeedPassword`, rather than an error. That way a merge SRC that is not accepted still reaches the prompt, and the op itself reports the policy or read error.

### Open questions
- Phase 6: a merge SRC may be any readable 7z, but `Unlock` refuses an archive with a plaintext header (no way to check the password without a block decode). Should Phase 6 check such a password by decoding one block, or cache it unchecked?

## Phase 4: `lokr add`
### Design decisions
- CLI (`crates/lokr/src/args.rs:expand`, `bin/lokr.rs:cmd_add`): an argument that names no existing path (`NotFound` or `NotADirectory`) and holds `*`, `?` or `[` is a glob. It is expanded with the `glob` crate against the CLI's cwd, shell-like (`*` matches neither `/` nor a leading `.`). Each glob's matches are sorted. A glob with no match fails with `no match for <arg>` before any request is sent. Every path, glob match or literal, is made absolute with `std::path::absolute`, which keeps `..` for the daemon to refuse. A non-UTF-8 path is an error; it is never converted lossily.
- Entry names (`lokr-daemon/src/add/plan.rs:Planner::entry_name`): the wire's `Add{archive, paths, cwd}` carries absolute paths plus the cwd. The daemon recovers "the path as the user gave it": relative to the cwd when the path is under it, else the absolute path. `normalize_entry_name` then strips the leading `/`. Files under a directory argument keep that argument's name as a prefix (`docs` -> `docs/sub/b.txt`). The cwd itself as an argument (`lokr add x.7z .`) has no entry; its contents are named relative to it.
- Loud rejections (`add/plan.rs:Rejection`, typed, `thiserror`), checked on every argument and on every path a directory walk finds, all before key resolution:
  - a `..` component, a symlink (`lstat`), a FIFO, socket or device;
  - `names::is_lokr_internal`;
  - the archive itself (`archive_identity(path) == archive identity`, so another spelling of the same file is caught too);
  - anything whose identity is under the canonicalized `$XDG_RUNTIME_DIR/lokr/`;
  - two different paths that map to one entry name.
  The same path given twice (a file plus its directory) is one entry. Planning runs before key resolution, so a rejected path fails before any password is asked for (`server.rs:add`; test `rejected_add_path_fails_before_any_password_is_asked`, and the e2e rejection cases send an empty stdin).
- Directory arguments recurse in sorted order. Every directory found becomes a `NewEntry::Dir`, so an empty subdirectory survives in the archive. After the deletes, the directories are removed deepest first, each only if it is empty by then (`add/delete.rs:remove_empty_dirs`). A directory holding a kept source, or a file that arrived meanwhile, stays.
- Race-free delete (`add/delete.rs:delete_verified`):
  - Rename to `.<name>.lokr-del-<pid>` with `renameat2(RENAME_NOREPLACE)`. A stale file at the delete name is never overwritten; the source is then kept.
  - Hash the renamed file through `regular_file::open` (`O_NOFOLLOW`).
  - Unlink on a match against the digest the archive holds (`AddedItem::sha256`).
  - On a mismatch, rename back with `RENAME_NOREPLACE`. When the name is taken, the file stays under the delete name and the report says where.
  - Kept sources come back as data: `OpResult::Added { .., kept: Vec<KeptSource { path, left_at, reason }> }`. The CLI prints the counts, names each kept file, and exits 1.
- The deletes run while the archive lock is still held (new `engine::add_and_then`; `engine::add` is now a thin wrapper over it). Otherwise a concurrent `add` could replace the entry between our publish and our hash check, and we would delete a source the archive no longer holds. Test: `add_and_then_runs_under_the_archive_lock`.
- `PublishedUncertain` keeps every source: `lokr-daemon/src/add.rs:delete_sources` fails with `archive written, durability not confirmed: <error>; kept every source (N)`, and the CLI exits 1. When every input was unchanged (`publish: None`), the sources are still verified and deleted: their digests came from decoding the archive's own entries.
- Orchestrator decision (resolves the Phase 2 open question): `EntrySource::Path` opens with `O_NOFOLLOW` too, in both the encoder feed (`engine/write.rs:open_source`) and the dedupe pre-hash (`engine/add.rs:source_digest`), through the new `lokr_core::regular_file::open`. That function sets `O_NOFOLLOW | O_NONBLOCK` (so a FIFO swapped in cannot block the open) and requires a regular file after `fstat`. The entry's times and mode now come from the open file's metadata (`write.rs:file_entry`, same attribute layout as sevenz's `from_path`), not from a second path lookup. Test: `symlink_source_is_refused_not_followed`.
- Test-only seams (`lokr-daemon/src/seams.rs:AddSeams`): the engine `WriteHooks` plus `before_stage` and `after_stage` around the delete rename.
  - The env reader `AddSeams::from_env` (`LOKR_TEST_SEAM_HOOK=<script>`, run as `<script> <point> <paths>`) is compiled only under the `test-seams` cargo feature. Only `crates/lokr`'s dev-dependency on `lokr-daemon` enables it.
  - `cargo tree -e normal` shows `lokr-daemon []`; `-e dev` shows `[test-seams]`. `grep -a -c LOKR_TEST_SEAM_HOOK target/release/lokr-daemon` printed `0` (it printed `1` for the test-built debug binary).
- E2E harness moved from `tests/custody.rs` to `tests/common/mod.rs` (`Env`, `Daemon` drop guard, `wait_exit`), with `start_daemon_with(envs)` added. `tests/add.rs` (10 tests) and `tests/custody.rs` share it; every daemon is reaped on drop.
- `password_never_logged` now also runs `lokr --password-stdin add added.7z doc.txt` against an archive with no key: NeedPassword, stdin prompt, Unlock, resend. It asserts the source was deleted, `request: Add` and `send: Add` appear in both logs, and the password bytes (UTF-8 and UTF-16) appear in none.
- Inverted pins: `server::tests::op_without_key_needs_password_then_unlock_resolves_it` now expects the add to succeed (archive created, source deleted) instead of `not implemented: lokr add`. `skeleton.rs` dropped `add` from the stub list, and `unlock_and_status_are_no_longer_stubs` became `unlock_status_and_add_are_no_longer_stubs`.
- Break-on-purpose, each named test failed under one mutant and passed again after restore:
  - `add_removes_sources_after_verify`: `delete_verified` returns early. `left: ["box.7z", "box.7z.lokr-lock", "c.txt", "docs", "x.log", "y.log"]`.
  - `add_keeps_source_changed_during_write`: hash compare forced true. Exit `Some(0)`, expected `Some(1)`.
  - `add_keeps_source_replaced_before_unlink`: hash by name then unlink by name, no private rename. The editor's `b.txt` replacement is gone (`b.txt replacement kept` expect failed).
  - `add_keeps_sources_when_publish_uncertain`: the `PublishedUncertain` bail filtered out. Exit `Some(0)`.
  - `add_same_content_twice_has_one_entry`: dedupe guard `&& false` in `engine/add.rs`. The `unchanged 1` output assertion failed.
  - `add_older_file_replaces_entry`: different digest mapped to `Unchanged`. The second add exited 1, its source kept as changed.
  - `add_rejects_dotdot_and_symlink`, mutant 1: `..` check off. The message became `cannot name an entry for .../work/../work/a.txt`.
  - `add_rejects_dotdot_and_symlink`, mutant 2: symlink check off. The message became `link.txt is not a regular file or a directory`.
  - `symlink_source_is_refused_not_followed`: `O_NOFOLLOW` dropped. The add published `link.txt`.

### Deviations
- The doc names the wire as `Add{archive, paths, cwd}` with absolutized paths. An absolute argument under the cwd (`lokr add x.7z /home/me/a.pdf` run from `/home/me`) is therefore stored as `a.pdf`, not tar's `home/me/a.pdf`: the daemon cannot tell it from a relative `a.pdf`. A relative argument gets exactly its given name. Changing the wire to carry the given spelling was out of this phase's scope.
- `OpResult::Added` gained `kept: Vec<KeptSource>`, a protocol change while unreleased (Phase 1 notes allowed this). It reports partial success as data rather than an `Error` that would hide the counts.
- Rejections beyond the doc's list: FIFOs, sockets and devices (`NotRegular`), two paths mapping to one entry name (`NameClash`), and non-UTF-8 paths. All fail loudly before writing.
- `engine::add_and_then` is a new engine entry point, not in the Phase 4 bullets. It is needed so the deletes run under the archive lock. Same effect, correct seam.
- The doc's `add_keeps_source_replaced_before_unlink` covers both timings in one test: a replace before the private rename (restored, exit 1, named) and a replace after it (the replacement is untouched, the archived copy is unlinked, not named). A tenth test, `add_leaves_changed_source_under_delete_name_when_name_taken`, covers the "original name taken" branch. `add_glob_with_no_match_writes_nothing` and `add_rejects_archive_internal_and_runtime_paths` are also beyond the named list.

### Tradeoffs
- A seam script run by the daemon (`LOKR_TEST_SEAM_HOOK`) vs named built-in mutations: a script lets each test say exactly what happens at the seam (append, atomic replace, fail), with no test-specific code in the daemon. The feature gate keeps it out of release builds.
- Dir entries for every directory under a directory argument vs files only: with files only, an empty subdirectory would either be lost when the directories are removed, or block the removal. Dir entries make removing empty directories lossless.
- Holding the archive lock across the deletes vs releasing it after the publish: a second `add` to the same archive waits for the hashes of the first add's sources. That wait buys a delete that never trusts a digest another writer could have replaced.
- The check after the private rename stops name-based replaces (editor atomic saves). It does not stop a process that writes through a file descriptor it already holds between our hash and our unlink. Closing that would need a lease or `fanotify`, out of scope; the threat model is stray plaintext, not a hostile same-uid writer.

### Open questions
- Should `add` store an absolute argument under the cwd by its absolute name (tar semantics)? That needs the wire to carry each path's given spelling, or a flag per path.
- Directory removal is skipped for the cwd itself (`lokr add x.7z .` leaves the cwd in place even when it ends up empty), because the cwd has no entry in the archive. Confirm that is wanted.

## Phase 4 (revision): typed spelling on the wire, orchestrator decisions
Supersedes the Phase 4 entries on entry naming. The earlier entries stay as written.

### Design decisions
- Supersedes the "Entry names" decision and the first Deviation (an absolute argument under the cwd stored as `a.pdf`). The orchestrator ruled that this broke the Data Model ("the path as the user gave it ... `/home/x/a.pdf` is stored as `home/x/a.pdf`"), and it is fixed rather than recorded:
  - The wire is now `Add { archive, paths: Vec<AddPath { given, path }>, cwd }` (`lokr-ipc`). `given` is the spelling the user typed; `path` is the absolute path the daemon opens.
  - The daemon names each entry from `given` (`add/plan.rs:given_name`): `normalize_entry_name` strips the leading `/` and drops `.` segments. A `given` that normalizes to nothing (`.`, `/`) has no entry, and its contents are named without a prefix. A directory's children are named `<dir name>/<child>` (`add/plan.rs:child_name`).
  - The daemon checks that `given`, resolved against `cwd`, is `path`. Otherwise it fails with `GivenMismatch`, so the name and the bytes cannot drift apart.
  - One path given under two spellings (`/w/a.pdf` and `a.pdf`) is refused (`TwoNames`). Two entries for one file would make the second source delete fail.
- Glob matches keep their glob's form (`crates/lokr/src/args.rs:expand`). A relative glob gives cwd-relative spellings; an absolute glob gives absolute ones, so their names are tar-style. The CLI sends `path` re-collected from its components, so a trailing `/` does not travel.
- Orchestrator decision: never remove the cwd, even when it ends up empty. This is now explicit: `AddPlan.cwd`, and `add.rs:delete_sources` skips a directory equal to it. Before, the cwd was spared only because it had no entry name. Test: `the_cwd_is_never_removed_even_when_empty` covers both `.` and the cwd's absolute path.
- Orchestrator decision: a writer that holds the file open between our hash and our unlink is out of the threat model. The Phase 4 tradeoff entry stands.
- New e2e test `add_absolute_path_under_cwd_is_stored_tar_style`: an absolute literal and an absolute glob under the cwd are stored with the leading `/` stripped, and a relative argument stays relative. Break-on-purpose: naming from the cwd-relative path instead of `given` failed it with `left: ["c.txt", "docs/a.pdf", "docs/b.log"]`. It passed again after restore.

### Deviations
- `OpResult::Added { kept }` and `Request::Add { paths: Vec<AddPath> }` are both wire changes while the protocol is unreleased.

### Tradeoffs
- Sending both spellings vs only the typed one plus the cwd (the daemon would join them itself): the CLI already resolves paths for glob expansion, and the daemon's `GivenMismatch` check turns any disagreement between the two into a loud error.

### Open questions
None.

## Phase 5: `checkout`, `checkin`, expiry
### Design decisions
- Engine (`lokr-core`): two new entry points.
  - `engine::extract` (`engine/extract.rs`): opens with `open_accepted`, validates every entry name (no `..`, no absolute, no duplicate) before the first byte is written, then writes dirs `0700` and files `0600` with `O_CREAT|O_EXCL|O_NOFOLLOW`, hashing each file while it is written. A failure-injection hook (`ExtractHooks::after_entry`) runs after each file.
  - `engine::write_back` (`engine/write_back.rs`): the checkout collision rule, under the archive lock. An edited file replaces its entry only when the entry still holds its checkout digest. Otherwise `place_keep_both` decides: a free name inserts, the same content dedupes (`AlreadyThere`, nothing written), anything else gets the keep-both name. A new file whose name was taken meanwhile is kept both ways too. Inputs never remove an entry they do not replace, so a deleted checkout file never shrinks the archive. Placement also tracks names taken earlier in the same batch.
  - Checkout is refused on an archive the policy refuses, so a write-back cannot fail on policy later.
- Daemon (`lokr-daemon/src/checkout.rs` + `checkout/{manifest,tree,clock,expiry}.rs`):
  - `Checkouts::create`: random 8-hex id from `/dev/urandom`, `mkdir 0700`, extract, then the manifest (temp, fsync, rename). Any failure removes the dir and fails with `checkout of <archive> failed; nothing was left behind`. The id is returned only after the manifest exists.
  - Manifest (`checkout/manifest.rs`): the doc's shape, `{id, archive, expires-at, entries}`, `deny_unknown_fields`, stored next to the dir as `<id>.json`. `entries` holds the digest the archive holds for each file: its checkout digest, then the digest of each successful write-back. "Unsaved edit" means a file that differs from its entry, or has none.
  - `Checkouts::settle(id, key, mode)` holds a per-checkout op lock, so a checkin, an expiry and the shutdown save never interleave. Each round: scan the checkout, write back the unsaved files, update and save the manifest, then unlink each file whose content matches its entry. The unlink uses Phase 4's `delete_verified`: rename to a private name, hash, unlink, so an editor's atomic save that lands meanwhile is never the file removed. Finally the tree is removed bottom-up with `rmdir`, which fails if anything appeared, and then the manifest. A tree that changed during the round runs again, up to 3 rounds, then the checkout is kept with an error.
  - No key: if nothing is unsaved, the checkout settles without one. Otherwise expiry unlinks the unchanged files, keeps the edits and the manifest, logs `checkout <id>: no key for <archive>; removed N unchanged files, kept M edited or new files ...`, and marks the checkout waiting. Every successful `Unlock` calls `retry_waiting` and wakes the scheduler. `checkin` asks for a password (`NeedPassword`) only when there is something to write back.
  - Scheduler (`checkout/expiry.rs:run_scheduler`): one tokio task. It sleeps until the next deadline or `TICK` (1s), whichever comes first, and is woken by a new checkout or an `Unlock`; with no checkouts it sleeps until woken. Each due checkout expires on `spawn_blocking`. It compares wall-clock time with `expires-at`, so a deadline that passed during suspend fires on the first tick after resume.
  - Startup (`Checkouts::recover`, called from `run` before serving): each valid manifest is tracked again, and an overdue one expires on the first tick. A dir without a manifest is an extract that never finished (its id was never handed out) and is removed. A manifest without a dir is a settle that stopped between the two removals; the manifest is removed. Stale `.<id>.json.tmp` files are removed. An unreadable manifest is logged and left in place with its dir.
  - SIGTERM/SIGINT (`lib.rs:run`): serve returns, the scheduler is aborted, then `expiry::save_on_shutdown` runs on a worker. It writes back edited and new files for each checkout whose key is cached (or probes to one), updates the manifest, keeps the checkout, and only then removes the socket. With no key it logs that the edits stay on tmpfs only.
- Test-only clock: `Clock` trait (`checkout/clock.rs`). Production uses `SystemClock`. Under `test-seams`, `LOKR_TEST_CLOCK=<file>` gives `OffsetFileClock` (real time plus the file's offset in seconds, re-read on every call), so the e2e tests move a running daemon's time forward. `LOKR_TEST_SEAM_HOOK` gains an `extract-entry` point (`seams.rs:checkout_seams_from_env`). `grep -a -c LOKR_TEST_CLOCK target/release/lokr-daemon` printed `0` (debug test build: `1`).
- Wire and CLI:
  - `--for` is parsed by the daemon with humantime, before key resolution, so a bad or zero duration fails before any password prompt. Without `--for` the daemon uses `checkout.default-duration` from the config passed to `run`.
  - `lokr checkout` prints only the checkout dir on stdout, so `cd "$(lokr checkout x.7z)"` works. The id, the expiry and the durability line go to stderr: ``edits are saved only by `lokr checkin <id>` or at expiry; until then they live on tmpfs and are lost on reboot, crash or power loss``.
  - `lokr checkin <id>` prints `checked in <id>: N files written back`, plus one line per keep-both rename. Ids are 8 lowercase hex digits; anything else is refused before it touches a path.
  - `lokr status` already rendered `(unsaved edits)`. The daemon now fills `checkouts` by hashing each checkout on a worker.
- Inverted pins: in `skeleton.rs`, `checkout` and `checkin` left the stub list, and `unlock_status_and_add_are_no_longer_stubs` became `built_subcommands_are_no_longer_stubs`, which now covers both.
- Tests:
  - `cargo test -p lokr --test checkout`: 11, the six named plus `checkout_extracts_to_runtime_dir_and_prints_the_durability_boundary`, `failed_extract_removes_partial_dir`, `for_overrides_the_configured_default`, `checkin_of_an_unknown_or_malformed_id_is_an_error`, `checkin_without_edits_needs_no_password`.
  - Daemon unit tests: `checkout/tests.rs` (14, including the scheduler under a `ManualClock`), `tree.rs`, `manifest.rs`, `clock.rs`, and 3 more in `server/tests.rs`.
  - Core unit tests: `extract.rs` (4, including a crafted AES archive holding `../escaped.txt`), `write_back.rs` (6), `digest::from_hex`.
  - Every e2e daemon is a `Daemon` guard, reaped on drop.
- Break-on-purpose: each named test failed under one mutant and passed again after restore.
  - `expiry_unlinks_unchanged`: `unlink_saved` returns early. `timed out waiting for the checkout to expire`.
  - `expiry_writes_back_edited_and_new`: `write_back` reports new files as `AlreadyThere`. The new files were then unlinked as "saved" and were missing from the archive (`left` lacked `fresh/deep.txt`, `new.txt`).
  - `expiry_without_key_keeps_edits`: the no-key branch does `remove_dir_all`. `edit kept: ... NotFound`.
  - `sigterm_writes_back_and_keeps_checkout`: the `save_on_shutdown` call dropped. The archive still held the old `a.txt` and no `new.txt`.
  - `concurrent_change_keeps_both`: replace without checking the entry still holds its checkout digest. The `saved as a.lokr-3fd30542.txt` line was missing, and the other writer's `a.txt` was overwritten.
  - `status_lists_unsaved_edits`: `unsaved_edits` forced false. The status line had no `(unsaved edits)`.

### Deviations
- The doc's manifest example id is 6 hex (`a1b2c3`); ids are 8 hex digits (32 random bits).
- "Schedule a tokio timer": one scheduler task over wall-clock deadlines, not one `tokio::time::sleep` per checkout. tokio's timers run on the monotonic clock, which stops during suspend, so a per-checkout sleep would expire late by the length of every suspend. Same effect, correct seam.
- `OpResult::CheckedIn` gained `written` and `saved_as: Vec<SavedAs { name, saved_as }>` (a wire change while unreleased), so the user learns where a keep-both edit went.
- The manifest's `entries` is updated after each write-back (the doc names it "sha256 at checkout"). Without that, a SIGTERM save would leave every saved edit showing as unsaved, and the next expiry would compare against a stale digest.
- Beyond the bullets: a checkout's empty directories are not written back (a directory holding a new file is implied by the file's name). Symlinks, FIFOs and sockets created in a checkout are not archive content: they are logged, skipped by the write-back, and removed with the tree. `checkin` of an id that an expiry finished during this daemon's life reports `checked in` with 0 written, instead of `no checkout`, so a `NeedPassword` -> `Unlock` -> resend that races the unlock-triggered retry does not error.

### Tradeoffs
- A 1s tick while checkouts exist vs sleeping exactly until the next deadline: the tick costs one wakeup a second, and in exchange a deadline passed during suspend, or moved by the test clock, fires within a second.
- Re-hash-then-rename-then-unlink per file (Phase 4's `delete_verified`) vs `remove_dir_all` after a scan: more syscalls, but an edit saved during the checkin is never deleted. The worst case is another round, or a kept checkout.
- Bounded settle rounds (3) vs looping until stable: a file rewritten continuously (a log being written into the checkout) keeps the checkout and logs an error instead of spinning.
- `status` hashes every checkout file on each call vs comparing size and mtime: exact, at the cost of reading the checkouts (tmpfs, on a worker thread).
- The shutdown save probes cached keys (`resolve_key`), so a KDF can run inside systemd's stop timeout. The unit's `TimeoutStopSec=5min` (Phase 8) covers that.

### Open questions
- A checkout whose archive was deleted or moved meanwhile: write-back recreates the archive at its old path with only the checkout's edited and new files (`write_back` logs a warning). Should it refuse instead and keep the edits?
- Should `lokr status` print each checkout's dir as well as its id? `CheckoutInfo` has no dir field yet.

## Phase 6: `merge`
### Design decisions
- Engine (`lokr-core/src/engine/merge.rs:merge`): `merge(src, src_key: Option<&ArchiveKey>, dst, dst_key, staging_root, hooks)`. Order, all under DST's archive lock:
  - SRC and DST with the same archive identity fail with `EngineError::SameArchive` before the lock is taken. After both are opened, a matching `(dev, ino)` (a hard link, a symlinked file) is the same error.
  - DST is opened with `open_accepted` first, so a refused DST fails before SRC is decoded or a byte is staged.
  - SRC is opened with its key, or with the empty password when it needs none (`source::open_with`). Every SRC entry name is validated (no `..`, no absolute, normalized) and duplicates are refused, before staging.
  - `stage_source` decodes each SRC block once. Each file entry is written to its own `0600`, `O_EXCL|O_NOFOLLOW` file in a fresh `0700` dir under `staging_root`, hashed while written. The dir is a `StagingDir` guard, removed on drop whether the merge succeeded or not. A staging write failure is reported as itself, not folded into the decoder's "maybe bad password" (same capture pattern as `extract`).
  - DST entries are hashed only at the names a placement can look at: each SRC file's name and both keep-both forms (as `write_back` does). Merging only new names decodes no DST block (`dst_blocks_hashed == 0`, test `new_names_hash_no_dst_block_and_copy_every_dst_block_raw`).
  - Placement is `collision::place_keep_both` over the DST slots, updated as each SRC entry is placed: dedupe, insert under the name, or insert under the short or full keep-both name. The full-hash name taken by other content is `CollisionError::FullHashNameTaken`, before anything is written.
  - The write is `write_locked` with an empty `remove`: every DST block is copied raw, the new SRC entries are one new block under DST's key, and the inventory gate runs as for any write. Nothing new means no write at all (`publish: None`), so a re-merge leaves DST byte-identical.
  - After the write, each written entry's digest (taken while the staging file fed the encoder) must equal the digest taken while SRC was decoded.
- `EntrySource::Staged { path, meta: EntryMeta }` (`engine/write.rs`): read like `Path` (`O_NOFOLLOW`), but the entry keeps the SRC entry's times and Windows/Unix attributes instead of the staging file's. Empty SRC files are staged as empty files and go through the same path. Test: `merged_entry_keeps_the_source_entry_times`.
- A SRC directory entry is deduped when DST has that directory, added when the name is free, and refused (`SpecProblem::DirOverFile`) when DST has a file of that name. A SRC file whose name is a DST directory gets the keep-both name (`Slot::Dir` is never the same content).
- SRC is never locked, written or deleted. The merge reads the inode it opened, so a concurrent `add` to SRC (temp + rename) does not change what is read. Not locking SRC also rules out a lock-order deadlock between `merge a b` and `merge b a`.
- Daemon (`lokr-daemon/src/server.rs:merge`): everything that can fail without a key fails first: the same identity (`cannot merge <dst> into itself`), a missing SRC or DST (`no archive at`), and a DST whose header is plaintext (the policy error). Then SRC's key, then DST's key; each missing one is a `NeedPassword`, so a merge across two passwords prompts twice at most (test `merge_across_passwords_opens_with_dst_key` counts two `send: Unlock` lines in the CLI log). `PublishedUncertain` is an error (`archive written, durability not confirmed`), as for `add`.
- Staging root (`lokr-daemon/src/merge.rs`): `$XDG_RUNTIME_DIR/lokr/merge/`, created `0700` and owner-checked through `instance::prepare_runtime_dir`. At startup, after checkout recovery and while holding the instance lock, `clear_stale_staging` removes whatever a killed daemon left there. Test: `stale_merge_staging_is_cleared_at_startup`.
- Wire and CLI: `OpResult::Merged { added, deduped, renamed: Vec<SavedAs> }`. `lokr merge` prints `merged <src> into <dst>: added N, renamed M, deduped K`, plus one line per rename: `<name> holds other content in <dst>; the incoming entry is saved as <saved_as>`.
- Orchestrator decision 1 (resolves the Phase 3 open question, a merge SRC with a plaintext header):
  - `engine::protection(path)` classifies an archive without a password: `HeaderEncrypted`, `BlocksEncrypted` (plaintext header over at least one AES block, what `7z a -p` without `-mhe` writes), or `Plaintext`.
  - `custody::unlock`: `HeaderEncrypted` opens the header with the password, as before. `BlocksEncrypted` accepts the password only after `engine::check_block_password` decodes the smallest AES block whose entries all carry a CRC32, every entry read to its end so the decoder's CRC32 check runs. No such block is `EngineError::PasswordUncheckable`. `Plaintext` is refused with `<archive> is not encrypted: it needs no password`. An unchecked password is never cached.
  - `custody::resolve_source_key` (merge SRC only): `Plaintext` needs no key (`SourceKey::NotNeeded`, the engine reads it with the empty password). `BlocksEncrypted` uses only a key that `Unlock` cached for that archive after the block check; no cached key is probed against it. `HeaderEncrypted` goes through `resolve_key`, whose probe still runs only on an accepted archive.
  - Inverted pin: `custody::tests::unlock_plaintext_header_archive_is_refused` became `unlock_unencrypted_archive_is_refused_as_needing_no_password`. New: `unlock_plaintext_header_checks_the_password_on_a_block`, `source_key_resolution_by_protection`. Break-on-purpose: caching a `BlocksEncrypted` password without the block check failed `unlock_plaintext_header_checks_the_password_on_a_block` (`called Result::unwrap_err() on an Ok value`).
- Orchestrator decision 2 (Phase 5 open question, archive deleted or moved while checked out): keep the current behavior. Write-back recreates the archive with the checkout's edited and new files and logs a warning, because that keeps the edits encrypted instead of losing them on tmpfs. No code change.
- Orchestrator decision 3 (Phase 5 open question, the checkout dir in `lokr status`): not in scope. No code change.
- Inverted pin: `skeleton.rs`'s `unbuilt_subcommands_exit_1_not_implemented` had `merge` as its only case and is removed; `merge` joined `built_subcommands_are_no_longer_stubs`, which now covers every subcommand.
- Tests:
  - `cargo test -p lokr --test merge`: 9, the six named plus `merge_same_archive_is_an_error_before_any_password`, `merge_src_without_encryption_or_with_a_plaintext_header`, `stale_merge_staging_is_cleared_at_startup`. Every daemon is a `Daemon` guard, reaped on drop.
  - Core: `engine/merge/tests.rs` (12) and `engine/protection.rs` (3).
  - Daemon: `merge.rs` (3), `custody.rs` (3 new or inverted), `server/tests.rs` (`merge_asks_for_each_archive_once_then_merges`, `merge_into_itself_or_a_missing_archive_fails_before_a_password`).
- Break-on-purpose, each named test failed under one mutant in `engine/merge.rs` and passed again after restore:
  - `merge_identical_entry_once`: identical content written again under its keep-both name instead of deduped. Got `added 1, renamed 1, deduped 0`. (A first mutant, ignoring DST's slots, also failed it, through the engine's `NameExists` guard.)
  - `merge_conflict_renames_incoming`: a conflicting incoming entry dropped instead of renamed. Got `added 0, renamed 0, deduped 1`.
  - `merge_conflict_with_occupied_suffix`: the full-hash name left out of the hashed candidates. The blocked merge failed with `entry "a.lokr-3a74...225d.txt" already exists and is not being replaced`, not the collision error, and the stderr assertion failed.
  - `merge_twice_is_idempotent`: DST rewritten even with nothing new. `DST not rewritten` failed (a new salt and IV changed the bytes).
  - `merge_across_passwords_opens_with_dst_key`: the write under SRC's key. `open archive: WrongPassword` with DST's key.
  - `merge_refuses_weak_dst`: DST opened with `open` instead of `open_accepted`. Exit `Some(0)`, expected `Some(1)`.

### Deviations
- `OpResult::Merged` changed from `{ added, renamed: u32, deduped }` to `{ added, deduped, renamed: Vec<SavedAs> }`, a wire change while unreleased, so the user learns where each renamed entry went (as `CheckedIn.saved_as` does).
- "Stream-decode SRC entries" stages each decoded entry to a file under `$XDG_RUNTIME_DIR/lokr/merge/<pid>-<n>/` and then feeds the encoder from it. sevenz's decoder is callback-driven and its encoder pulls from readers, so the two cannot be chained without a thread per entry. SRC is still decoded once, block by block, and its plaintext touches only tmpfs. Same effect, correct seam.
- A missing DST is an error (`no archive at`), not a new archive: a typo in DST would otherwise create a new archive silently. The doc does not say either way.
- Beyond the bullets: the `(dev, ino)` same-file check, SRC entry-name validation, the directory-over-file refusal, keeping SRC entries' times and attributes, and clearing stale staging at startup.

### Tradeoffs
- One decode pass that stages every SRC file vs a hash-only pass, then a second decode of only the blocks with entries to add: one pass decodes each SRC block once, at the cost of staging entries that turn out to be deduped (on tmpfs, removed when the merge ends). A re-merge of a large SRC therefore stages all of it once.
- Holding DST's lock for the whole merge (SRC decode and staging included) vs locking only around the write: the DST hashes that placement relies on cannot go stale under a concurrent `add`, at the cost of blocking writes to DST during the SRC decode.
- The post-write digest check fails after the rename has happened. Moving it before the rename would need the staging digests inside the engine's write path. The staging dir is `0700` on tmpfs, and the threat model excludes a hostile same-uid writer, so the check exists to make a fault loud, not to keep it out of DST.

### Open questions
- Should `merge` create a missing DST (re-encrypting SRC into a new lokr archive) instead of refusing it?

## Phase 7: Watch
### Design decisions
- Module layout (`lokr-daemon/src/watch.rs` + `watch/{ready,worker,tests}.rs`): `WatchSpec` (one config entry resolved and checked), `Watchers` (start, `status`, `flush`, `shutdown`), `Worker` (one thread per active entry), `Pending` (the readiness rule, pure over the `Instant`s and file snapshots it is given).
- One watcher per config entry: its own `notify::RecommendedWatcher` (its own inotify instance, so a `Rescan` concerns one entry), created with `Config::default().with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE)` and watched `NonRecursive`. The mask is passed to `RecommendedWatcher::new`; notify 9 fixes it at creation (`config.rs:170`, "This can't be changed during runtime"). APIs confirmed in `notify-9.0.0/src/config.rs:155-190`, `notify-types-2.3.1/src/event.rs:308-348,403` (`AccessKind::Close(AccessMode::Write)` is `ACCESS_CLOSE`), and `notify-9.0.0/src/inotify.rs:591` (queue overflow emits `EventKind::Other` with `Flag::Rescan`; `Event::need_rescan`).
- Candidates (`watch/worker.rs:on_event`): `Access(Close(Write))` and `Modify(Name(To))` offer each path; `Modify(Name(Both))` forgets the old name and offers the new one (a download renamed from `x.part` to `x.pdf` in place); `Modify(Name(From))` and `Remove` forget. A create or a data write alone never offers a file.
- Readiness (`watch/ready.rs:Pending`): each candidate carries a `Snapshot` (dev, inode, size, mtime). Every tick re-stats the candidates; a changed snapshot restarts that file's quiet period, a gone or no longer eligible file is dropped. A batch is taken only when the entry has had no new candidate for the debounce, and holds every candidate unchanged for the debounce; files still changing stay for a later batch. An event on a pending file restarts its quiet period; a scan finding a pending file does not.
- Tick: a quarter of the debounce, clamped to 10ms..250ms (`watch.rs:WatchSpec::tick`).
- Eligibility (`watch.rs:WatchSpec::snapshot`): directly in the watch dir, file name matched by the `globset` patterns, a regular file by `lstat` (a symlink never is), and not excluded. Excluded (`WatchSpec::is_excluded`): the archive identity, `names::is_lokr_internal` (temp, lock, delete staging), and anything under lokr's canonical runtime dir (checkouts and merge staging). A watch path under lokr's runtime dir is refused at start.
- One `add` per batch (`worker.rs:Worker::add`): the batch becomes `AddPath { given: <file name>, path: <absolute> }` with the watch dir as cwd, then `add::plan` and `add::run`, the same functions `lokr add` reaches. Same rejections, dedupe and replace, verified delete under the archive lock. Entries are named by file name.
- No key (`worker.rs:archive_batch`): `custody::resolve_key` (cached key, else probe, as for `lokr add`). `NeedPassword` logs `watch <dir>: no key for <archive>; leaving N files in place until `lokr unlock <archive>``, and the batch is held. A held batch is neither retried nor warned about again until a new file joins it (a new batch: one more warning) or `Unlock` of that archive sends `Flush` (`server.rs` `Unlock` handler -> `Watchers::flush`).
- Startup: `Watchers::start` registers each notify watch, then runs the startup scan, then spawns the thread. `run` now starts the watchers before binding the socket, so once a client can connect, every watch is registered and scanned. A failed entry (missing path, not a directory, relative path, no or bad pattern, zero debounce, bad archive name) is logged as `watch <path>: <why>; this watcher is inactive` and reported `active: false` by `lokr status`; the others run.
- Shutdown: after `serve` returns, `Watchers::shutdown` sends `Stop` to each worker and joins it, so a batch in progress finishes before the checkout save and the socket removal.
- `~` and `~/...` in a watch `path` expand to the home dir (`lokr-core/src/config.rs:expand_home`), since the example config uses `~/Downloads/statements`.
- Rescan seam (`seams.rs:WatchSeams`, behind `test-seams`): `LOKR_TEST_WATCH_SEAM=<dir>`. While `<dir>/mute` exists the notify handler drops every event (a lost queue). When `<dir>/rescan` appears, a worker removes it and feeds `Event::new(EventKind::Other).set_flag(Flag::Rescan)` through the same `on_event` that notify's events take. `cargo tree -e normal -p lokr` shows `lokr-daemon` with no features; `grep -a -c LOKR_TEST_WATCH_SEAM target/release/lokr-daemon` printed `0` (debug test build: `1`).
- Tests:
  - `cargo test -p lokr --test watch`: 8, the six named plus `startup_scan_archives_files_already_there` and `missing_watch_path_is_inactive_and_the_others_run`. Debounce 400ms (1s for the growing-file test), every wait polls under a 20s deadline, every daemon is a `Daemon` guard reaped on drop. The suite passed 5 runs in a row (about 29s each).
  - `lokr-daemon` unit tests: `watch/ready.rs` (6), `watch/tests.rs` (11: spec resolution and refusals, eligibility and exclusions, one add per batch, create vs moved-in, rescan, no-key hold and flush, a rejected batch, a missing path among others). `lokr-core`: `expand_home_expands_only_a_leading_tilde`.
- Break-on-purpose, each named test failed under one mutant and passed again after restore:
  - `burst_is_one_rewrite`: `archive_batch` takes one file per batch. Five `batch of 1` lines, `left: 5`.
  - `open_file_not_archived`: `Create` offers a file. `assertion failed: w.file("held.pdf").exists()`.
  - `growing_file_waits_for_stable_size`: a changed snapshot does not restart the quiet period. `grow.pdf was archived while growing (after 20 chunks)`.
  - `archive_write_does_not_retrigger`: the archive-identity exclusion removed (pattern `*`). `timed out waiting for the second batch to finish` (an extra, failed batch for `box.7z`).
  - `locked_archive_queues_until_unlock`: the `Unlock` handler does not flush the watchers. Timed out waiting for `a.pdf`, `b.pdf`, `c.pdf` to be archived.
  - `rescan_picks_up_missed_files`: the `Rescan` branch returns without scanning. Timed out waiting for `x.pdf`, `y.pdf`.
- Orchestrator decision (resolves the Phase 6 open question, a missing merge DST): `merge` with a missing DST stays an error (`no archive at`). The doc says merge into a target; creating one is unrequested scope. No code change.

### Deviations
- `notify-debouncer-full` is not used. The readiness rule (snapshot unchanged across the quiet period) is the debounce, and it has to run on scan-found files, which have no events for an event-keyed debouncer to time. Putting debouncer-full in front would wait out the quiet period twice and still need the stat check. Same effect, correct seam.
- Only the watch dir's own entries are watched (`RecursiveMode::NonRecursive`). The doc says "files found in `path`" and matches patterns against the file name; recursion would need subdirectory entry names and directory removal rules the doc does not give.
- Refusals beyond the bullets, each logged and shown inactive: a relative path, a path that is not a directory, a path under lokr's runtime dir, an empty pattern list, a bad glob, a zero debounce.
- `run` binds the socket after the checkouts are recovered and the watchers started (before, it bound first). The instance lock is still taken first, so only the lock holder touches the socket.
- `lokr.example.yml`'s watch comment now says: direct entries only, unchanged for `debounce`, `~` expands, a missing path is skipped and shown inactive.

### Tradeoffs
- A thread per watcher with a `recv_timeout` tick vs tokio tasks: the batch is blocking archive work and notify delivers on its own thread; a plain thread keeps the readiness loop simple and off the tokio pool.
- An entry is quiet only after its last new candidate, not after its last data write: a file being appended to without a close (a log matching the pattern) delays only itself, not the rest of the batch.
- A batch that fails (`add::plan` refuses a file that turned into a symlink between readiness and the add, a write error) is logged and dropped from pending rather than retried every tick. Its files stay on disk and come back on their next event, a rescan, or a daemon restart.
- `resolve_key` may probe cached keys (one KDF each) when a batch is ready and the archive has no cached key. The held batch is not re-probed on every tick, only on a new file or a flush.
- Readiness by stat cannot see a writer that holds a file open and pauses longer than the debounce after its file was offered by a scan (scan-found files have no close event). The doc's rule accepts this; close-after-write covers files written while the daemon runs.

### Open questions
- Should a watch entry also cover subdirectories of `path` (entries named `<sub>/<file>`, empty subdirectories removed)? Not built.

## Phase 8: Unit file and README
### Design decisions
- `systemd/lokr-daemon.service`: aka's shape (`Type=simple`, `Restart=always`, `RestartSec=5`, `WantedBy=default.target`) with `ExecStart=%h/.cargo/bin/lokr-daemon` and `TimeoutStopSec=5min`. No `Environment` line, no secrets. aka's `After=graphical-session.target` is left out: the daemon needs only `$XDG_RUNTIME_DIR`, which the user manager provides, and the doc's list does not include it.
- `crates/lokr/tests/unit_file.rs`: `unit_file_shape` parses the unit as plain INI (no `systemd-analyze`) and asserts each key appears exactly once with the doc's value, `ExecStart` ends in `/lokr-daemon`, and neither `Environment` nor `EnvironmentFile` appears in any section. Two small tests pin the parser itself.
- Break-on-purpose: `TimeoutStopSec=90s` failed it (`left: "90s"`, `right: "5min"`); an added `Environment=PATH=/bin` failed it (`[Service] must carry no Environment line`). The unit was restored and the test passed again.
- README replaces the stub. It describes the code as built: tar-style entry names from the typed path, `lokr checkout` printing only the dir on stdout (id, expiry and durability line on stderr), merge refusing a missing DST, watch non-recursive with `~` expansion, per-watch keys needing `lokr unlock` after a daemon start, the custody model, the checkout durability boundary, the swap and hibernation precondition, and the operator install steps from Blast Radius in order.
- Orchestrator decision (Phase 7 open question): watch stays non-recursive. The doc matches patterns against the file name only; subdirectories are unrequested scope. The README says so. No code change.
- Orchestrator decision (Phase 7 tradeoff): a batch rejected by `add::plan` is logged and dropped from pending, not retried each tick. Acceptable: the rejection is a safety refusal, and the files stay on disk for the next event, rescan or restart. The README says so. No code change.

### Deviations
- The unit carries `RestartSec=5` (from aka) and a `Description`, which the doc's list does not name. Same shape as aka.
- Final-phase commit also stages the design doc, which was untracked. Its `Status:` line is unchanged (Approved); the orchestrator flips it.

### Tradeoffs
- A hand-rolled INI parse in the test vs a dev-dependency on an INI crate: the unit is a dozen lines, and the test then has no new dependency.
- The README states the swap precondition as the operator's to check rather than the daemon probing `/proc/swaps` at start: the doc makes it an operator-owned precondition, and a probe would add behavior no phase specifies.

### Open questions
- The operator steps (install, write config, copy the unit, enable the service, `/cli-shakedown`) are not executed here. They run after release, outside the build.

## Audit round 3 fixes
Post-build fix pass for the round 3 implementation audit (review-panel run 4ecfdeeb, Staff Engineer findings, synthesis numbering). Findings 1-8 are the synthesis's must-fix and cheap-win items; finding 9 is the synthesis's OPEN 1 password.rs nit. Each fix carries a regression test that failed with the fix neutralized and passes with it.

### Design decisions
- Finding 1 (file-vs-directory clash): `lokr-core/src/engine/write.rs:check_tree_extractable`, called from `validate_spec`. It builds the whole resulting tree (kept entries plus added ones) and refuses a file that is an ancestor of any other entry with the new `SpecProblem::FileIsParent { file, entry }`. It sits in `write_locked`, so add, checkout write-back and merge all go through it, implicit parents included (a merge SRC holding only `a/b` into a DST holding file `a`). Probe P-A now fails the second add with exit 1, `a/b` kept, and `lokr checkout` of the archive still works. Tests: `engine::tests::{add_refuses_an_entry_under_an_archived_file, add_refuses_a_file_over_an_archived_subtree, write_refuses_a_file_and_its_child_in_one_batch, write_allows_replacing_a_file_by_a_subtree}`, `engine::merge::tests::src_entry_under_a_dst_file_is_an_error_before_writing`, e2e `tests/add.rs:add_refuses_an_entry_under_an_archived_file`.
- Finding 2 (retry after PublishedUncertain): `lokr-core/src/engine/write.rs:confirm_unchanged_durable`. On the nothing-to-write path, `add_locked` and `write_back_locked` fsync the archive and its parent dir. Success keeps `publish: None`; a failed fsync returns `Publish::PublishedUncertain`, so the daemon keeps every source and exits 1 and a checkout is kept. New write hook `WriteHooks::before_unchanged_sync`, exposed as the `unchanged-sync` point of the `LOKR_TEST_SEAM_HOOK` script. Tests: `engine::tests::unchanged_retry_after_uncertain_publish_confirms_durability`, `engine::write_back::tests::already_there_confirms_durability_before_success`, e2e `tests/add.rs:add_retry_after_uncertain_publish_deletes_only_after_fsync` (uncertain add, identical retry with the fsync still failing keeps both sources and exits 1, retry after the fsync succeeds deletes them).
- Finding 3 (release wiring): `.github/workflows/release.yml` passes `targets: "linux-amd64 linux-arm64"` and `bin-names: "lokr lokr-daemon"`. The pinned `rust-cli-release.yml@v2.4.2` inputs were read with `gh api`: `targets` is "Space-separated target suffixes. Any of: linux-amd64 linux-arm64 macos-x86_64 macos-arm64." (default all four), `bin-names` is "Space-separated workspace binaries to ship in the tarball (default: repo name)". `otto install` now runs `cargo install --path crates/lokr`, matching the README.
- Finding 4 (log filter): `lokr-core/src/logging.rs:init` uses `env_logger::Env::default().default_filter_or(DEFAULT_FILTER)` with `DEFAULT_FILTER = "info"`. Test: `tests/custody.rs:daemon_logs_info_with_rust_log_unset` (a daemon started with `RUST_LOG` removed writes an INFO line and no DEBUG line); harness gained `Env::start_daemon_without_log_filter`.
- Finding 5 (archive under the runtime dir): new `lokr-daemon/src/destination.rs:check_archive_destination`, called for the add archive (`server::add`), the merge DST (`server::merge`) and a watch archive (`WatchSpec::resolve`), before any key is asked for. Tests: `destination::tests::*`, `watch::tests::resolve_refuses_an_archive_under_the_runtime_dir`, e2e `tests/add.rs:add_refuses_an_archive_under_the_runtime_dir`, `tests/merge.rs:merge_refuses_a_dst_under_the_runtime_dir`.
- Finding 6 (watch exclusions and archive location): `Watchers::start` resolves every entry first and sets each spec's new `watch_archives` to every configured archive identity (an inactive entry's archive included, best effort via `configured_archive`); `WatchSpec::is_excluded` refuses any of them. `WatchSpec::resolve` refuses an archive whose parent is not the watch dir (absolute, `../x.7z`, `sub/x.7z`), so the entry is logged and inactive. `Watchers::specs` exposes the running specs. Tests: `watch::tests::{resolve_refuses_an_archive_outside_the_watch_dir, start_marks_an_archive_outside_the_watch_dir_inactive, every_configured_archive_is_excluded}`.
- Finding 7 (expiry): `lokr-daemon/src/checkout.rs`: expiry attempts end in `Attempt::{Done, NeedsKey, Failed}`. `retry_waiting` marks an in-flight checkout (`unlocked_in_flight`); a `NeedsKey` attempt that saw an unlock runs again at once. Only `NeedsKey` waits for the next Unlock; `Failed` sets `retry_at = now + ERROR_RETRY` (30s) and `take_due` runs it then with no unlock. Tests: `checkout::tests::{an_unlock_during_an_expiry_in_flight_is_not_lost, a_failed_expiry_retries_on_the_scheduler_without_an_unlock, expire_with_an_unreadable_archive_retries_on_the_scheduler}`.
- Finding 8 (checkout deadline and cleanup): `lokr-daemon/src/checkout/manifest.rs:deadline` computes the deadline with checked arithmetic, rounds it UP to whole seconds, and checks it formats as RFC 3339 (`try_format_time`); `Checkouts::create` calls it before `make_dir` and the extract. A failed `remove_dir_all` of the partial dir is reported with its path instead of "nothing was left behind". Tests: `checkout::manifest::tests::{deadline_rounds_up_to_whole_seconds, deadline_out_of_range_is_an_error}`, `checkout::tests::{an_out_of_range_duration_fails_before_extracting, failed_extract_reports_a_partial_dir_it_could_not_remove, a_sub_second_duration_is_not_due_at_once}`.
- Finding 9 (password.rs): the stdin scratch byte is a `Zeroizing<[u8; 1]>`, zeroized on drop on every return including the read-error one. A password longer than `PASSWORD_CAPACITY` (4096 bytes) is refused before the buffer could grow, so it never reallocates. Tests: `password::tests::{a_password_longer_than_the_buffer_is_refused, a_read_error_is_an_error}`.
- Deferred, no code change (synthesis items 9-13):
  - Synthesis 9 (symlinked parent, hard link to the archive, merge `(dev, ino)` check after password resolution): a hardening of the loud-rejection list beyond what the doc names; it needs a design call on resolving every path component, not a patch in this pass.
  - Synthesis 10 (path-keyed cache hit never revalidated; response encoder has no length cap): both are protocol and custody changes with their own failure modes (a revalidation probe per op; a server-side cap policy for large merge reports); left for a design decision.
  - Synthesis 11 (inventory name binding blind to equal-size, equal-CRC32 entries swapped within one block): a limit of the doc's own proof design, not a skipped bullet; closing it means comparing substream ordinals, a design change to the gate.
  - Synthesis 12 (daemon never checks `$XDG_RUNTIME_DIR` is tmpfs): the README states it as an operator precondition and it holds on this host; adding a statfs check is new behavior the doc does not specify.
  - Synthesis 13 (watch readiness checked before the archive lock; SIGTERM aborts the scheduler without joining running expiry jobs): unverified by the synthesis, and both touch concurrency ordering that needs its own reproduction before a change.

### Deviations
- Finding 2 reuses `Publish::PublishedUncertain` for an unchanged archive whose fsync failed, so the CLI still prints `archive written, durability not confirmed`; the wrapped error says `cannot fsync the unchanged archive`. Same effect (every source kept, exit 1), no new variant for callers to match.
- Finding 7's non-key retry interval is a constant (`checkout::ERROR_RETRY`, 30s), not a config key. The README states it.
- Finding 8 changes deadline rounding from truncation to rounding up; `whole_seconds` and its test `whole_seconds_truncates` are replaced by `deadline` and `deadline_rounds_up_to_whole_seconds`, and `tests/checkout.rs:for_overrides_the_configured_default` allows the extra second (follow-up commit 19477d9).
- Finding 5 made `server::tests::merge_asks_for_each_archive_once_then_merges` invalid as written (its archives sat in its runtime dir); its runtime dir moved to `<scratch>/run` (follow-up commit 4feb3bf).
- The README was updated for findings 3, 4, 5, 6, 7 and 9, and `lokr.example.yml`'s `archive` comment for finding 6.

### Tradeoffs
- Finding 1: one whole-tree check in `validate_spec` vs per-writer checks in add, write-back and merge: one seam covers every writer and cannot drift. It also refuses further writes to an archive that already holds a clash; a remove that clears the clash still passes.
- Finding 2: fsync on every nothing-to-write add and write-back vs remembering an uncertain publish across calls: the fsync is cheap, survives a daemon restart, and needs no state.
- Finding 6: exclude every configured archive vs refuse two watches on one folder: two watches on one folder with different patterns is a legitimate config; excluding each other's archive keeps it working.
- Finding 7: a fixed 30s retry for non-key errors vs retry every tick: a persistent failure (an unreadable archive) logs once per 30s instead of once per second.
- Finding 9: refuse a password over 4096 bytes vs zeroize-then-grow: refusing keeps one buffer with no copies at all, and no archive password needs more.

### Open questions
- Finding 1 and checkout write-back: a user who deletes file `a` in a checkout and creates a directory `a/` with files under it now gets a refused write-back (write-back never removes entries, so `a` stays beside `a/...`). Expiry keeps the checkout and retries every 30s with the error logged. Should write-back place such files under a keep-both name instead?
- Finding 3: the release wiring is verified against the pinned workflow's source only; no tag build has run.
- Should `checkout::ERROR_RETRY` become a config key?

## Audit round 3 fixes: orchestrator decisions

### Design decisions
- Write-back after a checked-out file becomes a folder (`a` deleted, `a/` created): keep the refusal. Write-back never removes entries, the edits stay on tmpfs, `lokr status` lists them as unsaved, and expiry retries on the scheduler. A keep-both rename for folders is unrequested scope.
- The 30-second expiry retry (`ERROR_RETRY`) stays a constant. No config key: nothing in the doc asks for one.

### Deviations
None.

### Tradeoffs
- Refusal plus retry vs auto-rename of the folder: refusal never invents archive names the user did not choose, and loses nothing while the daemon runs.

### Open questions
None.
