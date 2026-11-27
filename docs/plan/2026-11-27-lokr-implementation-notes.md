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
