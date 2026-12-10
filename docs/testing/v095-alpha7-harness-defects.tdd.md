# TDD Evidence Report: v0.95.0-alpha.7 Harness Defect Batch

## Source records

Derived from the nine open `exactory 0.95.0-alpha.6` records under `misc/harness-improvement/` on 2026-12-10:

- `20261210084041-v095-alpha6-provider-utf8-panic-and-cli-drift`
- `20261210091356-v095-alpha6-crossref-author-mismatch-export-dedup-and-form-outcome`
- `20261210091844-v095-alpha6-pdf-import-null-utf8-panic-and-cli-parity`
- `20261210093133-v095-alpha6-arxiv-crossref-title-mismatch-and-value-errors`
- `20261210093417-v095-alpha6-openness-value-lookup-and-slate-drift`
- `20261210094308-v095-alpha6-assessment-check-flag-and-export-citations`
- `20261210094756-v095-alpha6-math-conjecturer-defects`
- `20261210100331-v095-alpha6-codex-probe-utf8-panic-and-export-citation-drift`
- `20261210100335-v095-alpha6-math-conjecturer-defects`

(`20261209234200-v095-probe-provider-routing-and-example-schema-drift` was already resolved in PR `#186` and PR `#187`.)

## Checkpoints

- RED commit: `652c8de4` (`test: add failing regression tests for v0.95.0-alpha.7 harness defects`)
- GREEN commit: `b5c66924` (`fix(core,agent,cli): resolve nine v0.95.0-alpha.6 math-conjecturer harness records`)

## RED and GREEN summary

| Target | RED result (`652c8de4`) | GREEN result (`b5c66924`) |
| --- | --- | --- |
| `crates/exactory-agent/tests/v095_alpha7_provider.rs` (4 tests) | Compile-time RED (`E0432`: missing `resolve_requested_provider_for_route`) | PASS (4/4) |
| `crates/exactory-core/tests/v095_alpha7_citations_pdf.rs` (13 tests) | Compile-time RED (`E0560`: missing `LookupOptions.cache_path`) | PASS (13/13; real `/opt/homebrew/bin/pdftotext` verified with `--nocapture`) |
| `crates/exactory-core/tests/v095_alpha7_problem_openness.rs` (8 tests) | Runtime RED (0 passed, 8 failed) | PASS (8/8) |
| `crates/exactory-core/tests/v095_alpha7_market_429.rs` (4 tests) | Runtime RED (1 baseline 500 passed, 3 failed) | PASS (4/4) |
| `crates/exactory-cli/tests/v095_alpha7_cli.rs` (10 tests) | Runtime RED (0 passed, 10 failed) | PASS (10/10) |
| Full workspace (`cargo test --workspace --locked`) | Not run on RED | PASS (`216 passed; 0 failed; 0 ignored`) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Not run on RED | PASS (0 warnings) |
| Inline suppression check (`grep -rn '#[allow(' crates/`) | Not run on RED | PASS (0 matches) |

## Refactor before GREEN commit

Extracted `try_match_doi_without_articles` in `crates/exactory-core/src/check.rs` so positive-cache replay and live DOI resolution apply the same article-ignoring fallback rule. Re-ran `cargo fmt --all`, `cargo clippy -p exactory-core --all-targets --locked -- -D warnings`, and `cargo test -p exactory-core --locked --test check_wiremock --test v095_alpha7_citations_pdf` (15/15 passed) before committing `b5c66924`.

## Known gaps

- Searchable PDF text extraction in `imports_searchable_pdf_extracting_text_when_pdftotext_is_available` executes when `pdftotext` is present on `PATH` (verified here with `/opt/homebrew/bin/pdftotext`). Unextractable-PDF rejection and `--visual-inspection-required` opt-out run unconditionally on every host.
- Live networked provider probes for Codex and Claude remain blocked locally by account quota exhaustion and past-due subscription billing and are deferred to live release checks once access recovers.
- Coverage percentage (`cargo-llvm-cov`) was not measured in this run.
