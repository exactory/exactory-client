# Standalone Rust CLI Stage 2 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement Stage 2 of the standalone Rust `exactory` CLI: content-addressed append-only v2 research store, `cohort collect`/`status` with arXiv query-ceiling partition splitting, `lab run`/`probe`/`colab-serve` with 32 MiB stream caps and SHA-256 sealing, literature/reading/source/deferral/claims engine, and deterministic offline `draft package` ZIP bundling.

**Architecture:** Five domain modules inside `crates/exactory-core` (`store`, `acquisition`, `execution`, `research`, `package`) using pure Rust canonical JSON + SHA-256 event replay, exclusive file locks (`std::fs::File::lock`), `quick-xml` Atom parsing, and `zip` (`deflate`, no C dependencies), exposed via `crates/exactory-cli` under `cohort`, `lab`, `draft`, and `research`.

**Tech Stack:** Rust 1.100.1 (2024 edition), existing workspace crates plus `zip 9.9.0` (`default-features = false, features = ["deflate"]`).

**Spec:** `docs/superpowers/specs/2026-12-08-rust-standalone-cli-design.md`

## Global Constraints

- `#![forbid(unsafe_code)]`, `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`, `dbg_macro = "deny"`, zero `#[allow(]` suppressions.
- Verb-leading function and method names (exempt: `new`, `default`, `from_*`, trait impls, property accessors).
- All saved code, docs, comments, and commit messages in English.
- Zero modifications to legacy Python plugin files (`bin/`, `hooks/`, `hook_runtime/`, `research_harness/`, `skills/`, `codex/`, `antigravity/`, `tests/`).
- Legacy v1 `.exactory/research.sqlite3` workspaces return explicit guidance pointing to Python `0.93.x`.
- Full verification before completion: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release --bin exactory`, `cargo install --path crates/exactory-cli --locked --force`, `python3 codex/generate.py --check`, `git diff --check`.

## Review Focus

1. **Append-only tamper detection and idempotent `request_id` conflict:** Modifying a single byte of a stored record or event in `.exactory/store-v2.json` fails replay verification; reusing a `request_id` with identical `(operation, payload)` replays the original receipt even at a stale revision, while differing payload fails with conflict (Task 1).
2. **Sealed probe artifact isolation:** Unread probe outputs (`read_outputs: []`) are written under `research/sources/sealed/<sha256>` and refused by `ArtifactStore::read_verified`, while `verify_sealed` confirms size and SHA-256 without returning bytes (Tasks 1 and 2).
3. **arXiv 10,000 query-ceiling partition splitting:** When `opensearch:totalResults > 10000`, multi-minute partitions split cleanly into `.0` and `.1` sub-windows; single-minute partitions record a non-retryable `query_ceiling` pending item (Task 1).
4. **32 MiB stream cap and metric extraction priority in `lab run`:** Output exceeding the configured cap terminates the subprocess with `status = "partial"`; metric extraction prioritizes last stdout JSON line, then `work/results/<stem>.json`, then declared validation JSON output (Task 2).
5. **Deterministic ZIP bytes and member-collision refusal in `draft package`:** Rebuilding a package from the same snapshot yields identical ZIP timestamps (`1980-01-01 00:00:00`) and Unix modes (`0o100644`); `--include` colliding with `package.json`, `data/INDEX.json`, `runs/`, or any existing archive entry fails closed (Task 3).

---

## Tasks

### Task 1: `store.rs` and `acquisition.rs` (`cohort collect`, `resume`, `status`, `acquire_work`, `import_fulltext`)
- Add `zip` (`9.9.0`, `deflate`) to `Cargo.toml` and `crates/exactory-core/Cargo.toml`.
- Write failing integration test `crates/exactory-core/tests/stage2_store_cohort.rs`.
- Confirm RED, implement `store.rs` and `acquisition.rs`, confirm GREEN, commit.

### Task 2: `execution.rs` (`lab run`, `lab probe`, `lab colab-serve`)
- Write failing integration test `crates/exactory-core/tests/stage2_execution.rs` covering admitted execution, identity mismatch refusal, metric extraction priority, stream cap enforcement, probe sealed outputs & `preplan_cycle_frozen`, and end-to-end `colab-serve` schema v2 (`READY` -> `PROCESSED`/`claims` -> `GO` -> `STARTED` -> `results/<id>/manifest.json` + `DONE`).
- Confirm RED, implement `execution.rs`, confirm GREEN, commit.

### Task 3: `research.rs` and `package.rs` (`exactory research`, `exactory draft package`)
- Write failing integration test `crates/exactory-core/tests/stage2_research_package.rs` covering literature search + carried-forward dispositions, reading batch (1..=100, 7 note fields), fulltext requirement + terminal availability, source deferral/resume, claim currency checks, foundation & gate evaluation, population query, output-view rendering, and deterministic `draft package` ZIP bundling + collision/symlink refusal.
- Confirm RED, implement `research.rs` and `package.rs`, confirm GREEN, commit.

### Task 4: CLI Wiring (`exactory-cli`), End-to-End Tests, Reinstall Binary, and Push to PR #169
- Wire `cohort collect|status`, `lab run|probe|colab-serve`, `draft package`, and `research <subcommands>` in `crates/exactory-cli/src/{cli,dispatch}.rs`.
- Add binary integration tests in `crates/exactory-cli/tests/cli_integration.rs`.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release --bin exactory`, `cargo install --path crates/exactory-cli --locked --force`, `python3 codex/generate.py --check`, `git diff --check`.
- Push commits to `feat/rust-cli` (updating PR #169) and inspect GitHub Actions run status.
