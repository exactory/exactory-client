# Standalone Rust CLI Design (`exactory`)

Date: 2026-12-08
Status: Approved (Layer 1 and Layer 2 authorized; entering Stage 1 implementation)
Repository: `exactory/exactory-client`
Baseline Python release: `0.93.0` (`release/0.93.0`)

## Intent

`exactory-client` becomes a single, standalone Rust CLI executable named `exactory`.
Users install and launch `exactory` directly from a terminal rather than loading it as a plugin inside another coding agent.
Moving off third-party plugin runtimes gives `exactory` direct ownership of user experience, fail-closed safety gates, skill distribution without host inline size limits, and release timing.

## Layer 2 Boundary Decisions

### 1. Model Execution Boundary

Direct provider HTTP APIs are the default runtime transport (`openai_responses` and `anthropic_messages`).
An abstract `ModelProvider` trait defines the single execution boundary between the interactive loop and model backends.
Optional local CLI adapters (`claude_cli_v1` and `codex_cli_v1`) sit behind the same `ModelProvider` trait so operators can keep running subscription-backed isolated sessions or independent reviews without changing the core runtime.

Alternatives rejected:
- Direct API only: cuts off existing subscription-backed isolated review routes (`claude_cli_v1` and `codex_cli_v1`).
- Local CLI wrapper only: forces every user to install and maintain another vendor CLI, contradicting the standalone CLI goal.

### 2. Migration Strategy from Python `0.93.x`

Migration proceeds in four sequential stages while keeping the existing Python `0.93.x` plugin on bug-fix maintenance only.

| Stage | Scope | Legacy Python Lines | Deliverable |
|---|---|---|---|
| Stage 1 | Standalone `exactory` binary, market API transport (`bin/exactory`), deterministic tools (`check`, `draft`, `cohort freeze`, `derive`, `lab` v2), embedded constitution and 17 skills, in-process fail-closed gates, interactive agent loop | 9,129 (27 files) | Immediately usable standalone CLI for auth, market workflows, citation checks, Zenodo deposit, cohort window freeze, derivation checks, study init/state/decisions, and gated agent sessions |
| Stage 2 | Core study engine (`research_harness` outside `review`, `problem`, and `openness` groups), `cohort collect` and `status`, admitted `lab run` and detached `lab probe`, `draft package` | 38,919 (103 files) | Full local literature acquisition, reading bounds, probes, and decision lifecycle in Rust |
| Stage 3 | Independent review engine (`review` group), open-problem creation (`problem` group), openness verification (`openness` group) | 73,028 (116 files) | Clean v7 constitution state machines replacing legacy compatibility layers |
| Stage 4 | `math-solver` search controller and retirement of host plugin adapters | 34,698 (131 files) | Complete native migration and removal of Claude Code, Codex, and Antigravity plugin adapters |

Remaining non-test Python code outside the four stages totals 9,615 lines (`ci/`, `tools/`, `antigravity/`, and `codex/`).
Legacy tests (`tests/`, 249,107 lines across 685 Python files) are replaced contract-by-contract with Rust unit, mock-HTTP integration, and CLI binary tests.

Alternatives rejected:
- Single big-bang rewrite: delays the first standalone release until all 165,389 non-test Python lines are ported.
- Parallel feature development in both Python and Rust: doubles effort and creates specification drift.

### 3. Stored-Record Compatibility Boundary

New workspaces created by the Rust CLI use a clean, versioned v2 JSON record format that pins the SHA-256 digest of `RESEARCH_CONSTITUTION.md` and the `exactory` binary version string.
Compiled Rust binaries cannot match the SHA-256 byte digests of Python source files referenced across 123 files in `research_harness/`.
Existing v1 workspaces (79 local entries across `math-conjectures/`, `studies/`, `math/`, and `verify/`) complete on the preserved Python `0.93.x` release.

Alternatives rejected:
- Live read/write continuation of v1 Python workspaces in Rust: pulls legacy format history and byte-pinning quirks into the new runtime.
- Dropping v1 without a maintenance branch: strands active studies and open-problem records.

### 4. Repository Placement

The Cargo workspace lives at the root of `exactory/exactory-client` (`Cargo.toml` and `crates/`), keeping the canonical repository URL, git history, `RESEARCH_CONSTITUTION.md`, and `skills/` in one place.
The Python plugin files stay untouched on `0.93.x` until Stage 4 completes.

## Crate Architecture

Three workspace crates enforce dependency direction (`cli -> agent -> core` and `cli -> core`):

1. `crates/exactory-core`:
   - `error`: typed error enum with explicit exit-code mapping (`0` success, `1` runtime/HTTP/validation error, `2` usage/config/missing-auth error, `3` moderator-removed math problem link HTTP 409, `4` un-echoed `changesIfResolved`).
   - `secret`: `SecretString` wrapper whose `Debug` and `Display` implementations redact values.
   - `config`: validated `ApiBaseUrl` (scheme `http` or `https`, non-empty host, no userinfo, valid port `1..=65535`, printable ASCII without spaces, query, or fragment) and XDG config/state path resolution (`$XDG_CONFIG_HOME/exactory/credentials.json`, defaulting to `~/.config/exactory/credentials.json`).
   - `fs_atomic`: atomic file writes with temporary sibling creation (`O_CREAT | O_EXCL | O_NOFOLLOW` on Unix), `0o600` or `0o400` permissions, `fsync`, and symlink refusal.
   - `assets`: compile-time embedded `RESEARCH_CONSTITUTION.md` (with runtime SHA-256 computation) and all 17 `skills/*/SKILL.md` documents.
   - `validation`: bare arXiv ID normalization, JavaScript whitespace trimming, CRLF/CR line-break normalization, plain-text character checks, UTF-16 code-unit length checks, citation array checks, posted GitHub/Lean/evidence URL checks, Lean theorem name checks, and path-segment encoding.
   - `credentials`: credential file load, save (`0o700` dir, `0o600` file), delete, and `whoami` inspection (`EXACTORY_API_KEY` wins over file).
   - `http_guard`: `reqwest` client builder enforcing same-origin redirects for `GET` and `HEAD` only, refusing cross-origin redirects and redirects on mutating methods, plus error body truncation to 2,000 characters.
   - `market`: `MarketClient` owning transport lifecycle and bearer token injection for all exactory REST endpoints (`/api/v1/*`), including public-write override checks for `.exactory/automatic-passes` and `.exactory/unrecorded-overrides.jsonl`.
   - `check`: BibTeX parser, DOI/arXiv/PMID extractor, Crossref/DataCite/arXiv/OpenAlex/PubMed resolution cascade, NFKD title and author matching with Ratcliff/Obershelp sequence similarity (`0.97` title, `0.93` author), version-3 positive cache, LaTeX `\cite` and prior-art scanner, `add` BibTeX generator, and offline `gate` v2 verifier.
   - `draft`: v2 draft workspace initialization (`init`), Zenodo sandbox/production direct deposit (`deposit`) with MD5 and SHA-256 snapshot verification, origin-locked token authorization (`/api` path prefix check), authorship evidence check (`.exactory/authorship.json`), HTML disclosure metadata, `--confirm-publish` gate, `--new-version` handling, and `.exactory/problem-deposit.json` journal lifecycle (`attach-problem`).
   - `cohort`: offline, arXiv, and Zenodo 6-full-calendar-month window freeze (`freeze`).
   - `derive`: safe recursive-descent arithmetic expression parser and whitelisted evaluator supporting real and complex (`csqrt`, `cexp`) operations, `libm::tgamma` and `libm::erf`, nesting-depth limit `32`, deterministic label-seeded LCG sampling, and atomic `.exactory/derivation-check.json` reporting.
   - `lab`: v2 study workspace initialization (`init`), credential presence report (`keys`), study state read/update (`state show`, `state set`), append-only decision log (`decide`), and Colab heartbeat check (`colab-status`).
   - `gates`: in-process fail-closed pre-tool and post-tool policy engine implementing all 13 `guard_experiment_exec` command deny rules, `.exactory/` shell-write detection, protected attack-record path guards, generated output-view guards (`final/` and `intermediate/` outside `intermediate/legacy/`), decision-log completion gate, math unit-flow gate (`INVENTORY.md` and `check-unit.json` SHA-256 verification), post-write BibTeX advisory checker, post-write `.tex` authorship recorder, and autopilot advance safety cap.

2. `crates/exactory-agent`:
   - `provider`: object-safe `ModelProvider` trait plus `OpenAiProvider` (`POST /v1/responses`), `AnthropicProvider` (`POST /v1/messages`, `anthropic-version: 2026-10-21`), and optional `SubprocessCliProvider` (`claude` and `codex exec`).
   - `tools`: local workspace tools (`read_file`, `write_file`, `edit_file`, `list_dir`, `run_command`, `load_skill`) routed exclusively through `exactory-core::gates` before and after execution.
   - `session`: multi-turn agent loop managing conversation messages, parallel tool-call dispatch, turn safety cap, token accounting, and post-tool advisory injection.
   - `repl`: interactive terminal REPL backed by `rustyline` with slash commands (`/help`, `/skills`, `/skill <name>`, `/keys`, `/provider`, `/model`, `/status`, `/gates`, `/clear`, `/exit`).

3. `crates/exactory-cli`:
   - Single binary `exactory` compiled with `#![forbid(unsafe_code)]`.
   - Default invocation (no subcommand) starts the interactive REPL on a TTY or reads a single prompt from piped stdin.
   - Top-level market and math-section subcommands matching `bin/exactory` flags and JSON stdout contract.
   - Namespaced subcommands: `check`, `draft`, `cohort`, `derive`, `lab`, `skills`, `chat`, `ask`, `gate-check`, `doctor`.

## Stage 1 Positive Requirements

1. Launching `exactory` with `EXACTORY_API_URL` validates the URL at startup before dispatching any subcommand and exits with code `2` when invalid.
2. Credential storage reads `EXACTORY_API_KEY` first and `$XDG_CONFIG_HOME/exactory/credentials.json` (default `~/.config/exactory/credentials.json`) second; saved files enforce `0o700` parent directory and `0o600` file permissions.
3. Logs, stdout, stderr, and error payloads MUST NOT emit raw API keys or Zenodo tokens.
4. `MarketClient` owns authentication headers, same-origin redirect policy, and public-write override checks across all 37 active REST subcommands.
5. HTTP `409` on `link-problem-paper` and `link-problem-github` exits with code `3`; `post-problem` exits with code `4` when `changesIfResolved` is sent and not echoed verbatim.
6. `exactory check` implements `add`, `lookup` (`--bib` and `--refs-json`), and offline `gate` producing version-2 `.exactory/citation-check.json` and version-3 `citation-cache.json` files atomically at mode `0o400`.
7. `exactory draft` implements `init`, direct `deposit` (requiring `--confirm-publish` for `--production --publish`), and `attach-problem`, verifying SHA-256 and MD5 checksums of uploaded snapshots and keeping Zenodo bearer tokens restricted to the approved Zenodo `/api` origin and path prefix.
8. `exactory cohort freeze` computes the exact 6-full-calendar-month window preceding the publication month from `--published`, `--arxiv-id`, or `--zenodo-id`.
9. `exactory derive check` evaluates equation steps via a whitelisted recursive-descent parser (max JSON nesting depth `32`, deterministic label-seeded LCG sampler) and writes `.exactory/derivation-check.json` when `.exactory/` exists.
10. `exactory lab` implements `init` (v2 study JSON pinning constitution SHA-256 and CLI version), `keys` (presence-only JSON), `state show`, `state set`, `decide` (`.exactory/decisions.jsonl`), and `colab-status`.
11. `exactory-core::gates` enforces all pre-tool protections fail-closed inside the process before any agent tool writes files or runs shell commands, and emits post-write BibTeX advisories and `.exactory/authorship.json` updates.
12. `exactory` embeds `RESEARCH_CONSTITUTION.md` and all 17 `skills/*/SKILL.md` files at compile time with zero runtime filesystem lookup required for workflows.
13. Every crate compiles under `#![forbid(unsafe_code)]`, passes `cargo fmt --check`, passes `cargo clippy --workspace --all-targets -- -D warnings`, and passes `cargo test --workspace`.
14. Existing Python plugin files remain intact and unmodified; `python3 codex/generate.py --check` continues to pass.

## Vendor Documentation References

- OpenAI Responses API (`POST /v1/responses`, `function_call`, `function_call_output`): `https://platform.openai.com/docs/api-reference/responses`
- Anthropic Messages API (`POST /v1/messages`, `x-api-key`, `anthropic-version: 2026-10-21`, `tool_use`, `tool_result`): `https://docs.anthropic.com/en/api/messages`
- Crates registry versions verified 2026-12-08 via `https://crates.io/api/v1/crates/<name>`: `clap 4.6.10`, `tokio 1.54.1`, `reqwest 0.13.5` (features `rustls`, `json`, `query`, `stream`), `serde 1.0.230`, `serde_json 1.0.157`, `thiserror 2.0.21`, `anyhow 1.0.105`, `sha2 0.11.3`, `md-5 0.11.0`, `hex 0.4.3`, `chrono 0.4.45`, `regex 1.13.2`, `quick-xml 0.42.0`, `url 2.5.9`, `async-trait 0.1.92`, `rustyline 19.0.0`, `tracing 0.1.44`, `tracing-subscriber 0.3.23`, `unicode-normalization 0.1.26`, `libm 0.2.16`, `open 5.4.5`, `tempfile 3.27.0`, `wiremock 0.6.5`, `assert_cmd 2.2.2`, `predicates 3.1.4`.

## Out of Scope (Deferred to Stages 2–4)

- Live SQLite `.exactory/research.sqlite3` v1 store management and `reconcile` of v1 managed intents (use Python `0.93.x` for v1 workspaces).
- `exactory draft package` ZIP bundling over managed run artifacts (Stage 2).
- `exactory cohort collect` and `exactory cohort status` arXiv abstract ingestion (Stage 2).
- `exactory lab run` admitted experiment execution, `exactory lab probe` detached worker, and `exactory lab colab-serve` runner daemon (Stage 2).
- Optional SymPy symbolic equality proving in `exactory derive check` (numeric sampling reports `consistent`, `invalid`, or `unparseable`; symbolic backend is optional future work).
- `research_harness` independent review orchestration (`review`, `problem`, and `openness` groups; Stage 3).
- `math-solver` search controller and retirement of `.claude-plugin/`, `.codex-plugin/`, and `.antigravity-plugin/` (Stage 4).
- Cross-platform release signing and GitHub Release binary publishing workflow (added after Stage 1 branch verification).

## Assumptions

- Target toolchain is Rust stable (`1.100.1` installed locally, Rust 2024 edition).
- Unix permission enforcement (`0o700`, `0o600`, `0o400`, `O_NOFOLLOW`) runs via `std::os::unix::fs` on macOS/Linux with safe fallback on non-Unix targets.
- Existing Python `0.93.x` users continue using the `release/0.93.0` branch until all four migration stages ship.
