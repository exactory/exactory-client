# Standalone Rust CLI Stage 1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build and verify Stage 1 of the standalone `exactory` Rust CLI executable (`exactory-core`, `exactory-agent`, `exactory-cli`) with TDD in an isolated `feat/rust-cli` worktree.

**Architecture:** Three-crate Cargo workspace (`exactory-core` for domain logic, validated transport, deterministic commands, embedded assets, and fail-closed gates; `exactory-agent` for `ModelProvider` adapters, gated local tools, session loop, and interactive REPL; `exactory-cli` for the `exactory` binary). Legacy Python plugin trees remain untouched for `0.93.x` compatibility.

**Tech Stack:** Rust 1.100.1 (2024 edition), `clap 4.6`, `tokio 1.54`, `reqwest 0.13` (`rustls`, `json`, `query`), `serde`/`serde_json`, `thiserror 2`, `anyhow 1`, `sha2 0.11`, `md-5 0.11`, `quick-xml 0.42`, `regex 1.13`, `unicode-normalization 0.1`, `libm 0.2`, `rustyline 19`, `wiremock 0.6`, `assert_cmd 2.2`.

**Spec:** `docs/superpowers/specs/2026-12-08-rust-standalone-cli-design.md`

## Global Constraints

- `#![forbid(unsafe_code)]` in every crate root (`lib.rs` and `main.rs`).
- Zero `.unwrap()` or `.expect()` in non-test production code; propagate typed `CoreError` (`thiserror`) in libraries and `anyhow::Result` in CLI bootstrap.
- Every function and method name starts with a verb (exempt: `new`, `default`, `from_*`, trait impls, property accessors).
- All code, comments, docs, and commit messages are English only.
- Raw API keys and Zenodo tokens MUST NOT appear in stdout, stderr, logs, or `Debug`/`Display` output.
- Server-owned enum values stay open (do not fail deserialization on unknown server status strings).
- `EXACTORY_API_URL` is validated at startup before dispatching any subcommand (invalid exits `2`).
- Existing Python files in `bin/`, `hooks/`, `hook_runtime/`, `research_harness/`, `skills/`, `codex/`, `antigravity/`, and `tests/` remain unmodified.
- All checks pass before completion: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release`, `python3 codex/generate.py --check`, `git diff --check`.

## Review Focus

1. **Cross-origin redirect stripping / refusal:** A `302`/`308` redirect to another host or any redirect on `POST`/`PUT`/`PATCH`/`DELETE` must return `CoreError::RefusedRedirect` (exit `1`) without leaking the `Authorization` header (tested via `wiremock` in Task 2).
2. **Symlink escape on atomic writes and credentials:** Writing `.exactory/authorship.json`, `.exactory/citation-check.json`, or `credentials.json` through a symlink target or symlink parent must be refused with an error (tested in Task 1).
3. **Secret redaction in errors and `Debug` output:** Formatting `SecretString`, `MarketClient`, and HTTP/auth error strings must never include the underlying bearer token substring (tested in Tasks 1 and 2).
4. **JSON nesting depth > 32 and non-finite expressions in `derive check`:** Deeply nested step JSON exits `2`; division by zero / `sqrt(-1)` yields `unparseable` without panicking; invalid identity yields first deterministic witness and exits `1` (tested in Task 4).
5. **Fail-closed gate behavior on malformed shell commands and `.exactory/` redirections:** Unclosed quotes, obfuscated `rm -rf`, `curl | sh`, `tee .exactory/study.json`, direct writes to `journal.jsonl`, writes to `final/` when `.exactory/output-views.json` exists, and missing `decisions.jsonl` entries on stage completion must deny execution inside `exactory-agent` before spawning any subprocess or writing any file (tested in Tasks 6 and 7).

---

## File Structure

- `Cargo.toml` — Workspace manifest and shared dependency versions.
- `.gitignore` — Add `/target/`.
- `crates/exactory-core/Cargo.toml`
- `crates/exactory-core/src/lib.rs`
- `crates/exactory-core/src/error.rs` — `CoreError` enum and `exit_code()` mapping (`1`, `2`, `3`, `4`).
- `crates/exactory-core/src/secret.rs` — Redacted `SecretString`.
- `crates/exactory-core/src/config.rs` — `ApiBaseUrl`, `resolve_credentials_path`, `resolve_state_dir`.
- `crates/exactory-core/src/fs_atomic.rs` — `write_atomic_bytes`, `read_regular_file`, `ensure_private_dir`, `compute_sha256_hex`, `compute_file_hashes`.
- `crates/exactory-core/src/assets.rs` — Embedded `RESEARCH_CONSTITUTION.md` + 17 `skills/*/SKILL.md`.
- `crates/exactory-core/src/credentials.rs` — Load, save, delete, and inspect `credentials.json` + env override.
- `crates/exactory-core/src/validation.rs` — arXiv/DOI normalization, UTF-16 bounds, JS trim, plain-text check, citations file parser, posted links, Lean theorem names, strict JSON duplicate-key/depth checker, path segment encoding.
- `crates/exactory-core/src/http_guard.rs` — Same-origin `reqwest::Client` builder + error truncation.
- `crates/exactory-core/src/market.rs` — `MarketClient` + public-write override guard + all REST methods.
- `crates/exactory-core/src/cohort.rs` — 6-full-calendar-month window calculation + arXiv/Zenodo fetch.
- `crates/exactory-core/src/derive.rs` — Recursive-descent safe arithmetic parser, real/complex evaluator, LCG sampler, report writer.
- `crates/exactory-core/src/lab.rs` — v2 study init, `keys` report, `state show`/`set`, `decide`, `colab-status`.
- `crates/exactory-core/src/check.rs` — BibTeX parser, identifier extraction, similarity matching, Crossref/DataCite/arXiv/OpenAlex/PubMed resolution, cache v3, LaTeX manuscript checker, `add`, `lookup`, offline `gate`.
- `crates/exactory-core/src/draft.rs` — v2 draft `init`, Zenodo direct `deposit` (MD5/SHA-256 snapshot, HTML metadata, authorship check, `--confirm-publish`, `--new-version`), problem-deposit journal + `attach-problem`.
- `crates/exactory-core/src/gates.rs` — Pre-tool fail-closed guards, post-tool BibTeX advisory, authorship recorder, autopilot cap.
- `crates/exactory-agent/Cargo.toml`
- `crates/exactory-agent/src/lib.rs`
- `crates/exactory-agent/src/provider.rs` — `ModelProvider` trait, `OpenAiProvider`, `AnthropicProvider`, `SubprocessCliProvider`.
- `crates/exactory-agent/src/tools.rs` — Gated workspace tools (`read_file`, `write_file`, `edit_file`, `list_dir`, `run_command`, `load_skill`).
- `crates/exactory-agent/src/session.rs` — Multi-turn tool-calling agent session loop.
- `crates/exactory-agent/src/repl.rs` — `rustyline` interactive REPL and slash commands.
- `crates/exactory-cli/Cargo.toml`
- `crates/exactory-cli/src/main.rs` — Entry point, startup `EXACTORY_API_URL` check, exit-code mapping.
- `crates/exactory-cli/src/cli.rs` — `clap` command hierarchy (all 37 active market commands + `reconcile` v1 notice + `check`, `draft`, `cohort`, `derive`, `lab`, `skills`, `chat`, `ask`, `gate-check`, `doctor`).
- `crates/exactory-cli/src/dispatch.rs` — Command handlers delegating to `exactory-core` and `exactory-agent`.
- `crates/exactory-cli/tests/cli_integration.rs` — End-to-end `assert_cmd` + `wiremock` integration tests.

---

### Task 1: Workspace Scaffold, Core Primitives, Atomic I/O, Credentials, and Embedded Assets

**Files:**
- Modify: `.gitignore`
- Create: `Cargo.toml`, `crates/exactory-core/Cargo.toml`, `crates/exactory-core/src/{lib,error,secret,config,fs_atomic,assets,credentials}.rs`

**Interfaces:**
- Produces: `CoreError`, `SecretString`, `ApiBaseUrl::parse`, `write_atomic_bytes`, `read_regular_file`, `compute_sha256_hex`, `compute_file_hashes`, `find_constitution`, `list_skills`, `find_skill`, `load_api_key`, `save_api_key`, `remove_credentials`, `inspect_whoami`.

- [ ] **Step 1:** Update `.gitignore` with `/target/` and scaffold workspace `Cargo.toml` + `crates/exactory-core/Cargo.toml`.
- [ ] **Step 2:** Write failing unit tests covering exit code mapping (`1`/`2`/`3`/`4`), `SecretString` redaction, `ApiBaseUrl` rejection of bad schemes/ports/userinfo/query/fragment/spaces, symlink refusal in `write_atomic_bytes`, `0o600`/`0o400` permissions, credential precedence (`EXACTORY_API_KEY` > file), and embedded constitution SHA-256 + 17 skills count.
- [ ] **Step 3:** Run `cargo test -p exactory-core` and confirm RED (missing/unimplemented).
- [ ] **Step 4:** Implement `error.rs`, `secret.rs`, `config.rs`, `fs_atomic.rs`, `assets.rs`, `credentials.rs`.
- [ ] **Step 5:** Run `cargo test -p exactory-core` and confirm GREEN. Commit.

### Task 2: Validation Rules, Same-Origin HTTP Guard, and `MarketClient`

**Files:**
- Create: `crates/exactory-core/src/{validation,http_guard,market}.rs`
- Test: `crates/exactory-core/tests/market_wiremock.rs`

**Interfaces:**
- Consumes: `CoreError`, `SecretString`, `ApiBaseUrl`, `read_regular_file`.
- Produces: `normalize_paper_identifier`, `normalize_line_breaks`, `trim_js_whitespace`, `validate_utf16_bounds`, `validate_plain_text_bounds`, `parse_citations_json`, `validate_posted_github_url`, `validate_lean_source_url`, `validate_evidence_url`, `validate_lean_theorem_name`, `parse_strict_json`, `build_api_path`, `encode_identifier_path`, `build_same_origin_client`, `MarketClient`.

- [ ] **Step 1:** Write failing unit tests for validation edge cases (UTF-16 surrogate pairs, lone control chars, citation array exact keys, path traversal `%2e%2e`, Lean theorem Unicode letters, duplicate JSON keys, bare arXiv version stripping) and `wiremock` tests for same-origin redirect blocking, non-read redirect refusal, token injection without leak in error strings, HTTP `409` exit code `3`, `changesIfResolved` echo mismatch exit code `4`, and public-write override blocking.
- [ ] **Step 2:** Run tests to confirm RED.
- [ ] **Step 3:** Implement `validation.rs`, `http_guard.rs`, `market.rs`.
- [ ] **Step 4:** Run tests to confirm GREEN. Commit.

### Task 3: `cohort freeze`, `derive check`, and `lab` v2 Workspace Commands

**Files:**
- Create: `crates/exactory-core/src/{cohort,derive,lab}.rs`

**Interfaces:**
- Consumes: `CoreError`, `write_atomic_bytes`, `compute_constitution_sha256`, `build_same_origin_client`, `load_api_key`.
- Produces: `compute_cohort_window`, `freeze_cohort_from_arxiv`, `freeze_cohort_from_zenodo`, `check_derivation_steps`, `evaluate_math_expression`, `init_study_workspace`, `inspect_lab_keys`, `read_study_state`, `update_study_state`, `append_decision`, `check_colab_status`.

- [ ] **Step 1:** Write failing unit and `wiremock` tests for `cohort` year-boundary 6-month windows (e.g. `2026-03-15` -> `2025-09-01`..`2026-02-28`, leap year `2024-03-01` -> `2023-09-01`..`2024-02-29`), arXiv Atom XML / Zenodo JSON parsing, `derive` valid/invalid/unparseable expressions, complex `csqrt`/`cexp`, `gamma`/`erf`, depth > 32 exit `2`, deterministic witness matching LCG, and `lab` init/keys/state/decide/colab-status.
- [ ] **Step 2:** Run tests to confirm RED.
- [ ] **Step 3:** Implement `cohort.rs`, `derive.rs`, `lab.rs`.
- [ ] **Step 4:** Run tests to confirm GREEN. Commit.

### Task 4: Citation Integrity Engine (`check`: `add`, `lookup`, `gate`)

**Files:**
- Create: `crates/exactory-core/src/check.rs`
- Test: `crates/exactory-core/tests/check_wiremock.rs`

**Interfaces:**
- Consumes: `CoreError`, `write_atomic_bytes`, `compute_sha256_hex`, `parse_strict_json`.
- Produces: `parse_bibtex`, `normalize_title`, `compute_sequence_ratio`, `match_authors`, `scan_manuscript_citations`, `add_citation`, `lookup_citations`, `verify_citation_gate`.

- [ ] **Step 1:** Write failing tests covering BibTeX balanced braces/quotes/skipping `@comment`, DOI/arXiv extraction, NFKD + Greek transliteration + MathML normalization, author matching (`Last, First`, initials, `and others`), Crossref -> DataCite 404 fallback, arXiv XML lookup, OpenAlex title search, PubMed esummary, positive cache v3, LaTeX `\input`/`\cite`/`\nocite`/comment stripping/prior-art warning, and all 9 offline `gate` checks.
- [ ] **Step 2:** Run tests to confirm RED.
- [ ] **Step 3:** Implement `check.rs`.
- [ ] **Step 4:** Run tests to confirm GREEN. Commit.

### Task 5: Draft Workspace and Zenodo Direct Deposit (`draft`: `init`, `deposit`, `attach-problem`)

**Files:**
- Create: `crates/exactory-core/src/draft.rs`
- Test: `crates/exactory-core/tests/draft_wiremock.rs`

**Interfaces:**
- Consumes: `CoreError`, `SecretString`, `write_atomic_bytes`, `compute_file_hashes`, `build_same_origin_client`, `MarketClient`, `compute_constitution_sha256`.
- Produces: `init_draft_workspace`, `deposit_draft`, `attach_problem_deposit`, `build_deposit_metadata`, `is_inside_zenodo_api`.

- [ ] **Step 1:** Write failing tests covering `init` directory/JSON creation and duplicate refusal, `--production --publish` refusing without `--confirm-publish`, Zenodo `/api` origin/path token guard, authorship disclosure switching (`written_by_exactory: true` vs absent/false), `wiremock` create -> upload (MD5/SHA-256) -> metadata -> RDM preview -> publish flow, `--new-version`, and `.exactory/problem-deposit.json` journal attach + origin mismatch refusal.
- [ ] **Step 2:** Run tests to confirm RED.
- [ ] **Step 3:** Implement `draft.rs`.
- [ ] **Step 4:** Run tests to confirm GREEN. Commit.

### Task 6: Native In-Process Fail-Closed Gates (`gates`)

**Files:**
- Create: `crates/exactory-core/src/gates.rs`

**Interfaces:**
- Consumes: `CoreError`, `write_atomic_bytes`, `compute_sha256_hex`, `parse_bibtex`.
- Produces: `GateDecision`, `ToolAction`, `evaluate_pre_tool_gate`, `evaluate_post_tool_hooks`, `evaluate_autopilot_stop`.

- [ ] **Step 1:** Write failing tests covering all 13 `guard_experiment_exec` deny rules, safe data-heredoc allowance vs shell-pipe rejection, `.exactory/` redirection and `tee` denial, protected 8 native attack files (both file tool and shell writes), unparseable shell fail-closed denial, generated `final/` and `intermediate/` output-view denial (allowing `intermediate/legacy/old.txt`), `decisions.jsonl` enforcement on stage `done`/`complete`, `units/<n>` `INVENTORY.md` + `check-unit.json` SHA-256 enforcement, post-write `.bib` advisory (duplicate keys / missing DOI+arXiv), post-write `.tex` `.exactory/authorship.json` (`0o400`), and autopilot safety cap.
- [ ] **Step 2:** Run tests to confirm RED.
- [ ] **Step 3:** Implement `gates.rs`.
- [ ] **Step 4:** Run tests to confirm GREEN. Commit.

### Task 7: `exactory-agent` Standalone Runtime (`provider`, `tools`, `session`, `repl`)

**Files:**
- Create: `crates/exactory-agent/Cargo.toml`, `crates/exactory-agent/src/{lib,provider,tools,session,repl}.rs`

**Interfaces:**
- Consumes: `exactory-core::{assets, config, credentials, error, gates, lab, secret}`.
- Produces: `ModelProvider`, `OpenAiProvider`, `AnthropicProvider`, `SubprocessCliProvider`, `WorkspaceToolbox`, `AgentSession`, `run_interactive_repl`.

- [ ] **Step 1:** Write failing tests using `wiremock` for `OpenAiProvider` (`POST /v1/responses` text + `function_call` + `function_call_output` roundtrip) and `AnthropicProvider` (`POST /v1/messages` `x-api-key` + `anthropic-version` + `tool_use` + `tool_result` roundtrip), `WorkspaceToolbox` blocking gated writes/commands fail-closed and injecting post-write `.bib` advisory + recording `.exactory/authorship.json`, and `AgentSession` enforcing max-turn cap and completing a multi-turn tool call loop with a fake `ModelProvider`.
- [ ] **Step 2:** Run tests to confirm RED.
- [ ] **Step 3:** Implement `provider.rs`, `tools.rs`, `session.rs`, `repl.rs`.
- [ ] **Step 4:** Run tests to confirm GREEN. Commit.

### Task 8: `exactory-cli` Binary and End-to-End Verification

**Files:**
- Create: `crates/exactory-cli/Cargo.toml`, `crates/exactory-cli/src/{main,cli,dispatch}.rs`, `crates/exactory-cli/tests/cli_integration.rs`

**Interfaces:**
- Consumes: `exactory-core`, `exactory-agent`.
- Produces: compiled `exactory` standalone binary.

- [ ] **Step 1:** Write end-to-end binary integration tests (`assert_cmd` + `wiremock`) for startup `EXACTORY_API_URL` exit `2`, `login` (step 1 & 2, verifying plaintext key is never printed and `credentials.json` is `0o600`), `whoami`, `logout`, `tasks`, `submit`, `verify`, `post-problem` exit `4`, `link-problem-paper` exit `3`, `reconcile` v1 guidance, `skills list` (17 skills) and `skills show`, `cohort freeze`, `derive check`, `lab init`/`keys`/`state`/`decide`, `check lookup`/`gate`, `draft init`, `gate-check`, `doctor`, and `ask` against mock OpenAI endpoint.
- [ ] **Step 2:** Implement `cli.rs`, `dispatch.rs`, `main.rs`.
- [ ] **Step 3:** Run full verification:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --release`
  - `python3 codex/generate.py --check`
  - `git diff --check`
- [ ] **Step 4:** Verify zero unintended changes to legacy Python files and commit final green state.
