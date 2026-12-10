# Automatic Update UX Design (`exactory`)

Date: 2026-12-09
Status: Approved (owner authorized end-to-end execution on 2026-12-10)
Repository: `exactory/exactory-client`
Baseline: designed against `b6adc893` (`0.95.0-alpha.3`); branched from `origin/main` `de8b2219` (`0.95.0-alpha.4`)
Planned repository path: `docs/superpowers/specs/2026-12-09-auto-update-ux-design.md`
Size: Medium project (touches `exactory-core`, `exactory-agent`, `exactory-cli`, and documentation)

## Intent

Users of the standalone `exactory` CLI and its host plugin adapters (Claude Code, Codex, and Antigravity) stay current with published releases without manually running `scripts/install.sh` or tracking mismatches between a plugin manifest and the installed executable.

Automatic updates run by default so the binary advances on its own. Users who prefer interactive approval can switch the setting to `ask`, and users running pinned environments can switch it to `off` while keeping manual update commands available.

## User Decisions and Proposed Defaults

Decisions confirmed by the owner:

- Automatic self-update is enabled by default.
- Settings expose three update modes: `auto` (default), `ask` (confirm before replacing), and `off` (manual updates only). Both standalone runs and plugin-invoked commands follow this setting.
- Approach A is selected: standalone launches update in the background and take effect on the next launch, while non-hook plugin invocations synchronize to the plugin manifest version.
- Automated creation and pushing of `exactory--v*` Git tags remain out of scope as a separate task.

Defaults included in this document as agent calls (subject to owner correction on review):

- Release track follows the installed version (prerelease installations track newer prereleases and higher stable releases; stable installations track stable releases only).
- The canonical config field value for confirmation mode is `ask`, matching the existing `ApprovalMode` enum in `crates/exactory-core/src/settings.rs`, with CLI and environment input aliases `prompt` and `confirm`.
- Explicit manual commands (`exactory update` and REPL `/update`) and environment override `EXACTORY_UPDATE_MODE` control immediate and per-invocation behavior.
- Default cooldown intervals are 1 hour for release metadata checks and 15 minutes for transient errors and unavailable plugin target versions, respecting HTTP `Retry-After` up to 6 hours on HTTP `403` and `429`.
- Automatic checks (both standalone and plugin manifest synchronization) share one eligibility predicate that skips debug builds (`cfg!(debug_assertions)`), invocations with `EXACTORY_BIN` set, and environments where `CI` is set to a truthy value (`1`, `true`, `yes`) without an explicit `EXACTORY_UPDATE_MODE` override. Explicit foreground commands (`exactory update` and REPL `/update`) always run regardless of those guards.
- Per-executable `last_installed_version` and `last_seen_version` records are keyed by canonical destination path in `update-state.json` so updating one binary never hides updates for another copy at a different path.
- Plugin-managed explicit updates (`exactory update --plugin-bin` without `--version`, or `exactory update` and `/update` running directly from `<EXACTORY_PLUGIN_ROOT>/bin/exactory-native` without `--version`) target the version declared in `<EXACTORY_PLUGIN_ROOT>/.claude-plugin/plugin.json` so the next automatic plugin command stays aligned instead of reverting the binary.
- `exactory doctor` keeps stdout strictly JSON by adding a top-level `update` object (`mode`, `executable_path`, `shadow_paths`) rather than emitting plain text.

## Approaches Considered

### Approach A (Selected): Background standalone update plus plugin manifest synchronization

Standalone launches render immediately with zero blocking network I/O. In `auto` mode, eligible updates are downloaded, verified, and atomically renamed into place in the background so the next launch runs the new version. Non-hook commands invoked through a host plugin wrapper compare `CLI_VERSION_STR` with `<EXACTORY_PLUGIN_ROOT>/.claude-plugin/plugin.json` and, on mismatch in `auto` mode, download the declared version into `<EXACTORY_PLUGIN_ROOT>/bin/exactory-native` and re-execute it once on Unix. Explicit `exactory update` and REPL `/update` commands provide immediate updates on demand.

Trade-off: the first standalone launch after a release publishes stays on the already-started executable until restarted, in exchange for fast startup and immediate parity when a host plugin updates ahead of the global binary.

### Approach B (Rejected): Synchronous standalone update before every startup

Every standalone launch checks the network, downloads and replaces the binary when newer, and re-executes before handing control to the user. This removes the restart step on the first run after a release, at the cost of network latency on startup and stalls on slow or offline connections.

### Approach C (Rejected): Background standalone update without plugin synchronization

Only standalone launches perform background updates; plugin wrapper invocations always execute whichever binary resolves first. This reduces code surface, but leaves a version mismatch immediately after a plugin updates and allows standalone updates to move ahead of a pinned plugin.

## Goals

1. Keep the active standalone `exactory` binary updated in the background when `update_mode` is `auto`, displaying a single status line once an update is installed for the next launch.
2. Prompt interactively before replacing the binary when `update_mode` is `ask`, and print a single-line notice to stderr when stdin or the terminal is non-interactive.
3. Skip automatic network checks and replacements when `update_mode` is `off`, while executing explicit `exactory update` and `/update` requests directly.
4. Synchronize non-hook plugin invocations (where `EXACTORY_PLUGIN_ROOT` is set by `bin/exactory`) to the plugin manifest version under `<EXACTORY_PLUGIN_ROOT>/bin/exactory-native` without modifying the standalone binary at `~/.local/bin/exactory`.
5. Reuse the existing GitHub Release archive contract (`exactory-<version>-<target>.tar.gz` and `SHA256SUMS` under tag `exactory--v<version>`) and existing shell wrappers (`bin/exactory` and `bin/_resolve_exactory.sh`).
6. Report other `exactory` executables discovered on `PATH` when their canonical path differs from the updated executable, indicating whether an older copy sits earlier on `PATH`.

## Functional Behavior

### 1. Settings Vocabulary and Precedence

Add `UpdateMode` to `crates/exactory-core/src/settings.rs`, serialized with `#[serde(rename_all = "kebab-case")]`:

| Variant | Canonical value | Accepted input aliases | Automatic behavior |
|---|---|---|---|
| `Auto` (default) | `auto` | `auto` | Check after cooldown, verify, and atomically replace without prompting |
| `Ask` | `ask` | `ask`, `prompt`, `confirm` | Check metadata after cooldown; prompt before replacing when interactive, or emit a one-line stderr notice when non-interactive |
| `Off` | `off` | `off`, `disabled`, `none`, `manual` | Perform no automatic checks or replacements |

Add `#[serde(default)] pub update_mode: UpdateMode` to `AppConfig` while keeping `CONFIG_SCHEMA_VERSION = 1`. Existing `config.json` files lacking `update_mode` deserialize as `UpdateMode::Auto`.

Add `--update-mode <auto|ask|off>` to `exactory config set-default`. `exactory config show` serializes the active field automatically.

Support one environment override, `EXACTORY_UPDATE_MODE`, parsed through `UpdateMode::parse_label`. Effective mode precedence for automatic paths is:

1. `EXACTORY_UPDATE_MODE` (when set and non-empty). If the value is invalid during an automatic path, log a single warning to stderr and use `config.json`.
2. `config.json` `update_mode`.
3. Default `UpdateMode::Auto`.

When the user invokes `exactory update` or `exactory config set-default --update-mode`, an invalid `EXACTORY_UPDATE_MODE` or flag value returns usage exit code `2`.

### 2. Release Discovery and Version Track

Use the repository `exactory/exactory-client` and tag prefix `exactory--v`. Supported platform target triples match `.github/workflows/release.yml`:

- `aarch64-apple-darwin`
- `x86_64-apple-darwin`
- `x86_64-unknown-linux-gnu`
- `aarch64-unknown-linux-gnu`

External endpoint facts verified against GitHub REST API documentation (`https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api` and `https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api`) and live release redirect inspection on 2026-12-09:

- Unauthenticated GitHub REST API requests share a primary limit of 60 requests per hour per IP address.
- Conditional `GET` requests carrying `If-None-Match` with the prior response `ETag` that return `304 Not Modified` do not count against the primary rate limit.
- Release download URLs under `https://github.com/exactory/exactory-client/releases/download/exactory--v<version>/...` respond with `302` redirects to `https://release-assets.githubusercontent.com/...` (and historically `https://objects.githubusercontent.com/...`).

Discovery rules, comparing versions with standard SemVer precedence (including prerelease tags):

- Known target version (`exactory update --version <version>` or plugin manifest sync): skip the GitHub REST API metadata call and fetch `SHA256SUMS` and `exactory-<version>-<target>.tar.gz` directly from the tag download URL.
- Stable track (running `CLI_VERSION_STR` has empty SemVer prerelease): send conditional `GET` to `https://api.github.com/repos/exactory/exactory-client/releases/latest`. Select the tag if it matches `exactory--v<version>`, is neither draft nor prerelease, parses as SemVer, and is strictly greater than `CLI_VERSION_STR`.
- Prerelease track (running `CLI_VERSION_STR` has a non-empty SemVer prerelease): send conditional `GET` to `https://api.github.com/repos/exactory/exactory-client/releases?per_page=30`. Consider entries with `draft == false` and tag matching `exactory--v<version>` whose parsed SemVer version is strictly greater than `CLI_VERSION_STR`, and select the highest version (which upgrades across prereleases and onto the matching or higher stable release once published).
- On `304 Not Modified`, retain the cached `latest_available_version` only when `etag_url` matches the requested endpoint, refresh `last_checked_unix`, and re-compare the retained version against `CLI_VERSION_STR`.
- Send a `User-Agent` header naming `exactory/<CLI_VERSION_STR>` and `Accept: application/vnd.github+json` on REST API requests.

### 3. Target Executable Resolution

Capture and canonicalize `std::env::current_exe()` once during startup before spawning any updater task so the process holds a stable destination path throughout execution.

Define `plugin_native_path` (when `EXACTORY_PLUGIN_ROOT` is set and non-empty) as `<canonical_EXACTORY_PLUGIN_ROOT>/bin/exactory-native`.

Target and default-version selection rules:

- `exactory update --plugin-bin`: sets `target_path` to `plugin_native_path` (returns exit code `2` when `EXACTORY_PLUGIN_ROOT` is unset or empty). Without `--version`, targets the exact version declared in `<EXACTORY_PLUGIN_ROOT>/.claude-plugin/plugin.json` (matching `scripts/install.sh --plugin-bin`). With `--version <version>`, installs the requested version. When `target_path` does not match `current_exe()` (for example, `exactory-native` is absent or stale while the wrapper fell back to `~/.local/bin/exactory`), installs directly without skipping based on `CLI_VERSION_STR`.
- Automatic plugin manifest synchronization: sets `target_path` to `plugin_native_path` and targets the exact `version` declared in `<EXACTORY_PLUGIN_ROOT>/.claude-plugin/plugin.json`.
- Explicit `exactory update` (without `--plugin-bin`) and REPL `/update`: sets `target_path` to the canonical path resolved from `std::env::current_exe()`. If `target_path` equals `plugin_native_path` and `--version` is omitted, targets the `version` declared in `<EXACTORY_PLUGIN_ROOT>/.claude-plugin/plugin.json` and notes that plugin-managed binaries follow the plugin manifest (pass `--version <version>` to install a different version). Otherwise, without `--version`, targets the latest strictly newer release on the running version's SemVer track.
- Standalone automatic update: sets `target_path` to the canonical path resolved from `std::env::current_exe()` and targets the latest strictly newer release on the running version's SemVer track.

### 4. Standalone Execution Flows

Define one shared predicate `is_auto_update_eligible` for both Section 4 (standalone automatic checks) and Section 5 (automatic plugin manifest synchronization). It returns `true` when all four conditions hold:

1. Release build (`!cfg!(debug_assertions)`).
2. `EXACTORY_BIN` is unset or empty.
3. Effective `UpdateMode` is `Auto` or `Ask`.
4. Either `CI` is unset/falsy (anything other than ASCII case-insensitive `1`, `true`, `yes`) or `EXACTORY_UPDATE_MODE` is explicitly set.

Standalone automatic checks run when `is_auto_update_eligible` is `true` and `EXACTORY_PLUGIN_ROOT` is unset or empty. In the steps below, `target_record` refers to `update-state.json`'s `installed_targets` entry keyed by canonical `current_exe()`.

Interactive `exactory` (`chat`, the default when called without a subcommand):

1. Render the session banner immediately from local state with no network wait. Show the active `update` setting row in the session card. If `target_record.last_seen_version` differs from `CLI_VERSION_STR` and `target_record.last_installed_version == Some(CLI_VERSION_STR)`, print one dim line under the subtitle confirming the newly active version (`updated to v<CLI_VERSION_STR>`), then save `target_record.last_seen_version = Some(CLI_VERSION_STR)`.
2. If eligible and the metadata cooldown has elapsed, spawn one background Tokio task sharing the file lock from Section 7:
   - Under `Auto`: check metadata, download and verify when a newer version exists, replace the target binary atomically, update `update-state.json`, and publish a single-line notice (`update: installed v<new> (active on next run)`, appended with a short shadow notice when applicable) into a channel polled right before rendering the next prompt.
   - Under `Ask`: check metadata only. When a newer version exists, publish the candidate version into the prompt channel. Before the next prompt (when stdin and stdout are TTYs) and at most once per version per session, ask `Update exactory from v<old> to v<new>? [y/N]`. Confirming downloads, verifies, installs atomically, and prints `update: installed v<new> (active on next run)`. Declining keeps the current binary and records the version as declined in memory for the remainder of the session.
3. If `target_record.last_installed_version` is strictly newer than `CLI_VERSION_STR` (installed concurrently by another process for this same canonical path), print the dim `active on next run` hint instead of downloading again.
4. Record background network, rate-limit, and filesystem errors inside `update-state.json` with `tracing::debug!` diagnostics rather than interrupting interactive output.

Non-interactive standalone subcommands (async commands other than `chat` and `update`; Clap-handled `--help` and `--version` exit beforehand):

1. Read `update-state.json` synchronously without blocking on network calls. Never write update notices to stdout.
2. When eligible and `UpdateMode` is `Auto` with an expired cooldown (and `target_record.last_installed_version` is not already newer than `CLI_VERSION_STR`), spawn a detached child running `<current_exe> update --background` with stdin, stdout, and stderr redirected to null.
3. When eligible and `UpdateMode` is `Ask`, if `update-state.json` holds a cached `latest_available_version` strictly greater than `CLI_VERSION_STR`, print `exactory update available: v<old> -> v<new> (run "exactory update")` to stderr. If the cooldown has elapsed, spawn `<current_exe> update --background` (which checks metadata only in `Ask` mode) so subsequent runs observe fresh metadata without adding latency to the current command.

### 5. Plugin Manifest Synchronization Flow

When `is_auto_update_eligible` is `true`, `EXACTORY_PLUGIN_ROOT` is set and non-empty, internal recursion guard `EXACTORY_UPDATE_REEXECED` is unset, and the command is an async command other than `update`:

1. Read `version` from `<EXACTORY_PLUGIN_ROOT>/.claude-plugin/plugin.json` using the bounded regular-file reader and validate it against the release version charset and SemVer syntax.
2. If `manifest_version == CLI_VERSION_STR`, continue normal dispatch with zero network calls.
3. If `manifest_version != CLI_VERSION_STR`:
   - `Off`: continue running the current binary.
   - `Ask`: when both stdin and stderr are TTYs, prompt `Plugin expects exactory v<manifest> (running v<current>). Install to plugin bin? [Y/n]`. On approval, install `<manifest>` into `<EXACTORY_PLUGIN_ROOT>/bin/exactory-native` and re-execute that file on Unix with the original arguments and `EXACTORY_UPDATE_REEXECED=1`. When non-interactive or declined, write `exactory plugin expects v<manifest>, running v<current> (run "exactory update --plugin-bin --version <manifest>")` to stderr and continue running the current binary.
   - `Auto`: if `failed_targets` in `update-state.json` holds no active cooldown for `(<canonical_plugin_root>, <manifest>)`, acquire the exclusive update lock, download and verify `<manifest>` with bounded HTTP timeouts (15 seconds for `SHA256SUMS`, 60 seconds for the archive), install atomically to `<EXACTORY_PLUGIN_ROOT>/bin/exactory-native`, and re-execute that file on Unix with the original arguments and `EXACTORY_UPDATE_REEXECED=1`. On lock contention, HTTP error (including `404` when a tag is unpublished), timeout, or permission failure, record the 15-minute failure cooldown (for non-contention errors), print a one-line notice on stderr, and continue running the current binary.

`bin/exactory` and `bin/_resolve_exactory.sh` require no modification because `bin/exactory` already exports `EXACTORY_PLUGIN_ROOT` and `bin/_resolve_exactory.sh` already prefers `<plugin_root>/bin/exactory-native` ahead of `target/release/exactory`, `~/.local/bin/exactory`, and `PATH`.

### 6. Explicit Commands and Diagnostics

CLI command `exactory update` (explicit foreground invocations bypass `is_auto_update_eligible` and ignore metadata cooldown):

- `exactory update` (no flags): resolves target path and version per Section 3. In `Ask` mode on an interactive terminal (without `--yes` and without `--json`), prompts `Update exactory from v<old> to v<new>? [Y/n]`. In `Ask` mode without a TTY (or with `--json`) and without `--yes`, reports `available` and instructs re-running with `--yes`, exiting `0` without writing the binary. In `Auto` or `Off` mode, installs immediately.
- `--check`: queries eligibility without acquiring `update.lock` or modifying the executable.
- `--version <version>`: validates `<version>` and installs that exact published release (allowing upgrades, downgrades, or reinstalls of the named version).
- `--plugin-bin`: selects `plugin_native_path` (`<canonical_EXACTORY_PLUGIN_ROOT>/bin/exactory-native`) as the target path, defaulting to the plugin manifest version when `--version` is omitted.
- `--yes`: confirms replacement without prompting in `Ask` mode.
- `--json`: runs strictly non-interactively (no stdin read and no prompt on stderr) and prints one JSON object on stdout for exit code `0` outcomes with fixed keys:
  - `status`: one of `"up_to_date"`, `"available"`, `"installed"`, `"declined"`, or `"skipped"`. In foreground invocations, `"skipped"` means `--version` was omitted, `target_path` equals `current_exe()`, and another process already installed the resolved target version at `target_path` (awaiting restart).
  - `current_version`: string (`CLI_VERSION_STR`).
  - `target_version`: string or explicit JSON `null` (always serialized, never omitted; `null` only when `status` is `"up_to_date"`).
  - `target_path`: string (resolved destination path).
  - `update_mode`: `"auto"`, `"ask"`, or `"off"`.
  - `shadow_paths`: JSON array (empty when none) of `{"path": "<string>", "position": "before" | "after"}` objects.
  - `message`: concise human-readable summary string.
- `--background` (Clap `hide = true`): non-interactive detached worker that evaluates `is_auto_update_eligible` and cooldown under a single non-blocking exclusive `try_lock`, downloads and replaces in `Auto` mode, refreshes metadata only in `Ask` mode, exits `0` immediately when locked or ineligible, and writes no terminal output.

Lock contention on foreground installs (`exactory update` without `--check`/`--background`, and REPL `/update` without `check`/`mode`): poll `try_lock` every 200 ms for up to 10 seconds so a brief concurrent background install completes transparently. After acquiring the lock, re-read `update-state.json`; if `--version` was omitted, `target_path` equals `current_exe()`, and `installed_targets[target_path].last_installed_version` already equals the resolved target version, return exit code `0` with `status: "skipped"` (active on next run). If the lock remains held after 10 seconds, return exit code `1` via `report_core_error` telling the user another update is in progress.

Exit codes for `exactory update`: `0` on `up_to_date`, `available`, `installed`, `declined`, or `skipped`; `1` on network, verification, lock-timeout, or write error; `2` on invalid usage, invalid version syntax, missing `EXACTORY_PLUGIN_ROOT` with `--plugin-bin`, or unsupported OS/architecture. Exit codes `1` and `2` write diagnostic text to stderr through the existing `report_core_error` path with empty stdout (including when `--json` is supplied), matching the rest of `exactory-cli`.

Interactive REPL slash command `/update`:

- `/update`: runs the same check-and-install flow as `exactory update` (prompting inline when `update_mode` is `ask`), printing a `active on next run` confirmation after install.
- `/update check`: reports current version, active mode, and latest eligible release.
- `/update mode`: prints the current `update_mode` and valid choices (`auto`, `ask`, `off`).
- `/update mode <auto|ask|off>`: validates and persists `update_mode` to `config.json` and refreshes live REPL state.
- `/update <version>`: installs the specified version (prompting inline when `update_mode` is `ask`).
- Register `/update` in `SLASH_COMMANDS`, REPL tab completion (`check`, `mode`, `auto`, `ask`, `off`), and the session banner command hint line.

Shadowed executable reporting:

- Inspect directories listed in `PATH` in order, resolving each readable executable `exactory` file (excluding the host plugin wrapper shell script `bin/exactory` via its canonical match) to a canonical path.
- Collect distinct canonical paths that differ from the target binary path into `ShadowBinary { path, position }` (`"before"` or `"after"` relative to the target binary's position in `PATH`; `"after"` when the target binary itself is not located via `PATH`).
- In human-readable output after installing or on `exactory update --check`, render a single-line notice whenever a second copy exists, prioritizing entries marked `"before"` because they execute ahead of the updated target, and listing trailing copies (such as `~/.cargo/bin/exactory` alongside `~/.local/bin/exactory`) with their paths.
- In `exactory doctor` (whose stdout contract is strictly JSON), add a top-level `update` object `{"mode": "<auto|ask|off>", "executable_path": "<canonical current_exe>", "shadow_paths": [{"path": "<string>", "position": "before" | "after"}]}` with no extra stderr output.

### 7. Concurrency Lock and Local State

Store updater state under `resolve_state_dir` (`$XDG_STATE_HOME/exactory` or `~/.local/state/exactory`, created with mode `0700` via `ensure_private_dir`):

- `update.lock`: acquired with an exclusive OS file lock (non-blocking `try_lock` for background and plugin-sync callers; 200 ms retry loop up to 10 seconds for explicit foreground installs) so concurrent CLI processes serialize to at most one active update worker.
- `update-state.json`: written atomically through `write_atomic_bytes`, bounded on read via `read_regular_file_capped`. Fields:
  - `schema_version`: integer (`1`).
  - `last_checked_unix`: optional integer UTC epoch seconds.
  - `next_allowed_check_unix`: optional integer UTC epoch seconds (populated from cooldown or `Retry-After`).
  - `etag`: optional string.
  - `etag_url`: optional string (cleared or ignored when the endpoint URL changes).
  - `latest_available_version`: optional string.
  - `installed_targets`: map keyed by canonical executable path to `{ last_installed_version: Option<String>, last_seen_version: Option<String>, updated_unix: i64 }`, updated on every successful install (including explicit `--version` downgrades and reinstalls) so each installed copy tracks its own staged and acknowledged state independently, capped at 16 entries on write (evicting oldest `updated_unix` first).
  - `last_error`: optional short diagnostic string (redacted and length-capped).
  - `failed_targets`: map keyed by `"<canonical_plugin_root>::<version>"` to `retry_after_unix`, pruned on write to active entries capped at 32 items (evicting oldest timestamps first).

Corrupt or unreadable `update-state.json` files are treated as empty default state on read and overwritten cleanly on the next atomic write.

### 8. Security and Integrity Boundaries

- Redirect allowlist: reuse `build_no_redirect_client` and follow at most 5 `GET` or `HEAD` redirects strictly over `https://` across the fixed host set `api.github.com`, `github.com`, `objects.githubusercontent.com`, and `release-assets.githubusercontent.com`. The updater `MUST NOT` follow non-HTTPS redirects or redirects to hosts outside this set in production builds.
- Credential isolation: the updater `MUST NOT` attach `Authorization`, `Proxy-Authorization`, `Cookie`, or any Exactory API token or vault secret on update metadata, checksum, or archive requests, including redirects.
- Test injection boundary: define an internal `UpdateEndpoints` collaborator injected into core updater functions for mock-HTTP tests rather than exposing an environment variable that relaxes the production URL or redirect allowlist.
- Digest verification: validate `version` against the strict ASCII alphanumeric, dot, and hyphen grammar of `scripts/install.sh` (rejecting empty values, leading punctuation, and `..`). Fetch `SHA256SUMS` first (capped at `256 KiB`), parse strictly to require exactly one entry matching `exactory-<version>-<target>.tar.gz` with a 64-character ASCII hex digest. Stream-download the archive (capped at `128 MiB`) while hashing with `Sha256`. The updater `MUST NOT` decompress, extract, or replace the destination binary unless the computed SHA-256 digest matches the single expected entry.
- Metadata and archive caps: cap release API JSON responses at `2 MiB` and the extracted `exactory` executable at `256 MiB`.
- Safe archive extraction: decompress and inspect entries with `flate2` and `tar`. Accept only a single regular file entry whose normalized path is `exactory` or `exactory-<version>-<target>/exactory`. Reject archives with zero or multiple matching entries, symlink or hard-link entries at the matching path, or path-traversal components (`..`, root prefix).
- Atomic inode replacement: refuse symlink components at the destination parent directory via `fs_atomic` helpers. Write the verified binary to a freshly created unique temporary file inside the same destination directory with mode `0755` on Unix, flush and sync the file to disk, and call `fs::rename` over the canonical destination path so running processes (including Apple Silicon macOS Mach-O mappings and Linux executables) are replaced via a new inode without in-place truncation. Remove the staged temporary file on any failure path.
- Synchronous hook isolation: `exactory plugin hook`, `exactory plugin generate`, and `exactory math skill-dir` `MUST NOT` issue network requests, acquire `update.lock`, spawn background updater processes, or write `update-state.json`.
- Research state preservation: updating `MUST NOT` alter, migrate, or resume workspace research stores, paused sessions, study budgets, credentials, or secrets.

### 9. Crate Layout and Dependencies

- `crates/exactory-core/src/settings.rs`: add `UpdateMode` enum and `AppConfig.update_mode`.
- `crates/exactory-core/src/update.rs`: release endpoint trait/config, SemVer track selection, strict `SHA256SUMS` parser, allowlisted HTTPS redirect helper, verified `tar.gz` extraction, atomic executable installer, lock/state persistence, plugin manifest reader, and `PATH` shadow scanner. Export `pub mod update;` from `crates/exactory-core/src/lib.rs`.
- `crates/exactory-agent/src/ui.rs` and `crates/exactory-agent/src/repl.rs`: render `update` row and one-time post-update notice in the session banner, run the startup background Tokio task for `chat`, poll completion/prompt state before each prompt, and implement `/update` with tab completion.
- `crates/exactory-cli/src/cli.rs`, `crates/exactory-cli/src/main.rs`, `crates/exactory-cli/src/dispatch.rs`, `crates/exactory-cli/src/suite.rs`: add `Command::Update`, `--update-mode` on `ConfigCommand::SetDefault`, startup `current_exe()` capture, plugin-mismatch sync hook in the async path, detached `--background` trigger for non-interactive commands, and the top-level `update` JSON field in `exactory doctor`.
- Workspace dependencies (`Cargo.toml`): add `semver`, `flate2`, and `tar`. Use `std::fs::File::try_lock` if supported by the repository toolchain (Rust `1.100.1` is installed locally; confirm GitHub Actions stable toolchain matches, as `File::try_lock` stabilized in Rust `1.89`).
- Documentation: document `exactory update`, `/update`, `update_mode` (`auto`, `ask`, `off`), `EXACTORY_UPDATE_MODE`, and plugin auto-sync in `README.md`, `antigravity/README.md`, and `codex/README.md`.

## Out of Scope

- Automated creation or pushing of `exactory--v*` tags and GitHub Releases on merge to `main`.
- Modifying host plugin manager caches or pulling updated plugin skills and hook definitions automatically.
- Windows in-place executable replacement (`.github/workflows/release.yml` ships macOS and Linux archives only).
- Automatically overwriting secondary duplicate `exactory` copies discovered on `PATH` or invoking external package managers such as Homebrew or Cargo.
- Cryptographic release signatures or GitHub artifact attestations beyond `SHA256SUMS`.

## Assumptions

- `exactory/exactory-client` continues publishing per-target `exactory-<version>-<target>.tar.gz` archives and a matching `SHA256SUMS` file under tag `exactory--v<version>`.
- A version becomes installable by auto-update once its GitHub Release assets are published.

## What Is Left to the Builder

- Exact terminal layout, phrasing, and ANSI styling of banner rows, single-line update notices, confirmation prompts, and `/update` status messages.
- Internal helper naming and unit-test fixture construction inside `crates/exactory-core/src/update.rs`.
- Release version bump updates (workspace `Cargo.toml`, the three plugin manifests, `CHANGELOG.md`, and the release note file) required when opening the pull request in `exactory/exactory-client`.
