# Automatic Update UX Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add automatic background self-updates (with `auto`, `ask`, and `off` settings), plugin manifest version synchronization, `exactory update`, interactive REPL `/update`, and `exactory doctor` shadow-binary diagnostics to `exactory-client`.

**Architecture:** `exactory-core` owns the canonical `UpdateMode` enum in `settings.rs`, atomic executable writes in `fs_atomic.rs`, and the self-contained `update.rs` module covering release discovery, allowlisted HTTPS redirect handling, strict `SHA256SUMS` verification, `tar.gz` extraction, exclusive OS locking, per-target persisted state, plugin manifest lookup, and `PATH` shadow detection. `exactory-agent` connects the interactive `chat` banner, background Tokio task (via oneshot channel polled before each prompt), inline confirmation prompt in `ask` mode, and `/update` slash command. `exactory-cli` captures canonical `current_exe()` once on startup, wires synchronous-hook-isolated plugin sync and detached `--background` standalone triggers in `run_cli`, exposes `exactory update` and `exactory config set-default --update-mode`, and adds a top-level `update` JSON object to `exactory doctor`.

**Tech Stack:** Rust (edition 2024, `#![forbid(unsafe_code)]`), `reqwest` (rustls, manual redirects), `sha2`, `hex`, `semver`, `flate2`, `tar`, `tokio`, `clap`, `dialoguer`, `console`, `rustyline`, `wiremock`, `tempfile`.

**Spec:** `docs/superpowers/specs/2026-12-09-auto-update-ux-design.md`

## Global Constraints

- Zero `unsafe` code (`#![forbid(unsafe_code)]`), zero `#[allow(` attributes anywhere under `crates/`, and zero `unwrap()`, `expect()`, `panic!()`, or `dbg!()` calls under workspace Clippy lints (`cargo clippy --workspace --all-targets --locked -- -D warnings`).
- Supported targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`.
- Production redirect allowlist: strictly `https://`, at most 5 `GET`/`HEAD` redirects, hosts limited to `api.github.com`, `github.com`, `objects.githubusercontent.com`, and `release-assets.githubusercontent.com`. Strip `Authorization`, `Proxy-Authorization`, and `Cookie` on every request and redirect.
- No environment variable may weaken the production URL or redirect allowlist; inject `UpdateEndpoints` directly in tests.
- Size caps: metadata JSON `2 MiB`, `SHA256SUMS` `256 KiB`, compressed `.tar.gz` archive `128 MiB`, extracted `exactory` binary `256 MiB`.
- Synchronous commands (`exactory plugin hook`, `exactory plugin generate`, `exactory math skill-dir`) MUST NOT make network calls, acquire `update.lock`, spawn background processes, or write `update-state.json`.
- `UpdateMode` canonical values: `auto` (default), `ask` (aliases `prompt`, `confirm`), `off` (aliases `disabled`, `none`, `manual`). Keep `CONFIG_SCHEMA_VERSION = 1`.
- Never write update notices or prompts to stdout on non-`update` commands, and run `exactory update --json` strictly non-interactively with exit codes `1` and `2` reporting errors to stderr with empty stdout.
- All saved files use plain American English; user-facing docs follow `simple-english`.

## Review Focus

1. `ETag` cross-track staleness when upgrading from `0.95.0-alpha.*` (`releases?per_page=30`) to `0.95.0` stable (`releases/latest`): pinned by a `wiremock` test verifying `If-None-Match` is omitted when `etag_url` differs from the requested URL and retained when equal.
2. Per-target `installed_targets` isolation when two standalone copies or a plugin native binary coexist: pinned by a unit/integration test proving installing version `X` for path A does not suppress downloads or trigger `active on next run` for path B, and that explicit downgrades overwrite `last_installed_version` for path A.
3. Redirect host rejection and credential header exclusion: pinned by `wiremock` tests verifying redirects outside `allowed_hosts` (or to `http://` when `require_https = true`) return `CoreError::RefusedRedirect`, and that URL query strings do not leak into persisted `last_error`.
4. Malicious or malformed `tar.gz` archives passing SHA-256 verification (path traversal `../exactory`, symlink at `exactory`, duplicate `exactory` entries, or oversized extracted binary): pinned by unit tests in `update.rs` rejecting each case before writing disk.
5. Synchronous plugin hooks remain completely offline and touch zero updater state files: pinned by a CLI integration test invoking `exactory plugin hook` with a fresh `XDG_STATE_HOME` and asserting neither `update.lock` nor `update-state.json` is created.

---

### Task 1: Workspace dependencies, executable atomic write, and `UpdateMode` setting

**Files:**
- Modify: `Cargo.toml`
- Modify: `crates/exactory-core/Cargo.toml`
- Modify: `crates/exactory-core/src/fs_atomic.rs:121-169`
- Modify: `crates/exactory-core/src/settings.rs:425-575`

**Interfaces:**
- Produces:
  - `exactory_core::fs_atomic::write_atomic_executable_bytes(path: &Path, bytes: &[u8]) -> CoreResult<()>`
  - `exactory_core::settings::UpdateMode { Auto, Ask, Off }` with `ALL`, `parse_label(&str) -> CoreResult<Self>`, `as_str(self) -> &'static str`, `describe(self) -> &'static str`, and `Default = Auto`
  - `AppConfig.update_mode: UpdateMode` (`#[serde(default)]`)

- [ ] **Step 1:** Add `semver`, `flate2`, and `tar` to `[workspace.dependencies]` in `Cargo.toml` and wire them in `crates/exactory-core/Cargo.toml`.
- [ ] **Step 2:** Write failing unit tests in `fs_atomic.rs` (`writes_atomic_executable_file_with_0755_mode`) and `settings.rs` (`parses_update_mode_labels_and_defaults_missing_config_field_to_auto`).
- [ ] **Step 3:** Run `cargo test -p exactory-core --lib fs_atomic settings` and confirm RED failure.
- [ ] **Step 4:** Extract `write_atomic_bytes_with_mode(path: &Path, bytes: &[u8], unix_mode: u32)` in `fs_atomic.rs`, expose `write_atomic_executable_bytes`, and add `UpdateMode` plus `AppConfig.update_mode` in `settings.rs`.
- [ ] **Step 5:** Re-run `cargo test -p exactory-core --lib fs_atomic settings` and confirm GREEN. Commit RED/GREEN checkpoint.

### Task 2: Core updater module (`crates/exactory-core/src/update.rs`)

**Files:**
- Create: `crates/exactory-core/src/update.rs`
- Modify: `crates/exactory-core/src/lib.rs:28-31`
- Test: inline `#[cfg(test)]` unit and `wiremock` integration tests inside `crates/exactory-core/src/update.rs`

**Interfaces:**
- Consumes: `crate::CLI_VERSION_STR`, `crate::config::resolve_state_dir`, `crate::error::{CoreError, CoreResult}`, `crate::fs_atomic::{compute_sha256_hex, ensure_private_dir, read_regular_file_capped, write_atomic_bytes, write_atomic_executable_bytes}`, `crate::http_guard::{build_no_redirect_client, is_redirect_status, truncate_error_body}`, `crate::settings::UpdateMode`
- Produces:
  - `pub const DEFAULT_CHECK_COOLDOWN_SECS: i64 = 3600;`
  - `pub const DEFAULT_ERROR_COOLDOWN_SECS: i64 = 900;`
  - `pub const MAX_RETRY_AFTER_SECS: i64 = 6 * 3600;`
  - `pub const PLUGIN_CHECKSUM_TIMEOUT_SECS: u64 = 15;`
  - `pub const PLUGIN_ARCHIVE_TIMEOUT_SECS: u64 = 60;`
  - `pub const FOREGROUND_LOCK_WAIT_MS: u64 = 10_000;`
  - `pub const FOREGROUND_LOCK_POLL_MS: u64 = 200;`
  - `pub enum ShadowPosition { Before, After }`
  - `pub struct ShadowBinary { pub path: String, pub position: ShadowPosition }`
  - `pub struct TargetVersionRecord { pub last_installed_version: Option<String>, pub last_seen_version: Option<String>, pub updated_unix: i64 }`
  - `pub struct UpdateState` with `load_update_state(&Path) -> UpdateState`, `save_update_state(&Path, &UpdateState) -> CoreResult<()>`, `is_plugin_target_in_cooldown(&self, plugin_root: &Path, version: &str, now_unix: i64) -> bool`, `record_plugin_target_failure(&mut self, plugin_root: &Path, version: &str, retry_after_unix: i64, now_unix: i64)`, `record_target_installed(&mut self, target_path: &Path, version: &str, now_unix: i64)`
  - `pub struct UpdateLockGuard` with `try_acquire_update_lock(&Path) -> CoreResult<Option<Self>>` and `acquire_update_lock_with_wait(&Path, Duration, Duration) -> CoreResult<Self>`
  - `pub struct UpdateEndpoints` with `production() -> Self` and `with_custom_bases(api_base_url, download_base_url, allowed_hosts, require_https) -> CoreResult<Self>`
  - `pub enum ReleaseSource { Track, ExactVersion(String) }`
  - `pub struct UpdateTargetPlan { pub target_path: PathBuf, pub source: ReleaseSource, pub is_plugin_managed_default: bool, pub skip_current_version_check: bool }`
  - `pub enum UpdateStatus { UpToDate, Available, Installed, Declined, Skipped }`
  - `pub struct UpdateReport { pub status: UpdateStatus, pub current_version: String, pub target_version: Option<String>, pub target_path: String, pub update_mode: UpdateMode, pub shadow_paths: Vec<ShadowBinary>, pub message: String }`
  - `pub struct BannerUpdateState { pub just_updated: bool, pub pending_restart_version: Option<String> }`
  - `pub struct UpdateRuntimeOptions<'a> { pub state_dir: &'a Path, pub current_version: &'a str, pub current_exe: &'a Path, pub plugin_root: Option<&'a Path>, pub path_env: Option<&'a OsStr>, pub effective_mode: UpdateMode, pub endpoints: &'a UpdateEndpoints, pub now_unix: i64 }`
  - `pub enum BackgroundOutcome { Installed { version: String, shadow_paths: Vec<ShadowBinary> }, Available { version: String }, UpToDate, Skipped }`
  - Functions: `resolve_current_unix() -> i64`, `resolve_current_target_triple() -> CoreResult<&'static str>`, `resolve_effective_update_mode(config_mode: UpdateMode, env_value: Option<&str>) -> (UpdateMode, Option<String>)`, `parse_strict_update_mode(config_mode: UpdateMode, env_value: Option<&str>) -> CoreResult<UpdateMode>`, `is_auto_update_eligible(is_debug: bool, exactory_bin: Option<&OsStr>, ci_env: Option<&str>, env_update_mode: Option<&str>, effective_mode: UpdateMode) -> bool`, `validate_release_version(raw: &str) -> CoreResult<semver::Version>`, `read_plugin_manifest_version(plugin_root: &Path) -> CoreResult<String>`, `resolve_update_plan(current_exe: &Path, plugin_root: Option<&Path>, plugin_bin: bool, explicit_version: Option<&str>) -> CoreResult<UpdateTargetPlan>`, `select_next_release_version(current: &semver::Version, releases: &[GitHubReleaseEntry]) -> Option<String>`, `parse_sha256sums_entry(contents: &str, archive_name: &str) -> CoreResult<String>`, `extract_verified_binary_from_targz(archive_bytes: &[u8], expected_sha256_hex: &str, version: &str, target_triple: &str, max_binary_bytes: u64) -> CoreResult<Vec<u8>>`, `scan_shadow_binaries(target_path: &Path, path_env: Option<&OsStr>, plugin_root: Option<&Path>) -> Vec<ShadowBinary>`, `format_shadow_notice(shadow_paths: &[ShadowBinary]) -> Option<String>`, `acknowledge_running_version(state_dir: &Path, current_exe: &Path, current_version: &str, now_unix: i64) -> BannerUpdateState`, `check_target_update(opts: &UpdateRuntimeOptions<'_>, plan: &UpdateTargetPlan) -> CoreResult<Option<String>>`, `install_release_version(opts: &UpdateRuntimeOptions<'_>, target_path: &Path, version: &str, checksum_timeout: Duration, archive_timeout: Duration) -> CoreResult<Vec<ShadowBinary>>`, `run_background_update(opts: &UpdateRuntimeOptions<'_>, is_eligible: bool, ignore_cooldown: bool) -> CoreResult<BackgroundOutcome>`.

- [ ] **Step 1:** Create initial `crates/exactory-core/src/update.rs` stub module wired in `lib.rs` with failing unit and `wiremock` tests covering:
  - version validation grammar and SemVer parsing
  - stable track (ignores prereleases and drafts) and prerelease track (advances across prereleases and onto higher stable)
  - `SHA256SUMS` strict parsing (CRLF, `*` binary prefix, `./` prefix, missing entry, duplicate entry, invalid hex/length)
  - `extract_verified_binary_from_targz` (flat `exactory`, nested `exactory-<v>-<target>/exactory`, wrong SHA-256 rejected before extraction, path traversal `../exactory` rejected, symlink entry rejected, duplicate matching entries rejected, oversized extracted binary rejected)
  - redirect allowlist (`http://` rejected when `require_https = true`, cross-host redirect rejected, same/allowlisted host redirect accepted, query string stripped from persisted `last_error`)
  - `ETag` conditional `304 Not Modified` retained for matching `etag_url` and omitted when `etag_url` switches tracks
  - `Retry-After` integer clamping to 6 hours
  - per-target `installed_targets` isolation, explicit downgrade update, cap pruning (16 installed targets, 32 failed targets)
  - `resolve_update_plan` (standalone default, `--plugin-bin` without/with `--version`, missing `EXACTORY_PLUGIN_ROOT`, running from `bin/exactory-native` without/with `--version`)
  - `is_auto_update_eligible` matrix (debug build, `EXACTORY_BIN`, truthy `CI` with and without `EXACTORY_UPDATE_MODE`, `Off` mode)
  - `scan_shadow_binaries` (`Before` vs `After`, deduplicating symlinks to the target binary, skipping `<plugin_root>/bin/exactory` wrapper)
  - `UpdateLockGuard` non-blocking contention and bounded wait timeout
  - end-to-end `wiremock` `run_background_update` in `Auto` (downloads, verifies, atomically swaps binary with `0755`, records state) and `Ask` (metadata-only check, leaves binary untouched, persists `latest_available_version`).
- [ ] **Step 2:** Run `cargo test -p exactory-core --lib update` and confirm compile/runtime RED.
- [ ] **Step 3:** Implement `crates/exactory-core/src/update.rs`.
- [ ] **Step 4:** Re-run `cargo test -p exactory-core --lib update` and confirm GREEN. Commit checkpoint.

### Task 3: Interactive agent banner, background startup task, and `/update` command

**Files:**
- Modify: `crates/exactory-agent/src/ui.rs:35-49,317-379,805-877`
- Modify: `crates/exactory-agent/src/repl.rs:47-170,216-398,501-535,1079-1115`

**Interfaces:**
- Consumes: `exactory_core::settings::UpdateMode`, `exactory_core::update::{...}`
- Produces:
  - Extended `BannerState` fields `pub update_mode: UpdateMode` and `pub update_notice: Option<&'a str>`
  - Extended `ReplLaunchOptions` fields `pub state_dir: Option<PathBuf>`, `pub current_exe: Option<PathBuf>`, `pub plugin_root: Option<PathBuf>`, `pub effective_update_mode: UpdateMode`

- [ ] **Step 1:** Write failing unit tests in `exactory-agent` verifying `render_startup_banner` renders the `update` row, optional post-update dim subtitle line, and `/update` hint; `render_help_text` documents `/update`; and `ReplHelper` completes `/update`, `/update check`, `/update mode`, and `/update mode auto|ask|off`.
- [ ] **Step 2:** Run `cargo test -p exactory-agent --lib` and confirm RED.
- [ ] **Step 3:** Update `ui.rs` and `repl.rs`: show the `update` row and notice, acknowledge the running version on startup, launch the background Tokio update check/install task for eligible standalone sessions via a `tokio::sync::oneshot::Receiver<BackgroundOutcome>`, drain `try_recv()` right before each `editor.readline(&prompt)` (printing installed notice in `Auto` or prompting `dialoguer::Confirm` once per declined version on a TTY in `Ask`), and implement `handle_update_slash` for `/update`, `/update check`, `/update mode [auto|ask|off]`, and `/update <version>`.
- [ ] **Step 4:** Re-run `cargo test -p exactory-agent --lib` and confirm GREEN. Commit checkpoint.

### Task 4: CLI command wiring, plugin auto-sync, detached background worker, and `doctor` JSON field

**Files:**
- Modify: `crates/exactory-cli/src/cli.rs:260-320,1689-1705`
- Modify: `crates/exactory-cli/src/main.rs:306-368`
- Modify: `crates/exactory-cli/src/dispatch.rs:118-167,250-290,376-392,538-631`
- Modify: `crates/exactory-cli/src/suite.rs:1-35,238-262` (plus `dispatch_update`)
- Create: `crates/exactory-cli/tests/auto_update_cli.rs`

**Interfaces:**
- Consumes: `exactory_core::update::*`, updated `ReplLaunchOptions`
- Produces:
  - `exactory update [--check] [--version <version>] [--plugin-bin] [--yes] [--json]` (plus hidden `--background`)
  - `exactory config set-default --update-mode <auto|ask|off>`
  - Top-level `update` JSON field in `exactory doctor`: `{"mode", "executable_path", "shadow_paths"}`
  - Automatic plugin manifest sync (re-execing on Unix via `std::os::unix::process::CommandExt::exec` with `EXACTORY_UPDATE_REEXECED=1`) and non-interactive standalone detached `--background` spawn inside `main.rs`

- [ ] **Step 1:** Create failing integration test file `crates/exactory-cli/tests/auto_update_cli.rs` asserting:
  - `exactory config set-default --update-mode ask` persists `"update_mode": "ask"` and `config show` outputs it; alias `prompt` normalizes to `ask`; invalid value exits `2`.
  - `exactory update --plugin-bin` without `EXACTORY_PLUGIN_ROOT` exits `2` with empty stdout (including with `--json`).
  - `exactory update --version ../bad` exits `2` with empty stdout.
  - `exactory update --check` with `EXACTORY_UPDATE_MODE=bogus` exits `2` with empty stdout.
  - `exactory update --background` exits `0` with empty stdout and stderr when ineligible (debug binary).
  - `exactory doctor` remains valid JSON and exposes `update.mode`, `update.executable_path`, and `update.shadow_paths` (detecting fake executable copies placed before and after on `PATH`).
  - `exactory plugin hook` creates neither `update.lock` nor `update-state.json` under a fresh `XDG_STATE_HOME`.
- [ ] **Step 2:** Run `cargo test -p exactory-cli --test auto_update_cli` and confirm RED.
- [ ] **Step 3:** Implement the CLI changes in `cli.rs`, `main.rs`, `dispatch.rs`, and `suite.rs`.
- [ ] **Step 4:** Re-run `cargo test -p exactory-cli --test auto_update_cli` and confirm GREEN. Commit checkpoint.

### Task 5: Docs, TDD evidence report, release metadata bump, full verification, and review

**Files:**
- Modify: `README.md`, `antigravity/README.md`, `codex/README.md`
- Create: `docs/testing/v095-auto-update-ux.tdd.md`
- Modify: `Cargo.toml`, `Cargo.lock`, `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`, `.antigravity-plugin/plugin.json`, `CHANGELOG.md`
- Create: `docs/releases/0.95.0-alpha.<N>.md` (next version after current `origin/main`)

- [ ] **Step 1:** Update `README.md`, `antigravity/README.md`, and `codex/README.md` in plain American English following `simple-english`.
- [ ] **Step 2:** Write `docs/testing/v095-auto-update-ux.tdd.md` recording actual RED and GREEN commands and excerpts.
- [ ] **Step 3:** Check `origin/main` version and apply matching release bump files.
- [ ] **Step 4:** Run full verification mirroring `.github/workflows/rust.yml`: `cargo fmt --all -- --check`, `grep -rn '#\[allow(' crates/`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `cargo build --release --locked --bin exactory`, plugin-generate and hook smoke tests, and `git diff --check`.
- [ ] **Step 5:** Dispatch a fresh read-only review subagent to inspect the full branch diff against the spec, Rust lint/safety rules, and security boundaries; fix any real findings cleanly and re-verify.
- [ ] **Step 6:** Commit, push `feat/auto-update-ux` (non-force), and open the pull request on `exactory/exactory-client` without merging.
