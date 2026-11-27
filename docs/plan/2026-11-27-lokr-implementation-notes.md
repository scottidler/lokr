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
