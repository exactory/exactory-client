# TDD Evidence Report: Automatic Update UX (`0.95.0-alpha.6`)

## Source plan

- Approved design spec: `docs/superpowers/specs/2026-12-09-auto-update-ux-design.md`
- Implementation plan: `docs/superpowers/plans/2026-12-10-auto-update-ux.md`

## User journeys

1. As a standalone CLI user on the default `auto` update mode, `exactory` starts immediately without blocking on the network, downloads and verifies newer GitHub Releases matching the current SemVer track in the background, replaces the active executable atomically, prints a one-line `active on next run` notice, and confirms the new version once on the next interactive start.
2. As a user who sets `update_mode` to `ask` (via `exactory config set-default --update-mode ask`, `/update mode ask`, or `EXACTORY_UPDATE_MODE=ask`), interactive sessions prompt before replacing the binary (at most once per candidate version per session on background discovery), and non-interactive commands write a single-line notice to stderr without waiting on stdin.
3. As a user running a pinned environment, setting `update_mode` to `off` disables automatic update checks while explicit `exactory update` and REPL `/update` invocations still execute.
4. As a Claude Code, Codex, or Antigravity plugin user invoking a non-hook command through `bin/exactory`, a version mismatch with `.claude-plugin/plugin.json` installs the declared version into `<plugin-root>/bin/exactory-native` (in `auto` mode, subject to a 15-minute cooldown per plugin root and version) and re-executes once on Unix with `EXACTORY_UPDATE_REEXECED=1`, leaving synchronous plugin hooks completely offline and state-free.
5. As a user inspecting update status or scripting around `exactory`, `exactory update --check --json` emits the fixed JSON contract (including explicit `null` `target_version` when up to date) with exit codes `1` and `2` reporting errors to stderr with empty stdout, and `exactory doctor` exposes a top-level `update` JSON object listing `mode`, `executable_path`, and `shadow_paths`.

## Task report

- **Spec and plan (`b748e8ec`)**: Committed approved design spec and task-by-task implementation plan.
- **Task 1 RED (`6e5375fb`)**: Added `flate2 = "1.1.11"` (`rust_backend`), `semver = "1.0.28"`, and `tar = "0.4.46"` (default features disabled) plus unit tests in `crates/exactory-core/src/fs_atomic.rs` and `crates/exactory-core/src/settings.rs`.
  - Command: `cargo test -p exactory-core --lib -- fs_atomic update_mode_tests`
  - Result: exited `101` with `E0425` (missing `write_atomic_executable_bytes`), `E0433` (missing `UpdateMode`), and `E0609` (missing `AppConfig.update_mode`).
- **Task 1 GREEN (`bbcdf2e3`)**: Added `write_atomic_executable_bytes` (mode `0755` via shared `write_atomic_bytes_with_mode`) and `UpdateMode` (`auto` default, `ask`, `off`) on `AppConfig`.
  - Command: `cargo test -p exactory-core --lib --locked -- fs_atomic update_mode_tests && cargo test -p exactory-core --test settings_vault --locked`
  - Result: exited `0` (4 passed in unit test filter, 5 passed in `settings_vault`).
- **Task 2 RED (`ed9c7381`)**: Added 13 unit and `wiremock` integration tests in `crates/exactory-core/tests/update_core.rs`.
  - Command: `cargo test -p exactory-core --test update_core --locked`
  - Result: exited `101` with `E0432: unresolved import exactory_core::update`.
- **Task 2 GREEN (`b0389ea0`)**: Implemented `crates/exactory-core/src/update.rs` and exported it from `crates/exactory-core/src/lib.rs`.
  - Command: `cargo test -p exactory-core --test update_core --locked`
  - Result: exited `0` (13 passed, 0 failed).
- **Task 3 RED (`61a2f0f7`)**: Added unit tests in `crates/exactory-agent/src/ui.rs` (`update_ui_tests`) and `crates/exactory-agent/src/repl.rs` (`update_repl_tests`).
  - Command: `cargo test -p exactory-agent --lib --locked -- update_ui_tests update_repl_tests`
  - Result: exited `101` with `E0560` (missing `update_mode` and `update_notice` on `BannerState`) and `E0433` (`UpdateMode`).
- **Task 3 GREEN (`4d9516c4`)**: Added `execute_foreground_update` to `exactory_core::update`, extended `BannerState` / `render_startup_banner` / `render_help_text` with `format_update_mode_badge` and `prompt_update_confirmation` in `ui.rs`, and wired background startup checks, pre-prompt polling/confirmation, and `/update` with tab completion in `repl.rs`.
  - Command: `cargo test -p exactory-agent --lib --locked -- update_ui_tests update_repl_tests`
  - Result: exited `0` (2 passed, 0 failed).
- **Task 4 RED (`51833df5`)**: Added 5 integration tests in `crates/exactory-cli/tests/auto_update_cli.rs`.
  - Command: `cargo test -p exactory-cli --test auto_update_cli --locked`
  - Result: exited `101` compiling `exactory-cli` (`E0063` missing new `ReplLaunchOptions` fields). First post-edit run exited `101` on `Command::Update` because Clap propagated `--version`; fixed with `#[command(disable_version_flag = true)]`.
- **Task 4 GREEN (`99c99828`)**: Wired `Command::Update`, `ConfigCommand::SetDefault --update-mode`, startup canonical `current_exe()` capture, plugin manifest sync with Unix `exec` and `EXACTORY_UPDATE_REEXECED=1`, detached `exactory update --background` spawning, `exactory doctor`'s top-level `update` JSON field, and added `foreground_update_handles_up_to_date_ask_declined_skipped_and_installed` to `update_core.rs`.
  - Commands: `cargo test -p exactory-core --test update_core --locked`, `cargo test -p exactory-cli --test auto_update_cli --locked`, `cargo test -p exactory-cli --bin exactory --locked`
  - Result: exited `0` (14 passed in `update_core`, 5 passed in `auto_update_cli`, 2 passed in `exactory-cli` bin unit tests).
- **Upstream merge (`d00b10f5`)**: Merged `origin/main` (`aa926cda`, `0.95.0-alpha.5`) cleanly with zero conflicts and updated the `ReplHelper::build` call in `update_repl_tests` to pass the new third parameter (`None`).
- **Review hardening and live smoke-test pass**: Addressed all 16 findings from the independent read-only Rust and security review subagent (2 HIGH, 8 MEDIUM, 6 LOW) plus 1 live smoke-test finding (excluding sibling `_resolve_exactory.sh` plugin wrapper scripts in `scan_shadow_binaries` even when `EXACTORY_PLUGIN_ROOT` is unset). Added 4 new regression tests in `crates/exactory-core/tests/update_core.rs` and 1 new assertion in `crates/exactory-cli/tests/auto_update_cli.rs` (for `EXACTORY_UPDATE_MODE=bogus exactory config set-default --update-mode auto`).
  - Highlighted fixes: cached unfiltered highest eligible track release alongside `etag` and `etag_url`; required valid `UpdateMode` label for `EXACTORY_UPDATE_MODE` to lift `CI` suppression and trigger REPL override notes; wrapped `GzDecoder` in `BoundedReader` capping total decompressed stream bytes (`max_binary_bytes + 16 MiB`); switched metadata saves to reload-and-merge `MetadataUpdatePatch` so concurrent `installed_targets`, `last_seen_version`, and `failed_targets` writes are preserved; persisted `etag_url` unconditionally on `200 OK` and scoped cooldown and cached `ask` stderr notices to the running track URL; rejected invalid `EXACTORY_UPDATE_MODE` with exit code `2` on `config set-default --update-mode`; skipped auto-sync and background trigger hooks during `exactory doctor`; hardened lock open with post-open regular-file and Unix `(dev, ino)` verification, step-by-step symlink-safe parent directory creation, strict `fs::canonicalize` on `plugin_root`, and `is_regular_executable_file` prior to cached plugin re-exec; pruned expired `failed_targets` in `save_update_state`; aligned REPL TTY guards with `Term::stderr()`; rejected non-default HTTPS ports in `validate_endpoint_url`; distinguished lock contention from lock I/O errors during plugin auto-sync; stopped background `auto` from replacing a strictly newer staged binary; cleared `bg_update_rx` and skipped stale `Available` prompts when switching to `/update mode off`; streamed SHA-256 hashing while reading archive HTTP chunks and dropped the archive buffer immediately after extraction; removed unused `UpdateMode::describe` and extracted shared helpers `build_skipped_staged_report` and `is_process_auto_update_eligible`.
  - Final verification commands (all exited `0`):
    - `cargo fmt --all -- --check`
    - `grep -rn '#\[allow(' crates/` (0 matches)
    - `cargo clippy --workspace --all-targets --locked -- -D warnings`
    - `cargo test --workspace --locked` (`test_targets=38 passed=177 failed=0 ignored=0`)
    - `cargo build --release --locked --bin exactory` (`exactory 0.95.0-alpha.6`)
    - `XDG_CONFIG_HOME=<tmp>/cfg XDG_STATE_HOME=<tmp>/state ./target/release/exactory update --check --json` (returned `status: "up_to_date"`, `target_version: null`, excluded plugin wrapper from `shadow_paths`)
    - `EXACTORY_UPDATE_MODE=off ./target/release/exactory doctor` (valid JSON with `version: "0.95.0-alpha.6"` and `update.mode: "off"`)
    - `./target/release/exactory plugin generate --root . --check` (`ok: 20 generated plugin files are up to date`)
    - `sh -n bin/_resolve_exactory.sh bin/exactory bin/exactory-hook scripts/install.sh`
    - Hook smoke tests for `antigravity`, `codex`, and `claude`
    - `git diff --check origin/main`

## Test specification

| Test | File | Guarantee |
|---|---|---|
| `writes_atomic_executable_file_with_0755_mode` | `crates/exactory-core/src/fs_atomic.rs` | Atomic executable writes set Unix mode `0755` without symlink traversal. |
| `parses_update_mode_labels_and_defaults_missing_config_field_to_auto` | `crates/exactory-core/src/settings.rs` | `UpdateMode` parses canonical names and aliases, rejects invalid labels, and defaults absent `config.json` field to `auto`. |
| `validates_release_version_grammar_and_semver` | `crates/exactory-core/tests/update_core.rs` | Invalid version strings fail with usage exit code `2`. |
| `selects_next_release_matching_stable_or_prerelease_track` | `crates/exactory-core/tests/update_core.rs` | Drafts are ignored, stable stays on stable, and prerelease advances across prereleases onto stable. |
| `parses_sha256sums_strictly` | `crates/exactory-core/tests/update_core.rs` | `SHA256SUMS` parser handles CRLF, `*`, and `./` prefixes and rejects missing, duplicate, or invalid digests. |
| `extracts_verified_targz_and_rejects_bad_archives` | `crates/exactory-core/tests/update_core.rs` | Flat and nested `exactory` files extract after SHA-256 verification; wrong digest, path traversal, symlink entry, duplicates, and oversized binaries fail. |
| `rejects_targz_exceeding_total_decompressed_stream_cap` | `crates/exactory-core/tests/update_core.rs` | `BoundedReader` stops gzip archives whose total decompressed stream exceeds the cap before processing trailing entries. |
| `checks_update_mode_precedence_and_eligibility_matrix` | `crates/exactory-core/tests/update_core.rs` | Env precedence warns on invalid fallback and rejects invalid strict mode; debug, `EXACTORY_BIN`, `CI`, and `Off` suppress auto-updates. |
| `resolves_standalone_and_plugin_update_plans` | `crates/exactory-core/tests/update_core.rs` | Standalone tracks releases; `--plugin-bin` and `bin/exactory-native` default to `plugin.json`; explicit `--version` overrides. |
| `isolates_per_target_state_and_prunes_caps` | `crates/exactory-core/tests/update_core.rs` | `installed_targets` tracks staged and acknowledged versions per canonical path, handles downgrades, and prunes caps. |
| `scans_shadow_binaries_with_before_after_and_skips_symlink_and_wrapper` | `crates/exactory-core/tests/update_core.rs` | `PATH` scanner reports `before` and `after` positions while deduplicating target symlinks and ignoring plugin wrappers. |
| `parses_retry_after_and_clamps_to_six_hours` | `crates/exactory-core/tests/update_core.rs` | `Retry-After` integer delays clamp to `21600` seconds. |
| `update_lock_rejects_nonblocking_and_times_out_when_held` | `crates/exactory-core/tests/update_core.rs` | Exclusive OS file lock rejects immediate contention and fails cleanly after the wait deadline. |
| `enforces_etag_url_matching_and_304_not_modified` | `crates/exactory-core/tests/update_core.rs` | Matching track URLs reuse `ETag` and `304 Not Modified`; cross-track switches omit `If-None-Match`. |
| `caches_unfiltered_track_latest_for_older_copy_on_304_and_isolates_tracks` | `crates/exactory-core/tests/update_core.rs` | An already-current caller caches the unfiltered track latest for older copies hitting `304`, and stable copies neither display prerelease cache entries nor share prerelease cooldown. |
| `rejects_disallowed_redirect_and_strips_query_from_last_error` | `crates/exactory-core/tests/update_core.rs` | Cross-allowlist redirects and non-HTTPS endpoints fail, and redirect query tokens do not persist in `last_error`. |
| `rejects_invalid_env_mode_in_ci_non_default_https_port_and_skips_sibling_plugin_wrapper` | `crates/exactory-core/tests/update_core.rs` | Invalid `EXACTORY_UPDATE_MODE` keeps `CI` suppression active, non-default HTTPS ports fail, `save_update_state` prunes expired `failed_targets`, and sibling `_resolve_exactory.sh` plugin wrappers are skipped when `EXACTORY_PLUGIN_ROOT` is unset. |
| `background_update_swaps_binary_in_auto_and_checks_only_in_ask` | `crates/exactory-core/tests/update_core.rs` | `wiremock` end-to-end download via allowlisted redirect replaces the binary (`0755`) in `auto` mode and records metadata only in `ask` mode. |
| `background_auto_update_does_not_downgrade_strictly_newer_staged_binary` | `crates/exactory-core/tests/update_core.rs` | Background `auto` skips installation when a strictly newer release is already staged at `current_exe`. |
| `foreground_update_handles_up_to_date_ask_declined_skipped_and_installed` | `crates/exactory-core/tests/update_core.rs` | Covers `up_to_date` (explicit JSON `null`), non-interactive `ask`, declined `ask`, `--yes` install, already-staged `skipped`, and explicit install under `off`. |
| `renders_update_row_notice_and_help_entry` | `crates/exactory-agent/src/ui.rs` | Session banner renders the `update` row, optional dim notice, and `/update` hint; `/help` lists `/update`. |
| `completes_update_slash_command_and_modes` | `crates/exactory-agent/src/repl.rs` | REPL tab completion expands `/update`, `check`, `mode`, `auto`, `ask`, and `off`. |
| `config_set_default_persists_update_mode_and_rejects_invalid_values` | `crates/exactory-cli/tests/auto_update_cli.rs` | `--update-mode` normalizes aliases, persists in `config.json`, and exits `2` on invalid flag or invalid `EXACTORY_UPDATE_MODE`. |
| `update_command_validates_flags_and_env_with_exit_code_2_and_empty_stdout` | `crates/exactory-cli/tests/auto_update_cli.rs` | Missing `EXACTORY_PLUGIN_ROOT` with `--plugin-bin`, traversal `--version`, and bogus `EXACTORY_UPDATE_MODE` exit `2` with empty stdout; `--background` exits `0` silently when ineligible. |
| `update_check_json_contract_reports_exact_keys_and_shadow_objects` | `crates/exactory-cli/tests/auto_update_cli.rs` | Verifies the exact `--json` response shape and `shadow_paths` item objects. |
| `doctor_reports_update_object_and_preserves_valid_json` | `crates/exactory-cli/tests/auto_update_cli.rs` | `exactory doctor` emits valid JSON containing `update.mode`, `update.executable_path`, and ordered `update.shadow_paths` with empty stderr. |
| `synchronous_plugin_hook_never_creates_update_lock_or_state` | `crates/exactory-cli/tests/auto_update_cli.rs` | Invoking `exactory plugin hook` creates neither `update.lock` nor `update-state.json`. |

## Coverage and known gaps

- `cargo-llvm-cov` line-percentage reporting was not run in this session.
- Interactive TTY confirmation via `dialoguer::Confirm` and live Unix `CommandExt::exec` re-execution of a newly downloaded `bin/exactory-native` archive were not executed inside a pseudo-terminal or against a live older release tag in this pass; the non-TTY branches and `install_release_version` atomic swap are covered in automated `wiremock` and CLI integration tests.
- End-to-end live binary replacement of `0.95.0-alpha.6` cannot run against GitHub Releases until the PR merges and tag `exactory--v0.95.0-alpha.6` finishes its `Release` workflow.
- Independent code and security audit ran via a fresh read-only review subagent in Antigravity rather than Astra 6 (`gpt-6-astra` at `xhigh`).
