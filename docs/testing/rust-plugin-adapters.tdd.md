# TDD Evidence Report: Shared Rust Plugin Adapters

## Source Plan

User journeys and contract tests were derived directly from the existing host adapter contracts prior to commit `e2288a1b` (Claude Code, Codex, and Antigravity), the existing `crates/exactory-core/src/gates.rs` and `crates/exactory-core/src/math_search.rs` modules, and the user request to share a single compiled Rust binary across all three plugin hosts with no Python or Node.js runtime dependency.

## User Journeys

1. As a Claude Code, Codex, or Antigravity user, lifecycle hooks invoke the single native `exactory` binary synchronously without Python or Node.js startup overhead, enforcing study, draft, and math-solver guards using each host's wire format.
2. As a plugin user running existing `SKILL.md` commands, POSIX wrapper scripts and symlinks under `bin/` resolve the compiled `exactory` executable cleanly across `EXACTORY_BIN`, `bin/exactory-native`, `target/release/exactory`, `~/.local/bin/exactory`, and absolute `PATH` entries, rejecting symlink recursion loops and relative `PATH` directories.
3. As a maintainer, `exactory plugin generate --root .` and `--check` regenerate and verify all three host hook manifests and all 17 Codex skill wrappers in pure Rust, enforcing version alignment with `Cargo.toml`.
4. As a user installing prebuilt binaries, `scripts/install.sh` downloads the matching GitHub Release tarball over HTTPS (TLS 1.2+) and verifies its SHA-256 digest against `SHA256SUMS` before atomic installation.

## RED and GREEN Summary

- **Base commit**: `e2288a1b` (`chore: retire legacy host plugin adapters and Python CI (#177)`).
- **RED checkpoint commit**: `b922202b` (`test: add failing plugin hook, generator, and multi-call CLI tests`).
  - Command: `cargo test --workspace --locked --test plugin_hooks`
  - Observed RED output: `error[E0432]: unresolved imports exactory_core::gates::evaluate_decision_log_gate, evaluate_experiment_exec_gate, evaluate_paper_authorship_hook, evaluate_references_edit_hook` and `unresolved import exactory_core::plugin`.
- **GREEN and security-hardening verification**:
  - `cargo fmt --all -- --check`: passed.
  - `grep -rn '#\[allow(' crates/`: 0 matches.
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: passed (0 warnings).
  - `cargo test --workspace --locked`: passed (60 passed, 0 failed, 0 ignored: `exactory-agent` 3, `exactory-cli` 15, `exactory-core` 42).
  - `cargo build --release --locked --bin exactory`: passed (`54.27s` incremental rebuild).
  - `./target/release/exactory plugin generate --root . && ./target/release/exactory plugin generate --root . --check`: passed (`ok: 20 generated plugin files are up to date`, verified mode `0644`).
  - `sh -n` and `dash -n` on `bin/_resolve_exactory.sh`, `bin/exactory`, `bin/exactory-hook`, `scripts/install.sh`: passed.
  - `ruby -ryaml` `YAML.safe_load` on `.github/workflows/rust.yml` and `.github/workflows/release.yml`: passed (`yaml_ok=true`).
  - `agy plugin validate .`: passed with the 6 pre-existing warnings (`hooks/hooks.json` unused by Antigravity and 5 shared skills over the 24,000-byte inline cap).
  - End-to-end hook smoke checks (`EXACTORY_BIN="$PWD/target/release/exactory"`): verified `allow` and `deny` decisions for `antigravity`, `codex`, and `claude`, `SessionStart` output for all three hosts, inherited `EXACTORY_INVOKED_AS` clearing on `bin/exactory-hook`, `./bin/exactory-check --version`, `./bin/exactory-research --verbose --workspace /tmp review-series --help`, and `./bin/exactory-math skill-dir`.
  - Independent read-only security review caught 30 hardening gaps (plus 1 timing-related finding before file generation ran). All 30 were resolved in code and verified with regression tests, including `strip_leading_path_export`, component-wise symlink resolution before `..`, managed-tree glob/brace/tilde/`sed`/directory-target/local-binary checks, `PREFIX_VALUE_FLAGS` (`-i` removed), subshell/comment tokenization, nested-shell bounds, strict ancestor registry validation and controller identity checks, compound decision-log checking, bounded stdin reads with fail-closed translation, idempotent `delivery_id` keys and inactive-objective read-only fast-path on `hook-stop`, advisory queue race handling and `O_NOFOLLOW`, canonical symlink self-wrapper rejection and absolute-only `PATH` scanning, unreadable-helper guard before POSIX `.`, unified strict version validation, and immutable release asset checks.

## Test Specification

| # | Guarantee | Test Target | Type | Result |
|---|---|---|---|---|
| 1 | Heredoc quote/comment/wrapper bypasses and quoted `.exactory` writes are denied inside studies while neutral outside | `crates/exactory-core/tests/plugin_hooks.rs:blocks_heredoc_stripping_bypasses_and_quoted_exactory_writes` | integration | PASS |
| 2 | Symlinks targeting `.exactory/study.json` and protected native attack files are denied | `crates/exactory-core/tests/plugin_hooks.rs:blocks_symlink_writes_targeting_protected_paths` | integration | PASS |
| 3 | Non-adjacent flags and first-flag precedence work for decision-log enforcement | `crates/exactory-core/tests/plugin_hooks.rs:enforces_decision_log_with_non_adjacent_flags_and_first_flag_precedence` | integration | PASS |
| 4 | Autopilot resume-from-pause writes counter `1`, reaches `max_advances` cleanly, and honors zero cap | `crates/exactory-core/tests/plugin_hooks.rs:fixes_autopilot_resume_from_pause_off_by_one_and_zero_cap` | integration | PASS |
| 5 | BibTeX shows 4 findings verbatim, truncates >4 to 3 plus remainder, tolerates invalid UTF-8 lossily, and writes/preserves pretty `0400` authorship JSON | `crates/exactory-core/tests/plugin_hooks.rs:formats_bibtex_advisories_and_preserves_pretty_authorship` | integration | PASS |
| 6 | Codex `apply_patch` parsing respects `Update` hunk context indentation and blocks combining `unit.json` with `draft.md` | `crates/exactory-core/tests/plugin_hooks.rs:parses_codex_apply_patch_and_blocks_combined_unit_and_draft_edit` | integration | PASS |
| 7 | Antigravity PreToolUse allow/fail-closed deny, queued PostToolUse advisories, PreInvocation flush, Stop bypass/continue, and SessionStart payloads match contract | `crates/exactory-core/tests/plugin_hooks.rs:translates_antigravity_pre_post_preinvocation_and_stop_contracts` | integration | PASS |
| 8 | Attack activity logging skips non-harness calls prior to harness activity, `--check`, and failed tool calls; `resume-attack` and `continue-attack` execute in-process | `crates/exactory-core/tests/plugin_hooks.rs:records_attack_activity_and_runs_in_process_math_resume_and_stop` | integration | PASS |
| 9 | Pure-Rust generator builds host hook manifests and Codex skill wrappers free of `python3` and rejects drift, stray skills, and version mismatches | `crates/exactory-core/tests/plugin_hooks.rs:generates_and_checks_all_host_manifests_and_codex_skills` | integration | PASS |
| 10 | Security review regressions stay blocked (malicious `export PATH`, globs/braces/`sed w`/dir targets/relative `./exactory`, `timeout`/`env -i`/`(tee)`/`sh -ce`/`rm .exactory`, comment apostrophes, compound decision-log commands, zsh glob qualifier parens, symlink `..` traversal, duplicate `delivery_id`, non-string `CommandLine`, Claude SessionStart path) | `crates/exactory-core/tests/plugin_hooks.rs:blocks_security_review_shell_path_symlink_and_comment_bypasses` | integration | PASS |
| 11 | Binary dispatches `plugin hook` for hosts with expected wire JSON | `crates/exactory-cli/tests/plugin_cli.rs:dispatches_plugin_hook_for_claude_codex_and_antigravity` | CLI integration | PASS |
| 12 | `EXACTORY_INVOKED_AS` rewrites legacy aliases including relocated `exactory-research` commands and `exactory-math skill-dir` | `crates/exactory-cli/tests/plugin_cli.rs:supports_multicall_env_alias_and_relocated_research_commands` | CLI integration | PASS |
| 13 | Trailing `--workspace`, `--summary`, `--assignment`, and `--terms` flags parse cleanly | `crates/exactory-cli/tests/plugin_cli.rs:accepts_trailing_workspace_and_legacy_flag_aliases` | CLI integration | PASS |
| 14 | Invalid UTF-8 stdin fails closed per host contract, inherited `EXACTORY_INVOKED_AS` does not hijack `exactory plugin ...`, leading global flags survive relocation, and `math skill-dir` runs synchronously without `EXACTORY_API_URL` | `crates/exactory-cli/tests/plugin_cli.rs:handles_invalid_utf8_stdin_fail_closed_and_ignores_inherited_alias_on_plugin` | CLI integration | PASS |
| 15 | Clap command graph has no flag conflicts and rewrites Windows-style `argv[0]` with leading flags | `crates/exactory-cli/src/main.rs:tests` | unit | PASS |

## Latency Sample

Measured on macOS arm64 against `./target/release/exactory` across 10 invocations for `antigravity pre-tool-use guard-experiment-exec`:

- Direct binary: median `4.97 ms` (samples: `5.65, 4.82, 4.97, 5.43, 4.93, 4.91, 4.97, 5.29, 5.06, 4.92`).
- Via POSIX wrapper `bin/exactory-hook`: median `22.45 ms` (samples: `22.45, 21.98, 22.10, 21.36, 22.09, 22.45, 23.02, 23.17, 22.95, 23.36`).

## Coverage and Known Gaps

- `cargo-llvm-cov` and `shellcheck` are not installed in this local environment, so line-coverage percentages and `shellcheck` diagnostics were not collected locally.
- The 4-target release build workflow (`.github/workflows/release.yml`) was syntax- and schema-validated locally; cross-target compilation runs in GitHub Actions upon tag push or `workflow_dispatch`.
- Legacy subcommands already omitted from Stage 1 through 4 of the Rust CLI on `origin/main` remain unimplemented outside this adapter change (13 `exactory-research` subcommands, `exactory-draft reconcile`, `exactory-math search amend-computation`, `exactory-check lookup --workspace/--problem-export`, and the venv Python launch snippet in `skills/experiment/SKILL.md`).
- Existing v1 SQLite workspaces remain supported on tag `exactory--v0.94.2` (`release/0.94.x`).
