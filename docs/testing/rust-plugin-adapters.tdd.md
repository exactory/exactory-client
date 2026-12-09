# TDD Evidence Report: Shared Rust Plugin Adapters

## Source Plan

User journeys were derived directly from the legacy host contracts on `origin/main` commit `2d241097` (`hooks/*.py`, `codex/hook.py`, `codex/session_start.py`, `codex/generate.py`, `antigravity/hook.py`, and `antigravity/session_start.py`) and rebased onto the Python-free base commit `e2288a1b` (`chore: retire legacy host plugin adapters and Python CI (#177)`).

## User Journeys

1. Claude Code, Codex, and Antigravity run lifecycle hooks (`PreToolUse`, `PostToolUse`, `SessionStart`, `PreInvocation`, and `Stop`) against one native Rust `exactory` binary synchronously without Python or Node.js.
2. Maintainers regenerate and drift-check `hooks/hooks.json`, `codex/hooks.json`, `hooks.json`, and all 17 `codex/skills/*/SKILL.md` wrappers (plus version parity against `Cargo.toml`) via `exactory plugin generate --root . [--check]`.
3. Existing workflow commands invoked through `bin/exactory-*` POSIX symlinks resolve the native binary without symlink recursion or current-directory hijacking and route through `exactory` multi-call dispatch, including relocated `exactory-research` subcommands and trailing `--workspace` flags.
4. Security hardening blocks heredoc stripping bypasses, symlink-parent `..` traversals, malicious `export PATH=` prefixes, glob/brace/sed-write managed-tree escapes, compound decision-log bypasses, and invalid or oversized hook stdin payloads across all three hosts.

## Checkpoint Sequence (Branch `feat/rust-plugin-adapters`)

1. RED checkpoint (`b922202b`): Added `crates/exactory-core/tests/plugin_hooks.rs` and `crates/exactory-cli/tests/plugin_cli.rs` before editing production Rust files. Verified compile-time RED via `cargo test --workspace --locked --test plugin_hooks`, failing with `error[E0432]` for missing `exactory_core::plugin` and new gate functions (`evaluate_decision_log_gate`, `evaluate_experiment_exec_gate`, `evaluate_paper_authorship_hook`, `evaluate_references_edit_hook`).
2. GREEN + independent security review hardening: Implemented `crates/exactory-core/src/plugin.rs`, hardened `crates/exactory-core/src/gates.rs`, added `"hook-stop"` to `crates/exactory-core/src/math_search.rs`, wired synchronous `exactory plugin` and `exactory math skill-dir` execution and multi-call dispatch in `crates/exactory-cli/src/{main.rs,cli.rs,dispatch.rs}`, added thin `0.95.0-alpha.1` manifests, POSIX wrappers, SHA-256-verifying `scripts/install.sh`, host READMEs, generated 20 plugin files (mode `0644`), extended `.github/workflows/rust.yml`, and added `.github/workflows/release.yml`. Applied all findings from the independent read-only security review and appended regression tests.

## Test Specification

| # | What is guaranteed | Test target / command | Type | Result |
|---|---|---|---|---|
| 1 | Heredoc stripping rejects quoted/commented fake delimiters, wrapper option args, `rm .exactory/study.json`, subshell `tee`, and `sh -ce`, while allowing genuine single-quoted data heredocs and staying neutral outside studies | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 2 | Symlink writes and symlink-parent `..` traversals targeting `.exactory/` or protected attack files are denied | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 3 | Managed-tree guard denies malicious `export PATH=`, globs, braces, `sed -n 'w ...'`, container directory mutations, attached `-t` flags, local `./exactory`, and zsh glob-qualifier parentheses in fallback checks | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 4 | Decision-log guard handles non-adjacent flags, first-flag precedence, shell comments with apostrophes, and every segment of compound commands | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 5 | Autopilot stop resets pause counter cleanly on `stop_hook_active=false` without an off-by-one advance and respects a zero cap | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 6 | BibTeX advisories keep 4 findings verbatim, truncate 6 findings to 3 plus `and 3 more` with lossy UTF-8, and authorship writes pretty JSON while preserving existing keys and tightening writable permissions | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 7 | Codex `apply_patch` parsing preserves update context lines and blocks combined `unit.json` and `draft.md` edits in one patch | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 8 | Antigravity adapter emits strict `allow`/`deny` JSON on `PreToolUse` (including malformed JSON and non-string `CommandLine`), queues and flushes `PostToolUse` advisories via `PreInvocation` `injectSteps`, respects `Stop` bypass fields, and renders `SessionStart` `injectSteps` | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 9 | Attack activity recorder skips pre-harness commands, `--check`, and failed responses; `resume-attack` and `continue-attack` execute in-process with `delivery_id` idempotency | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 10 | Generator writes all 3 Python-free host hook manifests and Codex skill wrappers and flags drift, stale files, and version mismatches | `crates/exactory-core/tests/plugin_hooks.rs` | integration | PASS |
| 11 | CLI `plugin hook`, `EXACTORY_INVOKED_AS` multi-call relocation (including leading global flags), inherited alias isolation on `exactory plugin`, invalid UTF-8 fail-closed handling, trailing `--workspace`, legacy aliases, synchronous `math skill-dir`, and clap `debug_assert` pass | `crates/exactory-cli/tests/plugin_cli.rs` and `crates/exactory-cli/src/main.rs` | unit + CLI | PASS |
| 12 | Full workspace lint, formatting, build, generated-file drift check, shell syntax (`sh -n`, `dash -n`), workflow YAML parse, Antigravity schema validation, self-wrapper symlink loop rejection, and live 3-host allow/deny smoke checks pass | Verification script below | end-to-end | PASS |

## Recorded Verification Output Summary

- `cargo fmt --all -- --check`: passed (exit 0).
- `grep -rn '#\[allow(' crates/`: 0 matches.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: passed with 0 warnings.
- `cargo test --workspace --locked`: 60 passed, 0 failed, 0 ignored (`exactory-agent`: 3, `exactory-cli`: 15, `exactory-core`: 42).
- `cargo build --release --locked --bin exactory`: passed (`exactory 0.95.0-alpha.1`, `embedded_skills_count: 17`).
- `./target/release/exactory plugin generate --root . --check`: `ok: 20 generated plugin files are up to date` (mode `644`).
- `sh -n` and `dash -n` on `bin/_resolve_exactory.sh`, `bin/exactory`, `bin/exactory-hook`, `scripts/install.sh`: passed.
- `ruby -ryaml` `YAML.safe_load` on `.github/workflows/rust.yml` and `.github/workflows/release.yml`: passed.
- `agy plugin validate .`: passed with 6 pre-existing warnings (`hooks/hooks.json` for Claude Code and the five shared skills exceeding Antigravity's 24,000-byte inline cap).
- Live hook latency (10 invocations of `guard-experiment-exec`): `direct_rust` median `5.06ms` (range `4.77ms` to `5.58ms`); `via_wrapper` median `23.32ms` (range `22.46ms` to `26.55ms`).

## Coverage and Known Gaps

- `cargo-llvm-cov` and `shellcheck` are not installed on this host, so line-percentage coverage and ShellCheck output were not captured locally.
- Cross-target release compilation (`x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`) is wired in `.github/workflows/release.yml` and was not built locally on this macOS arm64 machine.
- GitHub Actions `Rust CLI` on `ubuntu-24.04` and `macos-15` runs after pushing `feat/rust-plugin-adapters`.
- Stage 1 through Stage 4 of `exactory-cli` on `origin/main` omitted 13 legacy `exactory-research` subcommands, `exactory-draft reconcile`, and `exactory-math search amend-computation`, and `skills/experiment/SKILL.md` lines 108 to 111 still show a Python venv wrapper command; those remain out of scope for this adapter change.
