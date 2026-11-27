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
