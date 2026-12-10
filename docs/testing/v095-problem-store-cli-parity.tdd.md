# TDD Evidence Report: v0.95 Problem Store, Probe Diagnostics, and CLI Parity

## Source records

- `/Users/ryshiro/exactory/misc/harness-improvement/20261209172500-antigravity-review-adapter-and-v095-skill-cli-parity/README.md`
- `/Users/ryshiro/exactory/misc/harness-improvement/20261209181800-v095-problem-store-validation-and-probe-defects/README.md`

## Checkpoints

- Branch: `fix/v095-problem-store-cli-parity` (branched from `main` at `df2467ad`)
- RED checkpoint: `a8e10a56` (`test: add failing reproducers for v0.95 store, probe, and CLI parity`)
- GREEN checkpoint: `11f8af4a` (`fix: resolve v0.95 problem store validation, probe diagnostics, and CLI parity`)

## Summary of defects fixed

1. Persisted `statement_details` (from `---` separator or explicit field, rejecting ambiguous dual input) in `record_problem_statement`, included it in `compute_statement_digest` only when present (keeping legacy two-key digests unchanged), and preserved it in exported `statement.json`.
2. Expanded `import_fulltext_file_with_options` prefix allowlist to `arxiv:`, `crossref:`, `datacite:`, `doi:`, `openalex:`, and `url:` (requiring a non-empty trimmed suffix).
3. Enforced captured full-text presence in both `record_reading` and `record_reading_batch` when `depth == "fulltext"` (`fulltext_capture_missing`), while adding `metadata_only` to `READING_DEPTHS` and preserving read compatibility on stored records.
4. Returned `CoreError::Http` without mutating `.exactory/store-v2.json` when `acquire_work` finishes with a non-200 HTTP status (retaining the Crossref 404 to DataCite fallback).
5. Defaulted `init_problem_workspace` to `exactory-problem-review-v6` and stamped `protocol`, `review_protocol`, and `first_question_contract` on v6 strategy packets, while retaining explicit `exactory-problem-review-v5` and pre-existing legacy records.
6. Stripped `notes`, `disposition`, `potential`, `readiness`, and `expected_tie` from candidates projected into blind `slate` review packets.
7. Unified problem evidence validation across candidate, assessment, post-fact, form-outcome, and value replacement entries, accepted `accounts.relations[].relation` alongside legacy `kind` (rejecting conflicts), and accepted `replacement[].evidence_ids` referencing admissible account entries.
8. Added `StoreSnapshot::find_latest_record` ordered by reverse event history (checked against live records) and reused it in `problem.rs`, `openness.rs`, `research.rs`, and `package.rs`.
9. Defaulted omitted or null `literature_search.gaps` to `[]` while still rejecting non-array types.
10. Added `AgentError::SubprocessFailed` reporting `exit code <N>` instead of `provider HTTP <N>`, extracting structured JSONL errors, prioritizing diagnostic lines across stderr and stdout, and redacting inline secrets (`Bearer`, `sk-`, `exk_`, and known API key assignments).
11. Added read-only `--preview` support to `exactory problem openness-export` (via `export_openness_packet_with_options`) allowing omitted `assignment_id` and `reviewer_id` without writing CAS artifacts under `.exactory/`.
12. Restored embedded `exactory research example <OPERATION>` and `--list` backed by `docs/research-cli-examples.json` (callable without a workspace), completed `exactory-research` multicall forwarding for all `review` subcommands plus `value-review` and `export --kind ...`, and added `--live` aliases on `review probe` and `review run`.
13. Extended `exactory doctor` to report `auth_checked` and `check_mode` (`presence_only` by default), with opt-in `--check-auth` running bounded non-secret probes against OpenAI/Anthropic `/v1/models`, `claude auth status --json`, and `codex login status`.
14. Clarified the two non-blocking `check_math_page` offline CSS warnings so skipped linked-stylesheet retrieval and offline parser-subset limits are not phrased as hidden content on the live site.
15. Documented Antigravity blind-review credential requirements and `agy` isolation gaps, legacy-to-native CLI mapping, export bundle layout, `fulltext_capture` artifact paths, and schema alignment in `antigravity/README.md` and `skills/math-conjecturer/SKILL.md`.

## Test specification

| # | Behavior verified | Test target | Result |
| --- | --- | --- | --- |
| 1 | `statement_details` round-trip, digest compatibility, conflict guard, and export | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 2 | `import_fulltext_file` accepts canonical `arxiv:`, `crossref:`, `datacite:`, `doi:`, `openalex:`, `url:` prefixes and rejects empty/unknown IDs | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 3 | `record_reading` and `record_reading_batch` reject `depth: "fulltext"` without capture, allow `metadata_only`, and pass after import | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 4 | `record_literature_search` defaults omitted `gaps` to `[]` and rejects non-arrays | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 5 | `acquire_work` fails with `CoreError::Http` on non-200 responses without mutating the store | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 6 | `init_problem_workspace` defaults to v6 (keeping v5 opt-in) and blind `slate` packet omits author self-grade keys | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 7 | Unified problem evidence kinds, `relations[].relation` and `kind` conflict guard, `replacement[].evidence_ids`, and revision-order `problem_value` export (`val-10` after `val-2`) | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 8 | Offline CSS warnings explain skipped stylesheet retrieval and parser-subset limits without `"unsupported or hiding CSS"` | `exactory-core/tests/v095_problem_store_parity.rs` | RED -> PASS |
| 9 | Subprocess failures report `exit code <N>`, surface quota line past a 3,000-byte warning preamble, read stdout when stderr is empty, and redact inline tokens | `exactory-agent/tests/subprocess_diagnostics.rs` | RED -> PASS |
| 10 | `doctor` default `presence_only` output and `--check-auth` non-secret diagnostics against mock OpenAI (401) and Anthropic (200) | `exactory-cli/tests/v095_cli_parity.rs` | RED -> PASS |
| 11 | `research example <OP>`, `--list`, `exactory-research` multicall aliases, and `--live` alias on `review probe` | `exactory-cli/tests/v095_cli_parity.rs` | RED -> PASS |
| 12 | `problem openness-export --preview` renders packet without `assignment_id` or CAS writes while non-preview still fails | `exactory-cli/tests/v095_cli_parity.rs` | RED -> PASS |
| 13 | Full workspace backward compatibility | `cargo test --workspace --locked` | PASS |
| 14 | Live v2 workspace replay checks (`202612091814-sqrt-product-irrationality-threshold`, `202612091732-residual-fuglede-kadison-determinants`) | `target/release/exactory research record-check` | Recorded in PR body |

## Known gaps and deferred work

- Adding an isolated Gemini API or local `agy` blind-review adapter depends on an owner product decision defining acceptable isolation and attestation guarantees matching `EXCLUDED_SOURCES`.
- Full Rust CI on Linux (`ubuntu-24.04`) runs on GitHub Actions once the pull request is opened.
- Astra 6 (`gpt-6-astra` at `xhigh`) design review is deferred while Codex usage quota is exhausted until 2026-12-11.
