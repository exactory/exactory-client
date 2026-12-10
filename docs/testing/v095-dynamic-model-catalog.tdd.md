# TDD Evidence Report: Dynamic Provider Model Catalog (`0.95.0-alpha.5`)

## Source plan

Journeys were derived directly from the authorized request on 2026-12-09 to eliminate retired hardcoded model lists in the standalone Rust CLI and move interactive model selection to live provider discovery with minimal current-generation fallbacks.

## User journeys

1. As a CLI user running `/model` against an `api-key` provider (`openai`, `anthropic`, `gemini`, `openrouter`, or `custom`), I see live models returned by my configured endpoint ordered newest first, with non-text utility entries and OpenRouter `:batch` variants filtered out unless that would remove every entry.
2. As a CLI user whose provider is unconfigured, returns an HTTP error (including echoed credentials), or returns empty or malformed JSON, I fall back cleanly to a minimal current-generation default with secrets redacted in the notice.
3. As a CLI user using `codex-cli` or `claude-cli`, interactive execution delegates to the installed CLI default when `default` is selected (omitting `--model`), while `claude-cli` also lists documented generation-free aliases (`default`, `best`, `fable`, `opus`, `sonnet`, `haiku`).
4. As a CLI user running connectivity probes against providers with large model catalog payloads (such as OpenRouter), `run_live_probe` stays `Connected` while reading only a bounded prefix.
5. As a CLI user with a per-provider `default_model` and no configured primary route, selecting or probing that provider honors the configured `default_model`.

## Task report

- **RED (`6749325d`)**: Added 11 integration tests in `crates/exactory-agent/tests/model_catalog.rs` covering defaults, retired ID exclusion, OpenAI/Anthropic/Gemini/Custom live discovery, 401 secret redaction, empty payload fallback, all-filtered retention, harness-exec CLI defaults, `--model` omission for `default`, and active custom model preservation.
  - Command: `cargo test -p exactory-agent --test model_catalog --locked`
  - Result: failed to compile (exit != 0) with `E0432` for unresolved `fetch_provider_models`, `ModelCatalog`, `ModelCatalogSource`, `DEFAULT_MODEL_LIST_TIMEOUT`, and `compose_model_picker_items`.
- **GREEN + polish (`fd61195f`)**: Implemented shared `prepare_http_models_request`, deadline-bounded `send_probe_get_capped` and `read_response_text_capped`, `fetch_provider_models`, `parse_provider_models_body`, `compare_ids_version_desc`, `compose_model_picker_items`, async interactive pickers with `max_length(15)`, session-scoped REPL tab completion updates, `build_cli_exec_args` omission of `--model default`, updated November 2026 fallback defaults, fixed `resolve_agent_settings` when `primary_from_routes` is `None`, and added 2 more tests in `crates/exactory-agent/tests/model_catalog.rs` (OpenRouter `:batch` filtering and oversized 200 probe response).
  - Commands:
    - `cargo fmt --all -- --check`
    - `grep -rn '#\[allow(' crates/` (0 matches)
    - `cargo clippy --workspace --all-targets --locked -- -D warnings`
    - `cargo test --workspace --locked`
  - Result: exited 0; 34 test targets, 144 passed, 0 failed, 0 ignored (including 13/13 in `model_catalog.rs` and 5/5 in `suite_capabilities.rs`).

## Test specification

| Test | Guarantee |
|---|---|
| `defaults_and_fallbacks_exclude_retired_generations` | Default models use current flagship IDs or `default`; no retired model literals remain in any `ProviderId::suggested_models()`. |
| `fetches_openai_models_sorted_newest_first_and_filters_utilities` | OpenAI `/v1/models` parses `data[].id`, deduplicates, drops utility IDs, and sorts by `created` descending. |
| `fetches_anthropic_models_with_headers_and_preserves_order` | Anthropic `/v1/models?limit=100` sends `x-api-key` and `anthropic-version` and preserves server newest-first order. |
| `fetches_gemini_models_strips_prefix_filters_utilities_and_orders_desc` | Gemini `/models` strips `models/`, drops utility prefixes, and orders numeric versions descending when `created` is zero. |
| `filters_openrouter_batch_variants_and_keeps_live_models` | OpenRouter `/models` excludes `:batch` entries while keeping live newest-first model IDs. |
| `fetches_custom_loopback_models_without_key_or_filtering` | Loopback `custom` `/models` requires no API key and leaves returned IDs unfiltered in endpoint order. |
| `falls_back_with_redacted_reason_on_http_auth_rejection` | HTTP 401 returns the minimal fallback default and redacts leaked credentials in the reason string. |
| `falls_back_on_empty_or_malformed_model_list` | Empty `data` array falls back to the minimal default. |
| `retains_unfiltered_ids_when_utility_filter_removes_every_entry` | Utility filter never collapses a non-empty response into an empty live list. |
| `live_http_probe_succeeds_when_models_body_exceeds_probe_prefix_cap` | HTTP probe returns `Connected` when a `200` body exceeds the 256 KiB probe read prefix cap. |
| `returns_cli_defaults_for_harness_exec_providers` | `codex-cli` returns `["default"]` and `claude-cli` returns documented generation-free aliases under `ModelCatalogSource::CliDefaults`. |
| `omits_model_flag_when_cli_exec_uses_default` | `build_cli_exec_args` omits `--model` when given `default` and passes it for explicit IDs or aliases. |
| `prepends_active_custom_model_only_when_absent_from_catalog` | `compose_model_picker_items` inserts a non-listed active model at index 0 without duplicating listed IDs. |

## Deferred verification note

- `cargo-llvm-cov` percentage report was not run in this pass. Line coverage of the new behavior is exercised across the 13 wiremock and unit integration tests in `crates/exactory-agent/tests/model_catalog.rs`.
- Live authenticated `GET /v1/models` against `api.openai.com` was checked against `/Users/ryshiro/exactory/.env` (credential present, returned HTTP 401 `invalid_api_key`).
- Independent Astra 6 (`gpt-6-astra` at `xhigh`) review was not run here; note `docs/testing/v095-problem-store-cli-parity.tdd.md` records Codex usage quota exhaustion on this machine until 2026-12-11.
