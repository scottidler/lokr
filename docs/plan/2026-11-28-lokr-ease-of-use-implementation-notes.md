# Implementation notes: lokr ease of use

Design: `docs/plan/2026-11-28-lokr-ease-of-use.md`. One section per phase, append-only.

## Phase 1: Locks move to the runtime dir

### Design decisions
- The lock dir is a type, not a bare path: `lokr_core::engine::LockDir` (`engine/lock.rs`). Every engine writer (`add`, `add_and_then`, `write`, `write_back`, `remove`, `merge`) and `with_archive_lock` take `&LockDir` just before the hooks argument. A newtype means a call cannot swap the archive path and the lock dir, which are both paths. The engine never creates the dir and never reads `XDG_RUNTIME_DIR`; a missing dir is a loud `cannot open lock file` error (`a_missing_lock_dir_is_an_error_and_the_body_does_not_run`).
- The lock name is built in `names::lock_path(lock_dir, archive)`: the 64 hex digits of the SHA-256 of the identity's bytes. `names.rs` stays the one owner of on-disk names. `LEGACY_LOCK_SUFFIX` and `names::is_legacy_lock_sidecar` keep `.lokr-lock` lokr-internal, so add and the watch still refuse an old sidecar.
- `lokr_core::runtime::lock_dir(runtime_dir)` gives `<runtime>/locks`, beside `socket_path` and `daemon_lock_path`.
- The daemon gets its lock dir from `instance::prepare_lock_dir(runtime_dir, uid)`, which runs `prepare_runtime_dir` (0700, owned, not a symlink) and returns the `LockDir`. `run` calls it once at startup. `Daemon::locks`, `Checkouts::locks` and the watch worker call it before each use, as `merge::prepare_staging` and `Checkouts::ensure_root` already do. A lock dir removed while the daemon runs is recreated, so writes don't fail.
- `Checkouts::new` takes the runtime dir (a new second argument) so create and settle can lock. The watch worker uses `nix::unistd::getuid()`: `WatchSpec` carries no uid, and the daemon's own uid is the only right owner.
- D2 lives in a new module, `engine/stamp.rs`: `ArchiveStamp` (dev, ino, size, mtime with nanoseconds), `ensure_unchanged` and `rename_noreplace`. `OpenArchive` records the stamp from `fstat` on its own fd at open (`source.rs` `open_with`). Nothing does a second lookup of the path.
- `write.rs` `publish`: over an existing archive it runs `ensure_unchanged`, then `rename`. For a new archive (`existing` is `None`) it uses `renameat2(RENAME_NOREPLACE)`, and `EEXIST` becomes `ArchiveChanged`. The check runs after the `before_rename` hook, so a test can change the archive at the last moment.
- `confirm_unchanged` (formerly `confirm_unchanged_durable`) runs the stamp check after the fsyncs on both no-write paths: the unchanged add, and an unchanged write-back. Checkout settlement deletes plaintext on the strength of a write-back, so that is a source delete too. `add_and_then`'s `then` (the daemon's source cleanup) never runs when it fails.
- Settlement: `checkout/tree.rs` `remove_legacy_sidecar` replaces `remove_orphan_lock`. It unlinks an empty file whose name ends `.lokr-lock`, with no lock taken (no writer holds one any more). A file with that name that holds bytes is not lokr's, and stays.
- Test lock dirs: fixtures whose test checks the archive dir (`engine/tests.rs`, `engine/remove/tests.rs`) keep a separate `TempDir` as the lock dir. Tests unrelated to locking (`extract`, `protection`, `write_back`, `interop`, daemon `add`/`custody`/`server` fixtures) use their own temp dir. The e2e `Env::locks()` creates `$XDG_RUNTIME_DIR/lokr/locks` 0700, so an archive the engine writes directly takes the same lock the daemon does.
- Each new named test was broken once on purpose and seen to fail, then restored:
  - `a_250_byte_archive_name_publishes` and `add_leaves_only_the_archive_in_its_dir`: `LockDir::lock_path` changed back to `<archive>.lokr-lock`. The first failed with `File name too long` (os error 36), the second with `["box.7z", "box.7z.lokr-lock"]` after add.
  - `publish_refuses_an_archive_replaced_under_it` and `publish_refuses_an_archive_rewritten_in_place`: `ensure_unchanged` removed from `publish`. Both writes returned `Published`.
  - `unchanged_add_keeps_sources_when_the_archive_changed`: the stamp check removed from `confirm_unchanged`. The add returned `Ok` and `then` ran.
  - `new_archive_publish_does_not_replace_one_created_meanwhile`: `rename_noreplace` swapped for `fs::rename`. The write returned `Published` over the other file.
  - `settlement_unlinks_a_legacy_sidecar`: `remove_legacy_sidecar` made to skip existing files. The checkin failed with `kept changing during checkin; it is kept`.

### Deviations
- `ArchiveChanged` on a publish comes back inside `EngineError::NotPublished { cause: ArchiveChanged }`, not bare. Every failure before the rename is `NotPublished` (temp removed, original untouched), and callers match that class. On the no-write paths (unchanged add or write-back) nothing was going to be published, so `ArchiveChanged` comes back bare. Same effect as the spec, correct seam.
- The D2 check also covers the unchanged write-back path, not only the unchanged add the spec names. Checkout settlement unlinks plaintext after it, which is a source delete under D2's "before any source delete".
- The design lists `plan.rs:453-456` and `tests/add.rs:513` among the sidecar-asserting tests. Both still assert the right behavior: a legacy `.lokr-lock` is refused as lokr-internal. They are kept, with the sidecar now made by hand (`tests/add.rs` relied on add creating it), and the plan.rs line gets a comment saying it is a legacy sidecar.
- `checkin_skips_the_lock_file_of_a_nested_checkout` is renamed `settlement_unlinks_a_legacy_sidecar`. It now asserts that a nested checkout leaves no sidecar, then hand-makes `inner.7z.lokr-lock` before the outer checkin, as the design says.
- `remove_if_settled_removes_an_orphan_lock_but_not_a_live_one` (tree.rs) is inverted into `remove_if_settled_removes_an_empty_legacy_sidecar_but_not_one_with_bytes`. The old rule (keep a lock whose archive exists) no longer applies.
- Two daemon server tests that write (`op_without_key_needs_password_then_unlock_resolves_it`, `remove_asks_for_a_password_then_removes_and_lists`) moved from the fake `/nonexistent/lokr-runtime` runtime dir to a temp one that exists (`daemon_in`). The daemon now needs a lock dir under its runtime dir to write.

### Tradeoffs
- `renameat2` through `libc` with one `unsafe` block (`stamp.rs` `rename_noreplace`) vs adding `nix` to lokr-core: libc is already a direct dependency of lokr-core, and the design allows no new crates. The daemon's precedent (`add/delete.rs`) uses nix, which lokr-core does not depend on.
- Lazily preparing the lock dir before each daemon op (one `mkdir` + `lstat` per write) vs preparing it once at startup: a lazy prepare matches the staging and checkouts dirs, survives the dir being removed, and keeps unit fixtures from creating the dir by hand.
- Per-fixture lock dirs in tests vs one process-wide lock dir: a process-wide `TempDir` in a static is never dropped and would leave a dir in `/tmp` every run.

### Open questions
- `README.md` (the `.lokr-lock` bullet, the checkout "writable archive directory" note, the 245-byte `ArchiveNameTooLong` limit) and `plugin/skills/add/SKILL.md` and `plugin/skills/rm/SKILL.md` (the "leave the `.lokr-lock` file" lines) now describe the old lock. The design gives those docs to Phase 8 ("names, ls, get, checkout reuse, locks, install"), so they are not touched here. Confirm Phase 8 should still own them, or fold them into an earlier phase.
- The add rejection text still reads `is a lokr temp, lock or delete staging file`. The "lock" is now only a legacy sidecar. Rewording it is Phase 3's (errors) to decide.
