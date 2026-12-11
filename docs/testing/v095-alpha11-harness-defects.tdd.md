# v0.95.0-alpha.11 harness defects: TDD evidence

RED checkpoint: commit `aa1ad154` added the tests below; all 13 failed at runtime for the intended reason before implementation (9 in `exactory-core`, 4 in `exactory-cli`). GREEN: all 13 pass on the release commit.

| Test | Records (`misc/harness-improvement/20261210…`) | Defect covered |
| --- | --- | --- |
| `live_query_enables_arxiv_crossref_and_openalex_with_unscreened_empty_verdict` | 203737 D4, 213218 D2, 213242 #2, 215754 D2, 220410 D4/D8, 220737 D2, 221346 #2, 222630 D4, 223357 D2/D6, 224647 D2 | Live query providers, `unscreened` zero-hit verdict, Hexagon warnings, refusal text |
| `live_query_populates_retry_after_on_429_and_retries_zero_delay` | 213242 T2, 223357 T3 | `Retry-After` on 429 |
| `acquire_returns_metadata_and_encoding_warnings_and_import_sets_version_id` | 213218 D6, 222214 F3.2, 222630 D7, 224647 D7 | Acquire metadata, encoding warnings, arXiv `version_id` |
| `reading_rejects_cross_work_inspection_link_and_read_batch_explains_root_shape` | 220410 D6, 220737 D4 | Inspection binding, read-batch root shape |
| `isolated_same_family_standing_scarcity_hint_and_multi_error_problem_value` | all D1/D5-type standing items, 220737 D5.2/D5.3, 223357 D4.4, 215754 D4.3 | `isolated_same_family`, rollup, scarcity hint, multi-error, forge rejection |
| `citation_metadata_overlays_export_and_lookup_warns_on_mojibake` | 213218 D6, 231206 #3 | Citation-metadata overlay, lookup warnings |
| `openness_supports_whitespace_normalization_and_explicit_coverage_note` | 215754 D5, 220410 D4, 221524 D3, 222214 F3.3 | Openness binding |
| `examples_include_expected_aliases_and_v7_fields` | 213218 D3/D5/D7b, 213242 3a, 220410 D2/D3, 220737 D3, 221346 3.3, 221524 D2, 222214 F2, 222630 D3, 223357 D3/D5, 224647 D3/D4, 231206 #5 | Example drift |
| `prepare_math_receipt_reuses_rejected_rate_limited_only` | 222214 F5/T6 | Receipt reuse after 429 |
| `research_query_list_providers_and_check_mode_for_arxiv` (CLI) | 221346 #2, 215754 T2 | `--list-providers`, `--check` |
| `problem_openness_file_check_openness_export_preview_and_citation_metadata_cli` (CLI) | 231206 #3/#4, 220410 D9, 221346 3.2 | `openness --file/--check`, spec-less preview, `citation-metadata` CLI |
| `post_problem_rejects_non_arxiv_zenodo_paper_and_supports_preflight_only` (CLI) | 221346 4.1, 223357 D7 | `--paper` validation, `--preflight-only` |
| `help_texts_math_search_help_example_alias_and_antigravity_readme_stay_synced` (CLI) | 203737 D2/D3/D5, 220410 D1, 221346 3.1/4.3, 221524 D5 | Help text, `math search help`, README adapter and flag parity |

Existing tests changed to the new contract: `sources.rs` provider unit test (four live providers), `v095_alpha10_wave_a3.rs` unsupported-provider case (`pubmed` instead of `arxiv`).
