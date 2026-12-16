# Changelog

Each version has a full release note in [docs/releases](docs/releases/). The
newest version comes first.

Version [0.95.1](docs/releases/0.95.1.md) fixes the three harness improvement records filed against `0.95.0` across six abstracted defect classes and their sibling sites. It enables `serde_json`'s `float_roundtrip` feature so floating-point values preserve exact IEEE-754 bits and event digests across reloads (repairing the event 73 digest mismatch without modifying stored bytes), locks `ResearchStore::open(..., true)` and `lab init` / `draft init` (`.exactory/workspace-init.lock`) before initial store creation while making `ensure_private_dir` race-safe, and rejects non-finite or out-of-range timeouts and `loop_target` values across `lab.rs`, `check.rs`, and `execution.rs`; exposes all 25 `ai-science` lifecycle subcommands plus `reconcile-run` on `exactory research` with domain validation (routing `cycle`, `cycle-plan`, `checkpoint`, `publication-bundle`, and `select-bundle` through typed writers), keeps objective gate `ready` separate from recorded overrides while unifying managed observation verification across `has_successful_observation` and `is_managed_execution_successful` (requiring four-way linkage across `cycle`, `execution_admission`, `execution`, and `execution_observation`, with explicit `legacy_v1` historical compatibility and exclusion of unverified historical terminal recoveries marked `unverified_historical_recovery` or `authenticated_completion: false`) and enforcing one unified positive evidence signal validator across `cycle_assessment.result`, `validity_checks`, and imported `execution_result` records (recognizing declared scientific measurement keys or a typed finite-numeric `metrics` object rather than unrelated numeric metadata, resolving structured `{statement, evidence}` references against live snapshot records and non-sealed CAS artifacts with `execution_id` consistency checks, rejecting present-but-null flags, indeterminate statuses, and contradictory failure flags across all three representations, and permitting unresolved `status: "pending"` checkpoints without readiness credit), validated `publication_bundle` and active `bundle_selection` records, and workspace-confined `context/` instruction files on `gate-override`, refuses untrusted `gate-auto-pass` requests, hardens `research admit`/`bind-run`/`lab run`/`lab probe`/Colab execution/`reconcile-run` with immutable typed admissions rejecting unbindable commands, non-hex `plan_digest`, digestless `research/sources/` CAS inputs, sealed probe artifacts under `research/sources/sealed` (`artifact_sealed`, enforced uniformly through shared cwd-resolved non-sealed file readers across `ArtifactStore::put_file`, `record_local_artifact_with_options`, `import_fulltext_file_with_options`, `draft.rs`, admission, binding, launch staging, Colab, and exploratory probes including CLI relative paths from subdirectories), contradictory duplicate fields, and invalid `inputs`/`seed`, enforcing top-level admitted `script` and `backend` even without `command`, path-first plus digest-only exact-once input matching, `cycle_plan` ownership and `admissions` membership checks (including admission-membership-only plans when resolving plans or freezing preplan probes), canonical preplan probe identifier validation, staged input path forwarding (`inputs/0/<name>`, ...), verified and hashed `read_outputs` (`probe_read_output_missing`), and serialized `cycle_plan` rechecking inside `probe.launch` (`preplan_cycle_frozen`), exact raw-byte extra-argument forwarding, shared pairwise Unicode NFC + `to_lowercase()` combined-namespace collision checks, verified Colab script membership, `worker.job_sha256` and `admission_id` matching, and exclusive `_work` directory reservation before `STARTED`, and mandatory `missing_outputs` accounting across both local and Colab runners (`layout_version: 2`, keeping nested `experiment/experiment/...` paths intact), lexical replay normalization so completed runs (including committed historical non-local receipts) replay cleanly before local-backend checks or script deletion, genuine `0.95.0` execution-store compatibility for 2-field `execution.observe` receipts (verifying original committed `execution.prelaunch` and `execution.observe` event `binding_digest`, `program_sha256`, and `cycle_id` against the current binding) and interrupted `0.95.0` terminal recovery (reproducing exact `0.95.0` stdout-first/fallback-second/explicit-third metric semantics while marking unanchored recoveries `unverified_historical_recovery` and keeping conservative refusal when ownership is absent), race-safe workspace-confined `research/runs` creation and pre-gate exclusive `stdout`/`stderr` log file handles (`0o600`), process-group descendant termination, sticky `tokio::sync::watch` stream overflow notification, and cooperative stream-drain cancellation preserving accumulated bytes with `stream_drain_incomplete: true`, streaming SHA-256 and inode integrity verification of pumped log files across local runs, Colab jobs, and exploratory probes (`execution_log_tampered`), a supervised POSIX stdin-gated launch handshake recording `launch_supervision` (`posix_stdin_gate` vs `direct_spawn`) on `execution_prelaunch` and persisting generation-bound `spawn.json` and durable store `execution.spawn` (`child_pid`, `child_start_time`) before releasing `"GO\n"`, authoritative durable process identity during recovery (sharing `classify_reconcile_recovery` across preview and mutation so unsealed terminal files never mask conservative `"spawned"` classification, restricting pre-spawn `"staged"` classification strictly to `protocol_version >= 2` with explicit `launch_supervision == "posix_stdin_gate"`, verifying existing confined run directory chains without creating directories, verifying all unsealed expected output paths remain absent on disk, publishing reconstructed terminal/summary files atomically via Unix directory-descriptor capability confinement with `rustix::fs` `openat`/`linkat`/`unlinkat`/`statat`/`fsync`, open staged temp descriptor identity and `0o400` verification before `linkat`, post-link `O_NOFOLLOW` descriptor identity and exact published-bytes verification, canonical JSON without trailing newline, and immediate failure on replaced or disappearing directories or temp files), generation-bound liveness checks before inspecting terminal files with refusal of `confirm_terminated` when process ownership is unestablished (`execution_ownership_unestablished`), mandatory `terminal_sealed` + store-pinned CAS `terminal_receipt` for all `protocol_version: 2` terminal recovery, and non-creating read-only `reconcile-run --check` previews, extends non-mutating `--check` across `research init`/`artifact`/`bind-run`/`gate-override`/`manuscript-review`/`reconcile-run`, `problem init`, and file-mode `review probe`/`run`, enforces `origin: "imported"` on file-mode review writers, requires full canonical `native_packet` payloads plus versioned `subject_envelope` (`schema_version: 2`, `objective_id`, `contract_digest`, `target_id`, `packet_sha256`/`checkpoint_sha256`) on native math review assignments and strict referee outputs (blocking cross-contract checkpoint replay), enforces transitive formal standing (`receipt_sha256` on `verified_step_evidence`), assumption-context containment (`AuxiliaryClaim.assumption_ids`, `dependency_assumption_leak`), and live `native_acceptance_review` full blind-packet/subject-envelope attestation revalidation via `resolve_review_attestation_in_snapshot` uniformly across direct acceptance and whole-attempt citations in `problem_v7` with live readiness, post-decision, and ordinary-export revalidation of stored auxiliary claims (`problem_auxiliary_claims_stale`), live solver resolution recomputation via `native_attempt_current` (`problem_attempt_resolved`), complete solver and literature `outcomes` schema decoding (`outcomes_invalid` / `problem_attempt_evidence_missing`), strict rejection of present-but-null `claim_id`/`auxiliary_claim_id`/decision/support aliases across all review entries before filtering, and repairs `exactory-research` multicall forwarding for `problem-citation-metadata`, `problem-forming`, `problem-form-outcome`, and `problem-stage-claim-links`; unifies `.exactory/` write protection inside `evaluate_attack_files_gate` (protecting `verification-receipt.json` and `axioms-check.stdout`, requiring exact canonical trusted executable identity and effective-credentials-aware POSIX executable `PATH` resolution via `/bin/test -x` across both harness executables and trusted system commands, failing closed on ambiguous resolution, unresolved bare names, or symlinks to unrelated same-directory binaries, and blocking unknown non-file payloads, unmanaged interpreters referencing protected paths, command-local environment poisoning, and unquoted zsh `e:` glob qualifiers), allows trusted read-only version probes, plain listing globs, and null/fd redirects (`2>/dev/null`, `>&1`) in managed roots, and leaves ordinary `work/` scripts outside `attack/` unblocked; lifts native and managed `math-solver` nesting from depth 1 to acyclic multi-level trees (up to depth 32) with symlink-safe directory scanning, `finish_attack`/`admit` serialization under `.search/tree.lock` with `hierarchy_conflict` detection, recoverable `tree.json`-first projections (including cross-tree-safe `focus` retry handling), a shared read-only completion validator across `finish_attack`, `compute_attack_status`, `search reconcile`, and `search audit`, authentic step verification receipts (`verification-receipt.json`, `axioms-check.stdout`, Lean stdout re-parsing, TOCTOU input checks, strict `exit_code == 0` on passing certificate steps), assumption-context containment (`provider_assumptions ⊆ consumer_assumptions`, `dependency_assumption_leak`), one authoritative conflict-aware and policy-aware `policy_version: 2` proof-witness solver computing `effective = max(inherited, local_obligation, acceptance_standard)` uniformly across explicit dependencies and propagating `resolve_route_effective_policy` from reduction acceptances into premises before policy checks and recursion (preferring stricter verified standards so `accept`, `complete`, `audit`, `deliver-closure`, and `deliver-attempt` consume the exact same effective policy map) and shared active-closure validator (`validate_active_closure_witness`) exporting authoritative `root_resolution_eligible`, `dependency_ids`, `witness_eligible`, `checkpoint_sha256`, and `attestation_output_digest` on v2 `deliver-attempt` summaries and full review binding metadata in `native_acceptance_review.review`, sharing `parse_referee_envelope_object` across workspace-attested and isolated referee artifacts, enforcing current closure-candidate packet freshness at `complete` (`closure_review_stale`), invalidating active closures on any contributing authorization change, committing `deliver-closure` and `deliver-attempt` atomically against one pinned destination snapshot via `store.mutate_with_revision` with bounded `stale_revision` retry, enforcing non-empty journals starting with a unique `init` event, deterministic `payload.result` verification (including `interpret`) and unconditional `deliver-closure`/`deliver-attempt` digest and destination verification across both v1 and v2, checked arithmetic on `begin` counters, mandatory replay-reconstructed historical `reviewed_packet_sha256` auditing, and genuine `0.95.0` binary compatibility, first-class `math search handoff` with fail-closed SHA-256 artifact auditing, aligned `docs/research-cli.md` (including `reconcile-run`, `lab run`, Colab, v2 metric precedence, authoritative `root_resolution_eligible` Boolean precedence, and outcome error codes) and `skills/math-solver/SEARCH.md` delivery examples, `filesystem-audit:*` integrity IDs, and repeat-delivery request IDs, and side-effect-free `math search --check`; lifts global `--workspace-root` onto `exactory math` to resolve relative `--attack-root` paths while preserving ancestor store discovery and aligns `check lookup` / `check add` relative defaults against `--workspace`; restricts plugin auto-sync to strictly newer SemVer precedence (`cmp_precedence`) manifests (clearing `EXACTORY_INVOKED_AS`/`EXACTORY_PLUGIN_ROOT` during live `--version` probes, parsing both `exactory` and `exactory-<subcmd>` output, refusing to overwrite healthy unrecognized executables, backfilling `last_installed_sha256`, applying a 6-hour HTTP 404 cooldown, suppressing `ask` prompts on machine-readable commands, and keeping non-TTY/JSON stderr quiet); and adds verified `isolated-same-family:<id>` review support in native `math-solver` (with single-reviewer native math acceptances retaining `single_family_degraded` standing unless backed by an eligible multi-family panel) and across both `research manuscript-review` and `research scoped-review`, while keeping `antigravity_cli_v1` unregistered until `agy --print` exposes zero-tool and instruction-exclusion flags.

Version [0.95.0](docs/releases/0.95.0.md) is the first stable release of the standalone native Rust `exactory` CLI and the shared Rust plugin adapters for Claude Code, Codex, and Antigravity. It promotes the code of `0.95.0-alpha.11` without code changes and follows the stable release `0.94.2`; the note summarizes the prereleases `0.95.0-alpha.1` through `0.95.0-alpha.11`.

Version [0.95.0-alpha.11](docs/releases/0.95.0-alpha.11.md) fixes the thirteen harness improvement records filed against `0.95.0-alpha.10` on 2026-12-10. It adds `PerformerIndependence::IsolatedSameFamily` so isolated same-family subagent audits report `auxiliary_claim_standing: "single_family_degraded"` (with `problem_auxiliary_claim_single_family_only` once three verified live families exist, and `cross_family_attested` requiring `independent_route`) while keeping `antigravity_cli_v1` unregistered; enables live `research query` for `arxiv`, `crossref`, and `openalex` with `--list-providers`, `--check`, `--query`, `unscreened` zero-hit verdicts, Hexagon literal-match and length warnings, and `Retry-After` handling; rejects cross-work `inspections[].link` bindings in `research read` and explains the `read-batch` root shape; returns title, authors, category, and encoding warnings from `research acquire`, records `version_id` on every `import-fulltext`, warns on `U+FFFD` and mojibake in `check lookup`, and exposes `problem citation-metadata` with export overlay; collects all `problem value` errors, explains scarcity and openness binding failures, accepts whitespace-normalized or `coverage_note` openness bindings, adds `problem openness --file/--check`, spec-less `openness-export --preview`, `post-problem --paper` validation and `--preflight-only`, reuse of `rejected_rate_limited` receipts, and `math search help`; and synchronizes examples, `antigravity/README.md`, `skills/math-conjecturer/SKILL.md`, and `skills/math-solver/SEARCH.md`.

Version [0.95.0-alpha.10](docs/releases/0.95.0-alpha.10.md) delivers Wave A3 of the `math-conjecturer` outreach-feedback harness improvements on top of `0.95.0-alpha.9`. It introduces `exactory_core::problem_v7` (re-exported through `exactory_core::problem`) defining `PROBLEM_REVIEW_PROTOCOL_V7` (`"exactory-problem-review-v7"`), `PROBLEM_CHECKS_V7` (adding `"problem_auxiliary_claims"`), `RUBRIC_CONTRACTS_V7`, single-owner typed `AuxiliaryClaim` DTOs (using `ArtifactRef`'s exact `sha256`, `path`, `size`, and `media_type` keys on `ClaimRef::CasArtifact`, `VerificationStanding` via `From<IndependenceStanding>`, `compute_audit_outcome`, strict `FormallyChecked` per-acceptance verification checked against `native_attempt_current` and parent guards, and `ExternalFulltext` restricted to `external_theorem`), four-field `ClassicalContrast` written to sibling export file `classical-contrast.md` with checksum recorded in `manifest.json` while keeping `statement.md` byte-identical to `problem_statement`, offline omission of `public-claim-links.json` paired with `exactory problem stage-claim-links` (exempted as an optional regular sidecar in `verify_problem_export_dir`, supporting `--out` and bounded same-origin `--verify-remote-raw`) and `exactory post-problem --claim-links` (exhaustively validating every publication mode and matching commit-pinned GitHub locators); switches the default `init_problem_workspace` protocol to `exactory-problem-review-v7` while keeping `v5` and `v6` explicitly selectable via `review_protocol`; adds `v7` selection-rubric validation (`value.area_sparsity_baseline` on `bar` reviews, `scarcity_ground` on `problem_value`, descriptive non-blocking `grades.naturalness` `0..=3` on assessments and `result` reviews, descriptive non-blocking `community_size` `{ band, basis }`, optional `origin_mode`, candidate-keyed `value.first_question` matching the exact slate partition, explicit `forming_call_ids` scoping `manifest.forming_evidence.digests`, bijective `accounts.replacement[]` coverage over `accounts.refuted_conjectures[]` and refuted `expected_statement` forms with evidence enforcement even when `refuted_conjectures` is empty, shared chronological `collect_latest_form_outcomes`, and `scientific_context.rubric_contracts` plus `refuted_predecessor_ids` on `v7` packets); enforces default `cross_family_attested` readiness on `v7` once at least three distinct known non-retired model families pass live route probes (requiring inline `degraded_reason` plus non-superseded `failed_probe_ids` covering remaining alternate verified families or full-coverage `author_overlap_note` on `problem_decision`); enables `hexagon.allows_live_query = true` with UTF-8 50-byte `validate_filter_byte_limits` (covering both `/api/v1/works` filters and `/api/query` `search_query` terms with Atom quote escaping and injection hardening), instance-scoped `SourceQueryClient` with zero module-level mutable state, loopback-restricted `base_url_override`, `exactory research query` (deferring store creation until HTTP `200` succeeds, archiving raw bytes in CAS, and recording `cli_captured` provenance with valid `coverage` and unscreened dispositions while rejecting unvalidated capture metadata on external `caller_supplied` writes), and `openness_minimum` schema version `3` (`DOMAIN_OPENNESS_PROFILES` requiring `"mathematics"` on problem workspaces, admitting `"zbmath"` for caller-supplied `registry`, retaining `schema_version: 2` reads and export default, and supporting typed `beta_venue_unavailable` deferrals backed by stored failed `source` records that block default `supported_open` and emit `beta_venue_deferred` plus `openness_beta_venue_recheck_required`); and synchronizes embedded review prompts, `docs/research-cli.md`, seven `v7`/schema-v3 keys in `docs/research-cli-examples.json`, and `skills/math-conjecturer/SKILL.md`.

Version [0.95.0-alpha.9](docs/releases/0.95.0-alpha.9.md) delivers Wave A2 of the `math-conjecturer` outreach-feedback harness improvements on top of `0.95.0-alpha.8`. It adds `exactory_core::sources` (`SCHOLARLY_SOURCES` covering `arxiv`, `hexagon`, `crossref`, `datacite`, `doi`, `openalex`, and `pubmed` with `allows_fulltext_import: false` on `pubmed`), unifying the duplicated Atom XML parsers (using `quick_xml::NsReader` with namespace validation, keep-first leaf buffering without sibling concatenation, CDATA and entity decoding, UTF-8 BOM handling, and `opensearch:totalResults`), version-suffix stripping (`strip_version_suffix`), URL bare-ID extraction (`extract_source_url_bare_id`), and Atom query URL construction across `acquisition.rs`, `check.rs`, `cohort.rs`, `problem.rs`, `validation.rs`, and `gates.rs`; isolates `arxiv:` and `hexagon:` namespaces across BibTeX parsing (`extract_entry_arxiv_id` and `extract_entry_hexagon_id`), `check lookup --refs-json` (`hexagonId`), exported `citation-refs.json`, registry-prefixed citation cache keys, cross-source prose auto-matching, and export deduplication; switches `check.rs` outbound HTTP requests onto `http_guard::build_no_redirect_client` and `http_guard::send_same_origin_request` (propagating `CoreError::RefusedRedirect` without retrying, matching requested Atom entry IDs strictly, and reporting malformed HTTP `200` Atom bodies as `network_error`); adds `exactory research acquire --provider hexagon` (with redundant prefix stripping, foreign-prefix rejection, and pre-mutation `source_not_found` errors on zero-entry HTTP `200` Atom feeds for both arXiv and Hexagon); updates `research.rs` capture version-alias matching to isolate registries while matching versioned `hexagon:` records, removes the redundant `quick_xml` root check so UTF-8 BOM feeds work, hardens `record_availability` HTTP `200` absence proofs for empty-200 Atom sources to prevent non-Atom provider bypasses and require target-bound captured responses (`requested_identifier` or `id_list`), and extends `record_literature_search` with optional `registry` (`SCHOLARLY_SOURCES` or `"other"`) and `provenance` (default `"caller_supplied"`, rejecting external `"cli_captured"` while preserving idempotent replay of committed legacy records); formats valid `hexagon:` works as persistent `https://hexagonmath.org/abs/<id>` locators outside `url_only` / `is_https_only` checks while emitting `hexagonId` (and never `arxivId`) in `citation-refs.json`; and updates `cli.rs` help summaries for `Hexagon` and `hexagonId`.

Version [0.95.0-alpha.8](docs/releases/0.95.0-alpha.8.md) delivers Wave A1 of the `math-conjecturer` outreach-feedback harness improvements on top of `0.95.0-alpha.7`. It replaces the string-only adapter list with typed `REVIEW_ADAPTER_SPECS` (adding `gemini_openai_compat` while keeping `antigravity_cli_v1` excluded), `IsolationAssuranceTier`, `SourceExclusionMode`, `RetentionControl`, `ObservedRequest`, and `ContextEvidence`; adds fail-closed `generate_isolated_review_turn` returning observed serialized wire bytes and retention metadata (sending top-level `"store": false` on `OpenAiProvider` isolated calls without changing interactive chat, reporting `StatelessByProtocol` on `AnthropicProvider` and `UnsupportedByWire` with retention notes on Gemini, disabling HTTP redirects and ambient environment/proxy overrides on pinned isolated review clients, enforcing `validate_route_binary_path` with `thinking_level` forwarding on CLI routes, checking Codex CLI output for `excluded_controls`, and recording verified `exclusion_matrix` and `observed_request` in probes and runs); tightens `classify_probe_status`, `is_context_evidence_verified`, `validate_written_context_evidence`, `validate_written_observed_request`, route-level `contamination` context-event latching, `leaked_excluded_tokens` persistence, and mandatory `context_evidence` on `review_output_correction` while preserving narrow legacy pre-tier replay; introduces `ModelLineage`, `IndependenceStanding`, `PanelIndependence`, optional `authoring_provenance` on `problem_statement` (stripped before `compute_statement_digest`) and `problem_attempt`, cross-attempt unioned author provenance, and unconditional `reviewer_id != author_id` assignment enforcement; embeds per-role review prompt templates under `crates/exactory-core/prompts/review/` splicing `RUBRIC_GROUNDS` and `ADJUDICATION_DISPOSITIONS` with `prompt_template_id` and `prompt_template_sha256` logging; updates `evaluate_problem_reviews` to select active `bar` and `result` reviews by snapshot event insertion order (`select_active_stage_reviews`), require valid top-level `grades` on `v6` `result` reviews, emit `independence_standing`, `is_author_family_disjoint`, and `source_kind` in `readiness.json` (and standing/disjointness in `manifest.json`, including early returns), unconditionally validate non-null `accounts.replacement[].evidence_ids`, reject shallow empty and invisible-format external evidence on `problem post-external`, and validate 40-character lowercase hex commit-pinned proof GitHub URLs (`--proof` on `link-problem-github` and `--proof-github-link` sharing the 10-link cap on `post-problem`); hardens `math_search` with mandatory non-symlink `axioms-check.lean` before `lake build` (with post-run digest re-check, multiline Lean 4 `#print axioms` parsing, primed identifier support, pipe draining with stdout/stderr truncation checks, and stderr error gating), strict workspace `AttestationResolver` verification aligned with `assess_assignment_state` and explicit checkpoint/target binding, explicit erroring on missing workspace stores, confined step-evidence validation rejecting traversal, symlinks, duplicate `step_dir`, unreferenced pointers, unknown kinds, and contradictory Lean records, read-only `math search audit`, separation of `delivery_integrity_id` from `attestation_id`, separate event `payload.admission` keeping `digest(payload.spec) == payload.spec_digest`, refusal of `local_unattested_review` at delivery and `record_problem_attempt`, and top-level weakest-standing propagation from `native_attempt` to `problem_attempt`; aligns `docs/research-cli.md` and `skills/math-conjecturer/SKILL.md` (`+64` net lines); and adds offline round-trip coverage for the six carried-over `v6` example payloads plus Wave A1 integration tests.

Version [0.95.0-alpha.7](docs/releases/0.95.0-alpha.7.md) fixes the nine `math-conjecturer` harness improvement records filed against `0.95.0-alpha.6` on 2026-12-10. It removes the UTF-8 character-boundary panic in `redact_inline_secrets` and guards sibling string slices in `build_canary_nonce`, `ui.rs`, `cohort.rs`, and `problem.rs`; adds route-aware `--provider` resolution (`resolve_requested_provider_for_route`) so `--provider claude` matches `claude_cli_v1` routes and mismatches preserve the raw flag value; exits with code `0` on broken stdout pipes (`ErrorKind::BrokenPipe`) without a panic trace across `exactory-cli`; shares Crossref personal-author extraction and inline JATS/MathML title stripping (keeping raw CAS response bytes unchanged) between `research acquire` and `check lookup`; cross-checks `arxivId` and article-only title differences on DOI lookups with matching authors while marking empty-title entries as `incomplete`; rejects unknown `bibliography` keys in `check lookup --refs-json` with an `arxivId` hint and reports HTTP `429` title-search exhaustion as `rate_limited`; extracts UTF-8 text from searchable PDFs through `pdftotext` in `research import-fulltext` (rejecting unextractable PDFs without mutating the store unless `--visual-inspection-required` is set); normalizes versioned arXiv identifiers symmetrically on `problem export`, scopes attempt readings to the latest `problem_attempt` per statement, excludes prose-only strictly `out_of_scope` works, and deduplicates exported citations by lowercase DOI, arXiv base identifier, and normalized title with author-surname overlap; accepts verified `local_artifact` record references for `problem form-outcome` with `standing: "proved"` (recording `proof_basis: "local_artifact"`); indexes `accounts.answer.id` when `accounts.answer.status` is not `"none"`, explains `"none"` citations explicitly, and adds full JSON paths to `problem value` errors; clarifies `openness_statement_mismatch` diagnostics and returns unsearched formulations in `scientific_context.minimum_gaps` during `openness-export --preview --accept-gaps`; records `creation_http_status`, `retry_after_seconds`, and `submission_state` (`"rejected_rate_limited"` for `error: "rate_limited"`, `"outcome_unknown"` for ambiguous proxy `429` or `5xx` responses) in `post-problem` receipts and stderr output; adds `--file` and `--check` to `review budget`, `--file` fallback defaults to `review probe --execute` and `review run --execute`, uniform non-mutating `--check` with optional `--request-id` across JSON mutation commands (including `review stop` and `research import-fulltext`), `--workspace`, `--problem-export`, and `--cache-path` to `check lookup`, and `--workspace` to `doctor`; removes nine unexposed legacy keys from `docs/research-cli-examples.json`, registers canonical `problem-form-outcome` (keeping `form-outcome` as an alias), populates `forming`, `problem-value`, `problem-openness-export`, and `search` examples; and updates `skills/math-conjecturer/SKILL.md` and `docs/research-cli.md`.

Version [0.95.0-alpha.6](docs/releases/0.95.0-alpha.6.md) adds automatic self-updates for the native Rust `exactory` binary (`exactory_core::update`), three configurable update modes (`auto` by default, `ask` with `prompt` and `confirm` aliases, and `off` with `disabled`, `none`, and `manual` aliases) stored in `config.json` as `update_mode` and overridable with `EXACTORY_UPDATE_MODE`, background standalone updates that apply on the next start (in-process Tokio task for interactive `chat` and detached hidden `exactory update --background` for non-interactive subcommands), plugin manifest synchronization into `<plugin-root>/bin/exactory-native` on non-hook wrapper calls (leaving synchronous plugin hooks offline and state-free), explicit `exactory update` (`--check`, `--version`, `--plugin-bin`, `--yes`, and non-interactive `--json`) and `exactory config set-default --update-mode`, interactive REPL `/update` (with tab completion, session banner row, and one-time post-update notice), per-target version tracking and cooldown locks under the state directory, strict HTTPS GitHub release redirect filtering, `SHA256SUMS` verification before safe `tar.gz` extraction and atomic mode `0755` replacement, and the top-level `update` JSON field (`mode`, `executable_path`, and `shadow_paths`) in `exactory doctor`.

Version [0.95.0-alpha.5](docs/releases/0.95.0-alpha.5.md) replaces the retired hardcoded model lists in the interactive Rust CLI with live provider discovery (`fetch_provider_models`) for `api-key` providers (`openai`, `anthropic`, `gemini`, `openrouter`, and `custom`), delegates `codex-cli` and `claude-cli` interactive execution defaults to the installed CLI when `model` is `default`, updates `claude-cli` choices to documented generation-free aliases (`default`, `best`, `fable`, `opus`, `sonnet`, and `haiku`), refreshes offline fallback defaults to the current November 2026 flagship IDs (`gpt-6.2-astra`, `claude-fable-5-2`, `gemini-4-carbon`, and `openai/gpt-6.2-astra`), paginates interactive selection menus with `max_length(15)`, shares bounded HTTP response reading with a single deadline in `probe.rs` (preserving probe success on large model responses such as OpenRouter), updates REPL `/model` tab completion with session-fetched live models, and fixes `resolve_agent_settings` so per-provider `default_model` values apply when a provider override is supplied without a primary route.

Version [0.95.0-alpha.4](docs/releases/0.95.0-alpha.4.md) resolves the remaining gaps from harness improvement record `20261209234200-v095-probe-provider-routing-and-example-schema-drift`. It extends `redact_inline_secrets` to ellipsis-masked and bullet-masked API keys while keeping trailing periods, scrubs returned `AgentError` values in live review probes and runs, updates drifted `docs/research-cli-examples.json` templates (`read`, `search`, `forming`, `form-outcome`, `problem-candidate`, and `problem-value`) to match live `exactory-problem-review-v6` validators, lists accepted enum values on invalid search `dispositions` and candidate `source.kind` errors, shows accepted evidence shapes on inadmissible replacement and forming evidence rejections, attaches `statement_id` (plus `prior_attempt_statement_ids` for `problem_attempt_missing`) to statement-scoped problem readiness obligations, and links a unique matching verified `export_digest` from `final/problem/exports/` when `exactory problem post-external` omits both `export_digest` and `export_directory` (rejecting multiple distinct matches with `problem_export_ambiguous`).

Version [0.95.0-alpha.3](docs/releases/0.95.0-alpha.3.md) resolves the `math-conjecturer` runtime, export, validation, hook, and skill-parity defects recorded against `0.95.0-alpha.1`: routes `exactory review probe --execute` and `review run --execute` strictly from the stored `review_route` adapter, model, and HTTP endpoint; redacts inline and provider-masked API keys before emitting errors or storing `transport_error.message`; populates `provider`, `model`, and `request_digest` on `review_probe_invocation`; restricts unmanaged output-view shell guard denials to write targets (allowing read-only commands referencing `final/` or `intermediate/`, including `2>/dev/null || true`); requires `ready == true` on `exactory problem export --kind problem` and refuses `problem-override` bundles in `exactory problem posted`; emits post-ready Markdown files (`title.txt`, `statement.md`, `resolution-criteria.md`, `motivation.md`, `changes-if-resolved.md`, `current-state.md`), post-ready `citations.json`, `citation-bindings.json`, and `citation-refs.json` covering account reading references and acquired works cited in public prose; checks canonical `statement_digest` and adds `--check` dry-run mode on `exactory problem post-external` (while preserving readiness detection for legacy stored record-envelope digests); exposes `post` alongside `problem_post` in status and `next` output; classifies `gate: "bypassed"` posts as `"Statements were posted and the kind of at least one is unassessed"` in `exactory problem report`; deduplicates readiness obligations; normalizes `doi:` identifiers to matching `crossref:` work records and accepts legacy ISO-8859-1 TeX files in `exactory research import-fulltext`; restores 4-field `artifact` admissibility for `computation` and `result` evidence entries with indexed rejection errors in `accounts.replacement[]`; strips `doi:` locator prefixes in `parse_citations_json`; enforces append-time referential integrity for `forming_call` and `form_id` references on new `problem_candidate` and `form_outcome` writes; strips `nearest_statements` and `source` from blinded `slate` strategy packets; adds the `problem-attempt-literature` CLI example with aggregated literature attempt validation errors; warns on `literature_search` response query mismatches; and updates `skills/math-conjecturer/SKILL.md` to canonical `exactory problem` / `exactory review` / `exactory research` commands.

Version [0.95.0-alpha.2](docs/releases/0.95.0-alpha.2.md) follows prerelease `exactory--v0.95.0-alpha.1` and ships PRs `#182`, `#183`, and `#184`: problem store validation, subprocess CLI diagnostics, read-only openness packet preview, `exactory research example` parity, opt-in `exactory doctor --check-auth`, interactive suite configuration and `0o600` secret vault with live probes, thinking levels, approval modes, `Esc` and `q` back-navigation across interactive menus, explicit `api-key` versus `harness-exec` transport choice, and prioritized multi-route failover.

Version [0.94.1](docs/releases/0.94.1.md) pairs `bin/exactory post-problem` and `bin/exactory verify-problem` with the deployed `POST /api/v1/math-problems/preflight` KaTeX 0.18.4 endpoint (`exactory-math-render-preflight-v1`), persists atomic submission receipts keyed to the retained public ID for duplicate-free readback retries, and separates offline-unverifiable external or complex CSS cascade warnings (`css_visibility` and `css_warnings` under scope `submitted-content-and-ssr-html`) from hard SSR HTML, formula-parity, and explicit inline hiding failures.

Version [0.94.0](docs/releases/0.94.0.md) introduces the prospective first-question slate contract (`exactory-problem-review-v6` and documentary openness `finding_version: 3`), upgrades new result reviews to staged `exactory-independent-review-sources-v5` with early objection turns, refreshed-chain carry, and propagated bar delivery limits, adds concurrent foreground-write handling (`T501` / `US10`), speeds up core harness reads (`T503`), introduces bounded-memory fingerprinting (`bounded-compatibility-v1`, `T504`), splits thirteen slow test module families across the existing eight CI shards (`T505`), applies the reviewed skill and documentation texts, and refreshes capacity and stop-code inventories (`unreviewed_rows: {}`).

Version [0.93.3](docs/releases/0.93.3.md) adds twelve reviewed lanes covering request-measured capacity probe offers and state-preserving failed probes, named-gap basis quotations (`exactory-openness-gap-basis-v1`), whitespace-normalized excerpt matching (`exactory-review-text-normalization-v2`), single-string length corrections, `review_parts_v3` predecessor-slot refusal recovery, protocol-dispatched v4 slate packet authentication, result-review media diagnostics, issuing export retention across post recording, posted-chain closure projection, and 0.93.0 open items `D1` and `D3` to `D7`.

Version [0.93.2](docs/releases/0.93.2.md) merges twelve reviewed lanes covering full-text acquisition and redirect diagnostics, import and bundle warnings, second-round search guidance, edition-bound citation selection, contiguous interval unions within a single complete reading, citation-check closure, strict unverified disposition for unaudited Codex CLI declarations, writer evidence dispatch for forming probes, and 0.93.0 open items `D2`, `D8`, and `D10`.

Version [0.93.1](docs/releases/0.93.1.md) adds candidate-forming guidance for attacks on a stated open question to `skills/math-conjecturer/SKILL.md` (two-direction reductions with `exact_reduction`, statement form for objects introduced by a reduction, and checks by two counts) and adds the standalone text test `tests/test_math_conjecturer_skill_text.py`, following the PR #170 Antigravity CI fix. No runtime command or stored record changes.

Version [0.93.0](docs/releases/0.93.0.md) selects four new forms of a review: the session rules v4, the parts protocol v3, the final of protocol v7 in pages, and the math protocol v2. A stored chain keeps its form. A plan names a step only when the store takes it, and a capacity stop prints answers that the store takes. The release adds a search after a slate that selects nothing and repairs the Codex review routes. Each stored Codex route record is stale, and you must record the route again.

Version [0.92.1](docs/releases/0.92.1.md) repairs three areas that 0.92.0 left open. A Colab launcher reads the first reconciliation snapshot after `DONE` until its deadline, and a busy refusal of a reviewer call names its operation and its invocation. The render after a write builds the same files with fewer reads. Each member of a review packet has a field class, and the identity members of a packet stay in the frame. Two reviewer stubs that answer from the prompt alone drive the new forms of a review. No command selects these forms yet.

Version [0.92.0](docs/releases/0.92.0.md) repairs how the harness plans and starts reviewer calls. A plan names a route record that takes its command. A retired route record keeps the state of its latest probe that has an answer. A recorded page manifest verifies under the renderer profile that it recorded. A reviewer call reads the context of each turn at the time of the call, and it refuses with `review_context_unverified` or `review_context_contaminated` before it sends a request. A later openness chain keeps the readings of the units that did not change, under `exactory-openness-carried-selection-v3`. `next` names the bar assignment with a `scheduler` for two routes. The plugin now holds the session rules v4, the parts protocol v3, the math protocol v2 and a v7 final in pages. No command selects these forms yet.

Version [0.91.14](docs/releases/0.91.14.md) repairs two tests that failed in CI since 0.91.11. Two checksums of the transport inventory follow the source, and one test of the readiness gate patches the function that records an observation. No file of `research_harness` changes.

Version [0.91.13](docs/releases/0.91.13.md) ends one Python exception of `problem-value` and adds a command for the checks before a release. Entries of the accounts can cite each other, and a chain of more than approximately 1,000 entries ended with `RecursionError`. The walk of these references now keeps a stack of its own, so a chain of any length gets the result of a short one. `ci/must_pass.py` lists and runs the test modules that must pass before the pull request of a release: the modules that compare with frozen values or pin a fixture, and the test modules that the diff reaches. Release 0.91.8 was merged with a failing test that no list of the release held, and the command finds that test from the diff.

Version [0.91.12](docs/releases/0.91.12.md) keeps `exactory verify`, `exactory submit` and `exactory reconcile` from a second request while the step of an answer is pending. Such a command reads the task first. A verdict goes out only when the task shows its predecessor as the current verdict of the account, and `exactory reconcile --verdict-id` records an answer that no record holds. A pending submission continues its saved intent. A refused answer of a v7 reading turn names the member that failed and the values that the check compared, and the refusal notice of the replacement turn shows them. The receipt of a v7 assignment holds one forecast, over the inputs that remain. A guard of the test suite gives every test the same answer about the reviewer programs of the machine, and the new command `ci/unittest_shards.py run-modules` runs named test modules with that guard.

Version [0.91.11](docs/releases/0.91.11.md) lets a command record its finished work while other commands use the same store. The records of that work belong to a run, a managed deposit, submission or verdict, an acquisition, a cohort collection or a full-text job. They commit against the records that their writes read. Each record waits for a busy store, with at most 600 attempts that start within 600 seconds. A record that is still refused ends the command with `store_busy` and a message that says what is kept and which command goes on. The refusal of an answer of a remote step carries the members of the answer that the step needs. The same `exactory-lab run` command starts a claimed local run whose program never started. The release of a Colab job, the records before a reviewer program starts and the refusal of a reviewer output take the same wait. The command that owns a reviewer call records each transport process before the time limit of that process starts. As a result, the time of that record is outside the time limit of the reviewer. `review-series` runs a request again when the refusal of its output was not recorded. A command that repeats a committed request gets its receipt from a read, without a write lock. Each read and each commit of a command waits for the store for at most 600 seconds, where it was refused after 1 second. The acquisition commands admit their operation when the store is at `--expected-revision` or at a later revision. `exactory submit`, `exactory verify` and `exactory-draft deposit` without `--expected-revision` save the intent of their remote operation while other commands commit. A reviewer answer is examined again before a v7 openness chain, `problem-openness` or the openness gate builds on it. An answer that fails its check and has no refusal record is refused, and `review-series` plans the recorded `review-run` request again, which records the refusal. Earlier releases read such an answer as an examined one, and `problem-openness` recorded it as the finding. They are 0.91.0 to 0.91.10 for a v7 chain, and 0.90.0 to 0.91.10 for a problem openness review of one turn. Such a finding now shows as `problem_openness_stale`. No reviewer route becomes stale.

Version [0.91.10](docs/releases/0.91.10.md) corrects one test and changes no code of the harness. The test `tests.test_review_request_parity` compares the requests of reviewer calls with frozen values. Since 0.91.8 the default statement of the test fixtures is longer, so six cases of the test differed from the frozen values and failed in the CI of 0.91.8 and 0.91.9. The cases now build the statement that the frozen values hold.

Version [0.91.9](docs/releases/0.91.9.md) corrects how a new v7 openness chain reads a refusal of an earlier chain. Only `review_context_unverified` and `openness_reading_incomplete` make the selection carry fewer turns of that chain. Every other refusal ends the first assignment and its check with its code, and the plan of a stopped chain has that code. From 0.91.0 to 0.91.8, such a refusal made the new chain carry fewer turns, and no command reported it. The verification of a chain ends with the code of such a refusal. It ends with `claim_reassessment_required` when the records hold no history. Five views of the records now keep the history of the store. `status` builds two of them after a refused context check. The others belong to a route renewal, to the binding of capture selections and to a gate override. From 0.91.4 to 0.91.8, `status` and the condition check of a gate override reported a current finding as stale on such a view. For a person who changes the plugin source, a guard compares each call row of the packet registry with the source of its caller. `python3 -m ci.capacity_packet_inventory --write-call-rows` repairs the rows that the source determines. The note also corrects a statement of the note of 0.91.4 on the cost of a read. No reviewer route becomes stale.

Version [0.91.8](docs/releases/0.91.8.md) applies the rules of a problem post to the texts of a record when the record takes them. `problem-statement` examines the title, the statement, its details and the resolution criteria. `problem-value` examines the joined text of each of its three sections. A text that the post refuses is thus refused before the reviews, with `problem_statement_post_text_invalid` or `problem_value_post_text_invalid`. The rules have one definition, and `exactory post-problem` reads it too. `problem-value` also examines the members of every entry of the accounts before it reads the entry, so a payload with a wrong shape gets a refusal with a code. The code `problem_changes_if_resolved_length` of 0.91.6 no longer occurs.

Version [0.91.7](docs/releases/0.91.7.md) makes a refusal of the check `evidence.shape` name its refused entries and state the accepted forms of an evidence entry. The details of the refusal add `refused_indexes`, `refused_count` and `notice`, and the notice of a replacement carries them. The launcher and the worker of a probe commit each record against the records that its write reads. Each write waits for a busy store for at most 600 seconds. A capture does not record a refusal of the store as the outcome of the probe. When the store stays busy, `exactory-lab probe` is refused with `store_busy`, and its message says what the same command with the same `--id` does next. The ending of `review-series` shows each answer with the steps that its plan built. From 0.90.0 to 0.91.6, the answer "Keep this route" of a bar that stopped on `review_turn_failures_exhausted` began with the retirement of the route. Two skills state the order of the steps of a stale-route handoff, and the CI runs its general tests in eight shards. No reviewer route becomes stale.

Version [0.91.6](docs/releases/0.91.6.md) gives the math-conjecturer skill a new standard for the value of a problem. A problem has its value from its place in a line of work and from what a resolution changes for work that exists. A new value record holds the part `places` of the accounts: the works that state the statement, need it or stop at it, each on a full reading. It also holds `changes_if_resolved`, the paragraphs of the new public section "What a resolution would change". The result reviewers read grounds B1 and B2 with the places, in the paragraph `exactory-problem-changes-if-resolved-v1`. Results that a statement only continues, and results that the works already have, count for no level. A new slate review asks in which work each candidate arises (`exactory-problem-slate-places-v1`). The export writes `changes-if-resolved.md`, and `exactory post-problem` sends it as `changesIfResolved`. A value record of an earlier release stays valid, with its bytes, its digests and its prompts. No reviewer route becomes stale.

Version [0.91.5](docs/releases/0.91.5.md) corrects the payload of a captured reviewer call. `record-check` authenticates the capture of a capacity probe. From 0.89.2 to 0.91.4 the check of a record with such a capture failed with `review_invocation_unverified`. The step of a captured call holds the payload of its original command, with `capacity` for a capacity probe. The release also corrects three texts of 0.91.4, and the CLI reference says when a record holds a retired kind. No reviewer route becomes stale.

Version [0.91.4](docs/releases/0.91.4.md) corrects what a new v7 openness chain carries from earlier chains, and the handoff of a stopped chain. The selection of a new chain is of version 2, `exactory-openness-carried-selection-v2`. It carries every ready reading turn of each chain that it takes anything from, with its notes. It carries an entry when its source is unchanged and no later chain read it again. Its verification makes the selection again on the store as it stood before the first assignment. A chain that 0.91.0 to 0.91.3 started keeps its selection of version 1. The projected packet of a stopped v5 chain carries every record that its minimum binds, so the chain gets the handoff `export`. The selection compares the records first and reads only the artifacts of earlier chains that can qualify. When the store cannot give such an artifact, the first assignment is refused. No command records an assignment on a stale route record. A refused session turn on such a record gets its replacement on another route record of the same identity. An accepted output correction verifies against the runtime that its route record pins, and against the review records as they were before its call started. No reviewer route becomes stale.

Version [0.91.3](docs/releases/0.91.3.md) removes the kind of start of a math-conjecturer exploration. A new problem record holds no `start` entry, and the skill has no step that chooses a kind of start: its two procedures, for a phenomenon that appears in several places and for a simple thought experiment, are retired. `problem-init` refuses a `start` entry, and `problem-candidate` and `forming` accept the kinds `phenomenon` and `thought_experiment` only in a record that already holds them (`problem_start_kind_removed`). A record that an earlier release opened with a start keeps working, with its bytes and its digests, and `docs/retired-starts.md` holds the procedures of the two retired starts. No reviewer route becomes stale.

Version [0.91.2](docs/releases/0.91.2.md) dates the account entries from what the store records and delivers the probes that the accounts name. A new value record has `accounts_version: 2`: an entry on an accepted result takes the day on which that result first entered a delivered snapshot, a full reading takes the day of the latest reliable update of its version, and a period date beside a form's recording time is refused with the way to order them. A result packet delivers the probe records that the accounts name, with a reviewer paragraph that says what they are. The series view shows a reviewer call from its start. Value records of version 1 keep their rules. No reviewer route becomes stale.

Version [0.91.1](docs/releases/0.91.1.md) corrects the failures of the CI of 0.91.0. A small math openness review is again one native turn; the activation of 0.91.0 had made it a reading chain. The v6 guard tests restore the order `(v7, v6)` after the cleanups of their nested cases, so the later tests of a CI shard no longer run under `(v6,)`. The tests of the supplied text, the stop groups and the alternate representation check the v7 default, and a new test runs a supplied text through a v7 chain. No reviewer route becomes stale.

Version [0.91.0](docs/releases/0.91.0.md) is the second part of Stage 2 of the capacity, continuity and openness designs. A new problem openness chain starts under the reading protocol v7 when its admission accepts the packet, and under v6 otherwise. A v7 chain carries the verified reading turns of an earlier chain, replaces a refused turn at its own position with the notice of its refusal, hands off to a successor chain when its next turn cannot fit, and reaches an `unresolved` finding over the ranges that the provider refused. A size outcome on a v7 turn steps down every level before its decision. No reviewer route becomes stale.

Version [0.90.0](docs/releases/0.90.0.md) is the first part of Stage 2 of the capacity, continuity and openness designs. A new problem openness chain uses the reading protocol v6: its first assignment is admitted only when the projection of the chain fits its route, and its final answer is a finding. Every planned chain stores a capacity plan, a capacity event gives a smaller task from that plan, and a prompt states the limits of its turn. A refused output gets a replacement that carries the diagnosis of its refusal, and every code on which a series can end has a row in the registry of stop codes. Searches can complete earlier searches, and a person can import a full text that they saved. No reviewer route becomes stale.

Version [0.89.3](docs/releases/0.89.3.md) corrects the tests that failed in the CI of 0.89.2. Some fixtures left a substitute claims module, backend patches and protocol patches in the shared test process of a CI shard, and the tests that ran after them failed. Each fixture now restores the state that it changed, also when its setup fails, and new tests check this. Only tests change, so the harness works the same as in 0.89.2. No reviewer route becomes stale.

Version [0.89.2](docs/releases/0.89.2.md) completes Stage 1 of the capacity, continuity and openness designs. `review-stop` stops the reviewer calls of a chain or of the store, a series driver honours the stop, calls wait in one queue for the capacity of their route, and a post closes the calls of its stopped chains. A review that no construction covers ends before the call with its answers, a single review that its route cannot answer becomes a series, a session forecasts its pending source delivery, and imports and value accounts report their size. The four tests that the CI of 0.89.1 failed are fixed. No reviewer route becomes stale.

Version [0.89.1](docs/releases/0.89.1.md) corrects the openness binding of 0.88.0 for a packet without a binding: a chain whose chosen capture was not yet delivered keeps its prefix and delivers that capture next. A new bar session runs under the session rules v3, with bounded artifact requests, settled requests and the union of delivered spans, and a new slate carries its forming records as artifact descriptors. The observed capacity of a route rests on evidence with its key, and a Codex route without such evidence needs a capacity probe. No reviewer route becomes stale.

Version [0.89.0](docs/releases/0.89.0.md) carries the first units of Stage 1 of the capacity, continuity and openness designs. The audit of a final credits each citation to the turn of the session that delivered it, a stop names its next step from one registry, an exhausted bar slot takes a new blind reviewer, and the outcomes of a reviewer call have their limits and sequences. The capacity of a route and its output profile are measured and reported, a response over the transport limit and a compaction have their outcomes, and the verification of the bar chains at `max` has its criterion. Overrides hold the parts of an instruction and its conditions, and every public write assesses them. No reviewer route becomes stale.

Version [0.88.1](docs/releases/0.88.1.md) removes a store validation that 0.88.0 added before every command with a payload file. A command now reads the committed receipt of its request only when a path is refused with `unsafe_path`, so an artifact registration again makes two full validations of the history and one structural check. No reviewer route becomes stale.

Version [0.88.0](docs/releases/0.88.0.md) carries the first wave of fixes for the open harness-improvement records. Citations with TeX braces match their registry titles, and the problem exports carry a reference list. A post moves the obligations of its stopped review chains to `after_post`, and payload paths are recorded in their workspace-relative form. A safeguards notice of the provider is retried, usage windows are shown, search receipts give their gaps, packets are reused, and exports keep a history. A result series delivers each cited search record once, an openness chain reads the main capture that its packet bound, and an openness export assesses its minimum first. Every Claude route recorded before 0.88.0 needs a new probe.

Version [0.87.0](docs/releases/0.87.0.md) keeps a compact full text when the layout mode of PDF extraction pads it. A default PDF extraction whose layout text has a whitespace fraction above 0.90 or an expansion above 2.0 is extracted again without layout mode, and the complete plain text is kept, with both measurements in `extraction.layout_selection`. The new command `select-main-capture` records which available capture of an original the next deliveries use, without changing any capture or reading. No reviewer route becomes stale.

Version [0.86.0](docs/releases/0.86.0.md) makes two refusals of a review output name the facts that correct the output. A span on a delivered part that uses whole-text offsets is still `invalid_locator`, and the message now names the part's whole-text range and the part-relative offsets of the same span. `review_context_repair_mismatch` now names the expected events in recorded order, the missing events and the expected evidence. The texts that 0.85.1 to 0.85.3 added are rewritten, and the `--time-budget` section now states the usage error for input that the parser rejects. No reviewer route becomes stale.

Version [0.85.3](docs/releases/0.85.3.md) makes the `record-check --time-budget` bound the processor time of each reader instead of its elapsed time. A reader that waits while other processes use the machine passes, and a reader that uses more processor time than the budget still fails with `record_command_timeout`. The default budget is now 10,800 seconds of processor time, and the maximum is 100,000,000 seconds. Each reader row now gives `processor_seconds` next to `seconds`.

Version [0.85.2](docs/releases/0.85.2.md) makes a command report a local tool that did not finish within its own time limit, such as a `pdftoppm` page render, with the code `local_tool_timeout` instead of a traceback. `record-check` reports the failed step and `ready` false. An unfinished tool changes no review, records no refusal and is not cached.

Version [0.85.1](docs/releases/0.85.1.md) lets the Codex reviewer routes verify the input of Codex CLI 0.167.0. The three Codex transports accept its tool list only with the audited digest and its instructions message only when the text is exactly the request's instructions. Every Codex route recorded before 0.85.1 needs a new probe before its next review; recorded reviews keep their standing. `problem-candidate-transfer` now refuses a destination that does not exist or cannot be resolved, on every supported Python.

Version [0.85.0](docs/releases/0.85.0.md) lets a math-conjecturer record name the further areas that its statements concern, take up a candidate of another record with its forming history, and report how its exploration ended. `problem-area` records a further area, and each bar then states the standard of each area separately. `forming-import` gives a record a verified snapshot of the forming history of another record, and `problem-candidate-transfer` records the move in the source. `problem-report` records every form with its outcome, the candidates with their endings, each post with its classification, and one of six outcomes; `status` shows a due or stale report as an advisory.

Version [0.84.0](docs/releases/0.84.0.md) adds the accounts of a statement to the value evidence of math-conjecturer. Every new `problem-value` record keeps the conjectured answer apart from the question and enters each fact once: the evidence for or against the answer, the nearest alternatives with what the statement asserts beyond each, and the relations, with each consequence credited to the weakest alternative that gives it. A run is a test of the statement only when its plan declared the test before the execution. The result reviewers receive the accounts with a paragraph that says how the rubric reads them, and `problem-post-fact` records a fact that arrives after a post.

Version [0.83.0](docs/releases/0.83.0.md) lets math-conjecturer record how it forms a statement. An exploration can start from a phenomenon that appears in several places, and the Ideate tool gains two commands for a problem record: `forming` records each tentative statement with its alternatives, its expected relations and its planned checks, and `form-outcome` records how each ended. A value paragraph can cite an accepted result of any delivered math-solver objective, `problem-candidate` accepts the source kind `phenomenon`, and a slate that selects a candidate formed in the record cites a slate review.

Version [0.82.0](docs/releases/0.82.0.md) carries the bar and slate objections of a math-conjecturer record into another record that takes up one of its candidates: `problem-objections-carry` imports them with a proof of their source and local evidence, the slate and result reviews of the new record give a finding on each, and an unresolved one blocks the post. It ends the interim rule of 0.77.0, which kept every reviewed candidate in its record.

Version [0.81.1](docs/releases/0.81.1.md) corrects the automatic pass of 0.81.0 after its reviews: one automatic hop, from `experiment` to `write`, and one pass per hop; a ready gate needs no pass; an instruction recorded for an exact public write covers that write on every path; a failure to record a stop never changes the stop; real waits stay `waiting`; and the deposit description explains an automatic entry to a reader of the paper.

Version [0.81.0](docs/releases/0.81.0.md) gives every stop a class, `waiting`, `harness_defect` or `decision`, derived from its code, and lets the harness pass a stop that it records as its own defect. `review-series` records its final stop, and `exactory-research gate-auto-pass` takes only that stop's identity, checks the stop and the study, and moves the study from `experiment` to `write` without creating any review or decision. A second automatic pass of the same gate, and every public write after an automatic pass, need the user's recorded instruction.

Version [0.80.0](docs/releases/0.80.0.md) lets the math-solver controller record the user's instruction that sets one result aside or ends an objective. `search set-aside` takes one unaccepted result out of the mandatory acceptance step without accepting it, and `search end-objective` ends the objective without a closure. `search resume` and `search side-interval` accept the same reported form, so a paused objective comes back on the user's instruction. The record keeps the user's words, labelled as reported by the agent; the proof status and the obligations do not change, and the problem review sees the record. Without an instruction nothing passes.

Version [0.79.0](docs/releases/0.79.0.md) adds recorded overrides on the user's instruction for the stage moves of a study and for the export of a problem post. `exactory-research gate-override` pins the user's own words and records what the gate still owes; no gate reads the record, no review or decision is created in place of a skipped step, and a deposit names the recorded gates in its public description. The math-solver controller is not included, and without an instruction nothing passes a gate.

Version [0.78.0](docs/releases/0.78.0.md) keeps a session working when the file guard cannot check a tool call. Six read-only tools and eight plain shell commands pass, and every other call is denied with a reason that names the error, tells the agent to report it, and names the controls that only the user has. A definite write to a file that the harness owns is denied as before.

Version [0.77.0](docs/releases/0.77.0.md) keeps every candidate of a math-conjecturer exploration in its record once the record's first review is requested. A review objection binds the candidates of its own record only, so a reviewed candidate no longer moves to another record without its objections. The full fix, which carries the objections across records, is planned.

Version [0.76.0](docs/releases/0.76.0.md) makes the files that the harness owns read-only on disk. The native commands and hooks publish each such file atomically and without write bits. A direct write by an agent, such as a shell redirection into the journal of an attack, then fails with a permission error. The files that agents write by design stay writable, and records from earlier releases keep working.

Version [0.75.0](docs/releases/0.75.0.md) makes `status` faster on review-heavy records, closes review work per posted statement instead of per record, and adds managed Codex hooks that survive a plugin update. It also corrects source delivery, round evidence, citation locators, native review packets, the continuation of `make-the-proof-constructive`, the restoration of withheld review bodies, and the check of the actual Codex model and effort.

Version [0.74.1](docs/releases/0.74.1.md) adds an entry to the `math-conjecturer` skill for open problems that start from a simple thought experiment, as the Kakeya needle problem did. `problem-candidate` accepts the source kind `thought_experiment`. Such a problem meets the same posting bar as every other problem, and its exploration keeps all reviewed work in one record.

Version [0.74.0](docs/releases/0.74.0.md) lets `record-check` rebuild the failed historical requests of three records that 0.73 refused, adds daily maintenance of the CI Lean cache, corrects false refusals and repeated Stop notices of the math-search hook, stops rebuilding an oversized bundle index, and bounds measurement campaigns at the first usage limit. The `math-conjecturer` skill records a problem that was posted outside the post gate.

Version [0.73.6](docs/releases/0.73.6.md) makes a recorded post terminal for review work on the posted statement. New bar, result and adjudicator reviews, reviewer calls, staged planning and output corrections of that statement are refused with `problem_already_posted`, and the views show no further review action. Replays, captured outputs, reconciliation and the readers of stored records are unchanged.

Version [0.73.5](docs/releases/0.73.5.md) stops failed Lean downloads from failing CI. Only the jobs that run Lean install it, from the GitHub Actions cache or in up to four timed attempts, and a skipped harness test now fails CI. The harness code does not change.

Version [0.73.4](docs/releases/0.73.4.md) makes CI of 0.73.3 pass. A replay test of a 0.69.18 review history now expects the pending occupancy that 0.73.3 reports. The harness code does not change.

Version [0.73.3](docs/releases/0.73.3.md) records the time of a problem post that was made outside the harness, and adds `problem-post-time` for such a post that an earlier version recorded. The post gate keeps a valid adjudication while the result reviews are refreshed, and it reports a refreshed result slot as pending work.

Version [0.73.2](docs/releases/0.73.2.md) raises the default time budget of `record-check` from 900 to 3600 seconds, so that a record whose readers work but take longer than 15 minutes passes the report step.

Version [0.73.1](docs/releases/0.73.1.md) makes the integrity step of `record-check` read only the artifacts of the store. It counts the other file descriptors of the history, such as the publication scope's projections of workspace files, as `workspace_descriptors` instead of refusing the record.

Version [0.73.0](docs/releases/0.73.0.md) adds `review-series`, which runs a review chain to its end, and `record-check`, which checks a copy of a record offline before the record moves to a new version. A failed reviewer call now has an outcome that decides the next step. An answer with exactly one reading is kept, a stuck parts v1 series continues in parts v2, and a posted problem stays posted. Every recorded incident is in a regression ledger with its test.

Version [0.72.4](docs/releases/0.72.4.md) makes the request memo of 0.72.2 call the pinned request builder with the arguments of the pinned iterator, so test replacements without an `order` parameter work again. Requests, reports and refusals do not change.

Version [0.72.3](docs/releases/0.72.3.md) keeps the request memo of 0.72.2 to plain list histories and tuple fit orders; other argument types take the uncached path. The harness's own requests, reports and refusals do not change.

Version [0.72.2](docs/releases/0.72.2.md) makes a command derive each review request of an assignment once and share it between request selection and attempt authentication. On a problem record with 141 review assignments, one `status` called the request builder 1,214 times on 102 distinct inputs. The requests, packets, reports and refusals do not change, and no route-pinned module changed.

Version [0.72.1](docs/releases/0.72.1.md) adds the protocol `exactory-openness-reading-v5` for new problem openness reading chains. Search fields that several bound searches share arrive once, and the harness rebuilds every original search from the delivered parts before it gives credit. A v5 final turn can withhold a selected source text that earlier turns delivered completely, and each `review-assignment` reports the final-input headroom. Chains that earlier releases started continue under their own protocol.

Version [0.72.0](docs/releases/0.72.0.md) delivers a review whose input does not fit one route input as a series of fresh-input turns (`exactory-review-parts-v2`): read, combine, check and final, with an append-only inventory, verified statements that keep their locations and a state budget that makes the final fit. The problem result, the focused adjudication, the context repairs, the study verification and readiness reviews and the native mathematics review use it. Six focused adjudications that 0.71.x refused with `review_input_too_large` plan as such series on record copies. The quality of a parts series against a single-input review is not yet measured. It also bounds the retained reviewer excerpt state (`exactory-review-excerpts-v3`).

Version [0.71.8](docs/releases/0.71.8.md) makes the file guard's controller, workspace and output-folder discovery treat `ENAMETOOLONG` as absence, so an overlong parent component or whole path no longer stops an unrelated tool call. Ancestor and remaining-target checks continue, and other unexpected check failures still deny the call.

Version [0.71.7](docs/releases/0.71.7.md) gives newly rendered reviewer prompts common text version 3. It tells the reviewer to write each top-level field inside the one JSON object and to close that object once. Its aim is fewer reviewer calls lost to an answer that is not one object. Recorded prompts keep their text and their verification.

Version [0.71.6](docs/releases/0.71.6.md) settles reviewer source requests with revalidated registry-absence or terminal-origin evidence, without granting reading credit or waiving critical source obligations.

Version [0.71.5](docs/releases/0.71.5.md) makes the file guard's workspace, output-folder and controller discovery read the file status itself, so on Python 3.14, where pathlib's `exists()` and `is_file()` return False on every `OSError`, a check that fails still denies the call instead of allowing it.

Version [0.71.4](docs/releases/0.71.4.md) lets the file guard skip a shell word or tool path only when its check raises `ENAMETOOLONG`, so an overlong heredoc word or file path no longer stops an unrelated tool call. Other unexpected check failures still deny the call.

Version [0.71.3](docs/releases/0.71.3.md) reads a rollback journal that a committing writer has just unlinked as absent, so a store reader no longer reports `store_busy` while another process commits.

Version [0.71.2](docs/releases/0.71.2.md) lets a full-text job finish for a work that is not an arXiv version, such as a DOI work whose PDF comes from its publisher, and corrects seven texts of 0.71.0 that agents read.

Version [0.71.1](docs/releases/0.71.1.md) lets a store reader retry when a committing writer deletes the rollback journal while the reader checks it, instead of reporting an unsafe path.

Version [0.71.0](docs/releases/0.71.0.md) carries the records left open after 0.70.0: an oversized problem result returns to the part delivery of 0.69.x unless a staged review is requested, every ordinary review is judged on what its exact request delivered, a request is checked before any reviewer call exists and every ordinary call is captured, enumerations and batches state their bounds, exports and deposits stream, large originals get a resumable full-text job, provider pacing is shared across local processes, and the math-solver audits, replay, render and hooks stop repeating work.

Version [0.70.2](docs/releases/0.70.2.md) lets a problem result final count objection-evidence bodies that its own series delivered, and delivers undelivered ones in a part turn of their own when the final would not fit.

Version [0.70.1](docs/releases/0.70.1.md) also replaces, in the replayed history of a refreshed problem result slot, the part outputs of an earlier series that ended when the problem evidence changed, when the turn would not fit otherwise.

Version [0.70.0](docs/releases/0.70.0.md) performs a problem result review or adjudication that does not fit one input as staged tasks with fresh inputs, and records an assessment that cannot be completed as an occupied slot.

Version [0.69.20](docs/releases/0.69.20.md) lets a refreshed problem result slot continue when its replayed history no longer fits: after the part planner refuses, the outputs of closed earlier series become short placeholders and the turn is planned again.

Version [0.69.19](docs/releases/0.69.19.md) lets a problem result review in a restarted part series cite records that earlier part series of the same review slot actually delivered.

Version [0.69.18](docs/releases/0.69.18.md) registers the record kind and the command `problem-citation-metadata` in the tables that the registry tests read.

Version [0.69.17](docs/releases/0.69.17.md) makes `minimum.text_priority` of an openness export name the full texts that the packet carries, and refuses a listed version without one.

Version [0.69.16](docs/releases/0.69.16.md) treats a BibTeX directive head at the start of a line as a boundary (so the text of a braced `@comment`, `@string` or `@preamble` that starts a line is not evidence) and normalizes titles in linear time without cutting combining marks; 0.71.0 lists the directive forms that it does not cover.

Version [0.69.15](docs/releases/0.69.15.md) adds `problem-citation-metadata`, which gives a `url:` work of a problem record its citation title and authors from exact byte spans of retained captures.

Version [0.69.14](docs/releases/0.69.14.md) ends an identifier at the closer of its bracket or quote only outside its braces, skips entry heads inside braced entries, limits Unicode normalization, and reads quoted plain-text URLs again; 0.69.16 extends the directive heads and replaces the normalization limit.

Version [0.69.13](docs/releases/0.69.13.md) reads each BibTeX entry by its top-level fields for titles and identifiers, and reads TeX escapes before percent-decoding; 0.69.14 corrects quotes inside braces and nested entry heads.

Version [0.69.12](docs/releases/0.69.12.md) ends a URL or a DOI in a bibliography only at whitespace, at the closer of a bracket or quote that opened it, or at an unmatched closing brace, and reads BibTeX escapes in DOIs; 0.69.13 applies the rule per BibTeX field.

Version [0.69.11](docs/releases/0.69.11.md) ends URLs and DOIs in a bibliography by their context (angle brackets and Markdown links only where they open the identifier, balanced closing brackets), accepts URL schemes of any length, and reads unclosed entries in linear time; 0.69.12 replaces the ending rule.

Version [0.69.10](docs/releases/0.69.10.md) reads each bibliography entry once into whole identifiers (arXiv ids and DOIs) and counts a DOI only as a whole DOI or through doi.org; later releases correct how identifiers end.

Version [0.69.9](docs/releases/0.69.9.md) finds URLs and DOIs in a bibliography in one pass and credits `arXiv:` labels, `eprint` fields and old-style ids only outside them; later releases extend the rule.

Version [0.69.8](docs/releases/0.69.8.md) reads arXiv ids in a bibliography by kind (arxiv.org URLs by host and path, the DataCite DOI, `arXiv:` labels, `eprint` fields and old-style ids) and ignores BibTeX keys; later releases finish the reading of nested URLs and DOIs.

Version [0.69.7](docs/releases/0.69.7.md) matches an arXiv id in a bibliography only after an arXiv context (`arXiv:`, an arxiv.org URL, the DataCite DOI or an `eprint` field; read by kind since 0.69.8), and keeps a work whose identifiers name two arXiv papers out of problem citation links.

Version [0.69.6](docs/releases/0.69.6.md) narrows where an arXiv id can match in the manuscript citation check (continued in later releases), and links problem citations only through a work's own id and its DOI aliases.

Version [0.69.5](docs/releases/0.69.5.md) cites a paper once in a problem export when a record read it under both its arXiv id and its DataCite DOI, and corrects one paragraph of the 0.69.4 release note.

Version [0.69.4](docs/releases/0.69.4.md) resolves frozen record citations without a digest when delivered copies identify one known version or have equal projections.

Version [0.69.3](docs/releases/0.69.3.md) requires objection bodies in fitted final requests and lets continued units skip bodies that do not fit.

Version [0.69.2](docs/releases/0.69.2.md) delivers a problem evidence unit's artifact bodies across part turns and reduces objection evidence in part packets.

Version [0.69.1](docs/releases/0.69.1.md) makes the planning of a review turn fast on a large store.

Version [0.69.0](docs/releases/0.69.0.md) delivers oversized problem result evidence in validated parts of the same reviewer session.

Version [0.68.0](docs/releases/0.68.0.md) separates the outputs of math-solver, ai-science and math-conjecturer into
two folders that the harness generates in the workspace root. `final/` holds the current result of each step, with
the superseded results in `final/history/`, and `intermediate/` holds every other output, item by item, with its
status. Each reviewer series gets one folder with a `series.json` that lists every turn and run. The problem export
and the review packets go into these folders by default, and the guard hook refuses direct edits there.

Version [0.67.1](docs/releases/0.67.1.md) checks the declaration of an openness minimum at export with the audit's
own rules, so a packet that no resolved finding can pass is refused before any review runs. `exactory-lab run` and
`reconcile-run` print the execution id and the output descriptors that a result reference of `assess` needs, and a
problem workspace's `status` reports the literature digest that `cycle` compares. The agent-facing texts of 0.67.0
and 0.62.0 are corrected where an independent review found them false or unclear.

Version [0.67.0](docs/releases/0.67.0.md) ships the work of the harness-improvement records that were open before
it, except storing each evidence value once, which the owner decides on separately (the release note's known
limits): a review observation survives a busy store, a disabled Codex `exec` call that ran nothing is a notice,
every recorded result output reaches its reviewer, a refused review output names the failed rule and item, new
reviewer prompts carry a versioned common text that forbids tool calls and states the `RETRACTED` form, every
writing command accepts `--check` and writes nothing under it (many refuse it with `check_unsupported`), the
draft-marker obligation names a step that works in every state, `exactory-lab run` works in a problem record, and
a math-solver result review with an oversized openness minimum reaches its reviewer as a reading chain. The
release also places the agent-facing texts of the math-solver repairs of 0.64.0, of check mode and the Codex
reviewer routes of 0.66.0, of format-only second runs, the five lanes of 0.65.0 and the problem-record launcher,
of the draft marker and the lanes of this release, and of the openness reading chain, and it corrects five
statements that shipped false.

Version [0.66.3](docs/releases/0.66.3.md) bounds the final turn of an openness reading chain: the packet's records
arrive as reading units after the full texts, the final turn withholds delivered bodies and then the oldest notes
only as far as its request needs, and a refusal names the size of each part.

Version [0.66.2](docs/releases/0.66.2.md) lowers the peak memory of history validation: the UTF-8 check and the
digest of a stored value run in pieces of 65,536 characters, and each completed event is released before the next
one is read. A push starts CI only on `main`; pull requests start CI as before.

Version [0.66.0](docs/releases/0.66.0.md) stops code execution in the Codex reviewer routes, names a tool call
in the attempt evidence, refuses an oversized Codex input before dispatch, and adds `--check` to every mutating
`exactory-research` command, which reports the first refusal without writing anything. History validation no
longer repeats the JSON type check for stored values, which makes a write on a large store faster.

Version [0.65.2](docs/releases/0.65.2.md) bounds the reading of one review turn: a turn delivers at most 120,000
characters of new full text, a longer text arrives in parts over consecutive turns, and a turn whose run ended
without output can be replaced by a new continuation of the same parent.

Version [0.65.1](docs/releases/0.65.1.md) repairs a test of 0.65.0 that still called two renamed test helpers by
their old names. The harness code is unchanged.

Version [0.65.0](docs/releases/0.65.0.md) accepts run outputs of any media type as result evidence, seals
completion-check outputs that the author did not read and discloses program runs before a plan, stores new
manuscript review inputs by reference, packages the code, inputs and outputs of cited runs for a deposit, reports
DOI family conflicts at import, and makes a small write on a large study store about a third faster and lighter.

Version [0.64.2](docs/releases/0.64.2.md) lets a review read more full text than one route input can hold.
The reviewer keeps verbatim excerpts that the harness checks against the stored source text, a repeated request
for a delivered text is answered as already delivered, and a problem openness review whose texts do not fit one
input reads them in a chain of turns.

Version [0.64.1](docs/releases/0.64.1.md) repairs nine defects that a review of the 0.62.0 code found: the
manuscript drift report no longer reads pinned objects or fails `status`, `restore` keeps every edit and refuses
path aliases, JATS extraction refuses unresolved entities and has resource bounds, and format-only reruns leave
closed cycles closed. It also renames the functions of 0.61.0 and 0.62.0 that had no verb.

Version [0.64.0](docs/releases/0.64.0.md) repairs Claude review delivery and preserves standalone proposal
reviews after an unrelated node finishes. Allocated side work runs before root finalization, and closure waits
for admitted standalone nodes to finish or retreat. Admission fills missing attack files. Activity logs track
harness sessions, and hooks name the runtime that wrote an unreadable record. The release note records the
upgrade steps, provisional choices, remaining text gaps and work for later releases.

Version [0.63.0](docs/releases/0.63.0.md) lets `exactory post-proof` post a partial result to a problem in the
Mathematics section: a proof of its own stated result that bears on the problem. A partial result never resolves the
problem, and every claim now names its method. The math skills say when to post a partial result and how to read
those of other accounts. math-solver prepares the files and commands of a post, and the user's instruction sends it.

Version [0.62.0](docs/releases/0.62.0.md) reads JATS XML articles and keeps the images of a PubMed Central figure
together. It checks claim evidence before the manuscript pin, reports changed bundle files and restores their pinned
bytes with backups. It creates a draft marker from explicit study metadata, admits mechanically checked format-only
reruns, and gives missing hook scripts a message and an exit status for their event. The release note records the
provisional choices, the remaining gaps and the work left for later releases.

Version [0.61.0](docs/releases/0.61.0.md) reads PDFs served as `binary/octet-stream` and the article body of a
PubMed Central page. Review delivery and its projection agree on media-type spellings while earlier reviews still
authenticate. A session started for one assignment can stop inside an autopilot study without changing its counter.
The full-text reference states how redirects and retries count against the request budget.

Version [0.60.1](docs/releases/0.60.1.md) repairs the threshold checks of a posted statement's self-assessment and
result reviews graded before the admission item A7, direction after a refutation. Their below-threshold shortfalls
are listed again, and a current focused adjudication can release the shortfall of a review. The behavior for a
statement not yet posted is unchanged.

Version [0.60.0](docs/releases/0.60.0.md) makes problem selection after a refutation an absolute principle: choose
questions about the world the refutation reveals. It adds the admission item A7, direction after a refutation,
and version 5 review templates. Earlier assessments and result reviews that lack A7 must be graded again before
posting a statement that is not yet posted; earlier records and posted problems stay unchanged.

Version [0.59.0](docs/releases/0.59.0.md) lets result coverage rely on the bound search records when a text route
withholds their captured response bodies. It also corrects Darwin process inspection, installs the PDF renderer
from the Ubuntu archive only in continuous integration, and fixes reassessment of compacted scientific history.

Version [0.58.1](docs/releases/0.58.1.md) repairs the coverage check of a problem result review. 0.58.0 refused the
whole actual request of a result in a bar slot that a context repair continued after the author recorded the statement.

Version [0.58.0](docs/releases/0.58.0.md) ships the repairs that two problem records made in local runtimes
on 2026-10-21 and 2026-10-22: a fixed order of input reductions on local routes, whole-source batches, two new Codex
routes for framed and visual evidence, the version 4 result prompt, distinct identities for colliding objections,
the `not_binding` adjudication, the native strategy obstruction milestone and standalone results, and repairs of the
math hook and `exactory-lab probe`. It reads the records that those runtimes wrote.

Version [0.57.0](docs/releases/0.57.0.md) sends a problem statement in two parts. The text above the one line
that holds only `---` is the statement, which the problem page shows in a box. The text below that line is the
details, which the page shows under the box.

Version [0.56.1](docs/releases/0.56.1.md) repairs the post gate of a problem
record whose result reviews cite delivered records by kind and id, applies the
review binding to objections and reassessment findings, and lets the Claude
Code route verify a fenced JSON answer and the thinking-token accounting event
of effort `max`.

Version [0.56.0](docs/releases/0.56.0.md) gives a Claude Code session its own
reviewer route, so that the independent reviews of a record run inside the
session that opened it. It also repairs the defects that the first problem
record met on 2026-10-20 and 2026-10-21.

Version [0.55.1](docs/releases/0.55.1.md) corrects the delivery boundary of
the problem reviews: a delivered passage carries a citation only when the
receiving role can record it, the adjudicator's output is checked against the
content the adjudicator received, and a review output that fails the output
contract leaves a refusal record and permits one retry of the same assignment
instead of blocking its slot.

Version [0.55.0](docs/releases/0.55.0.md) adds the research half of
`math-conjecturer`: the harness creates an open mathematical problem as
research before it posts it. A problem record holds an exploration with its
candidates and the slate that selected some of them, an attempt on the exact
statement with math-solver or from full readings, and a rubric self-assessment
graded by two independent result reviews, in addition to the statement, the
openness finding, the value evidence and the post decision of 0.53.0. The
operations of the Mathematics section move to the new skill `math-section`,
and `search deliver-attempt` delivers a math-solver attempt, resolved or not,
into the problem record.

Version [0.54.0](docs/releases/0.54.0.md) follows the Mathematics section of
exactory.ai, where the ORCID iD became optional. Any signed-in account writes,
and a write from an account with a linked ORCID iD carries that iD. `exactory
problems` and `exactory discussion` gain filters to ORCID holders, and each
problem carries its ORCID upvote count.

Version [0.53.0](docs/releases/0.53.0.md) adds problem creation as an
orchestration of the research harness. A problem record holds the claim that
a problem is precisely stated, open and worth solving, with its evidence and
its reviews, and exports the parts that `math-conjecturer` posts. The
openness minimum of math-solver is shared with the record, and `search
deliver-closure` delivers a native completion to it. A workspace path with a
parent segment now resolves to the named directory.

Version [0.52.1](docs/releases/0.52.1.md) corrects two errors in the handling of
a process that ends during a lookup or a signal: the Linux process lookup of the
probe supervision reports it as absent, and the native termination of math-solver
keeps the record of the command.

Version [0.52.0](docs/releases/0.52.0.md) makes the research actions tools
that a study uses at any stage, with amounts that each call states, and keeps
the gates on the claims. A depth plan sets the default amounts, a probe runs an
exploratory calculation before a direction exists, and every search records
its coverage. The literature stage ends at a direction gate with a fixed
minimum of evidence and a Q1 bar. math-solver closes only with a supported
openness finding. Claims stay current after unrelated readings, searches and
synthesis changes, and the harness authenticates recorded inputs instead of
recomputing them from current values.

Version [0.51.0](docs/releases/0.51.0.md) connects the plugin to the
Mathematics section of exactory.ai. Accounts with a linked ORCID iD post open
problems, Lean formal statements as GitHub links, proofs, and reports of Lean
checks run elsewhere, and every signed-in account votes and reports. In 0.51.0
the `math-conjecturer` skill ran these operations; the `math-section` skill runs
them now. A deposit can name a problem and attach its published record to it,
every direct deposit recovers by reading its deposition back, and a deposit
records a Zenodo answer only for the deposition that its request named.

Version [0.50.1](docs/releases/0.50.1.md) adds the literature repairs and the
store bounds that 0.49.0 left out. A search judgment owes full readings of the
works it cites only while it is the selected judgment of its purpose, a
citing-works capture binds its OpenAlex filter, and the citation graph reads one
bundle for each original. The store writes only JSON that every supported Python
reads back, and a command input nests at most 32 levels. `exactory-derive`
reports malformed and complex inputs without a Python traceback.

Version [0.50.0](docs/releases/0.50.0.md) adds scientific contribution decisions
before committing an objective and after results. Managed studies compare
consequences and approaches, retain critical reviewer work, and bind independent
assessments to observed reviewer contexts. One phase-specific decision serves
existing target, cycle, writing, publication and round commands. This is an
experimental workflow change; scientific efficacy is not established.

Version [0.49.0](docs/releases/0.49.0.md) waits for a slow local worker or
math-solver launcher as long as for its run. In the cases it repairs, a launch
whose worker or launcher ends early or cannot start records the run's outcome
or ends with an error that names the recovery, instead of a Python traceback.
The experiment guard denies a write by its target, so reads of workspace state
pass, and `assess` refuses a passed validity check without validation
evidence.

Version [0.48.0](docs/releases/0.48.0.md) starts a program admitted with a
venv's `bin/python3` through that link, so it keeps the venv's packages. It
refuses, before a run, a figure or other binary output bound to `result` or
`validation` evidence, and it can take a run's metric from the declared JSON
validation output.

Version [0.47.0](docs/releases/0.47.0.md) lets the user change the fixed
objective of a research study. `target` accepts the change only with a pinned
`context/` file that holds the user's instruction; the earlier objective stays
retained as the predecessor, and reviewers see the change.

Version [0.46.0](docs/releases/0.46.0.md) captures full-text originals up to
128 MiB (was 32 MiB), so arXiv PDFs with large figures can be read in full, and
keeps the publication date of every record in a mapped import.

Version [0.45.0](docs/releases/0.45.0.md) reports the server's new rule for
paper versions: when the account that opened a paper's open verification
submits a later version, the verification moves to that version, and the
earlier one closes as superseded. `exactory submit` names the replaced
verification, and a task or verdict on a superseded verification names its
successor.

Version [0.44.0](docs/releases/0.44.0.md) lets a study continue without a source
that it cannot obtain, through an audited `defer-source` decision, and publish
the supported part of an open objective under an explicit source-limited
contract. `fulltext` reads scanned PDFs with bounded OCR and acquires a
supplement through an assessed correspondence with its main article. A scoped
manuscript reaches blind reviewers through a checked scientific delivery. The
Zenodo disclosure states that the human author is responsible for the content.

Version [0.43.0](docs/releases/0.43.0.md) makes a manuscript account for the
literature that its study used. The manuscript pin covers every work that the
study read in full and every work that a selected five-purpose search cites.
Each of these works is cited, or has a stated reason. `exactory-check add
--arxiv-id` cites the published version when one exists. `lookup` blocks
bibliography entries that the manuscript never cites.

Version 0.42.2 completes [0.42.0](docs/releases/0.42.0.md), which directs every
research study at the challenges ahead of it. A study records those challenges
before the objective: the ultimate goal of its field and nearer large goals, each
with criteria. This Grand Challenge record belongs to the study and is separate
from a Grand Challenge posted on exactory. Every blind review names what each
score below 4 needs to reach 4. After each measurement the author investigates
briefly and records a contribution analysis; the next manuscript bundle waits for
it, and the round decision reads it. [0.42.1](docs/releases/0.42.1.md) keeps the
investigation as captured responses, so the measured bundle stays current, and
[0.42.2](docs/releases/0.42.2.md) names the record before the objective in
`next` and lets only an approved round decision bind a later goal.

Version [0.41.0](docs/releases/0.41.0.md) prepares a study from bounded reading:
`lineage-v1`, the research default, follows the line of results the paper
continues through a bounded loop over the five search purposes, and `sampled-v1`,
the verification default, reads one stratified random sample of the frozen
population. `submit` and `verify` run from any directory; `deposit` runs in a
draft workspace, from its root. A ready study records its receipt. A workspace
that refuses the receipt gets one stderr line. A refused receipt stops no request.

Version [0.40.0](docs/releases/0.40.0.md) runs `exactory submit`, `exactory
verify`, and `exactory-draft deposit` on the user's instruction. Version
[0.39.2](docs/releases/0.39.2.md) enforces the final round decision at deposit,
separates internal claim history
from blind review, and measures the three paired reviewers. Version
[0.39.0](docs/releases/0.39.0.md) develops a paper across research rounds. At the
end of a round, the study decides on the exact manuscript bundle to continue with
a new goal or to stop. An independent assessor must approve this decision. Each
new goal has success criteria and stop conditions. In each later round, the study
runs four searches on the consequences of the paper. It also reads in full one
paper that developed a comparable first result further. The manuscript keeps each
earlier claim, or marks the claim as revised or superseded. Each blind measurement
review also predicts the cohort percentile of the paper. An optional `development`
budget limits the number of rounds. Version [0.39.1](docs/releases/0.39.1.md)
corrects the documentation of these rounds and adds tests. These versions retain the proportionate
literature preparation of [0.38.0](docs/releases/0.38.0.md), the shared research
foundation of [0.36.0](docs/releases/0.36.0.md) and
[0.37.0](docs/releases/0.37.0.md) and the mathematical strategy reassessment of
[0.35.0](docs/releases/0.35.0.md). Version [0.34.0](docs/releases/0.34.0.md)
adds the math search controller that Claude Code and Codex share. Versions
[0.34.1](docs/releases/0.34.1.md) and [0.34.2](docs/releases/0.34.2.md) repair its
ranking, task recovery and journal. Version [0.33.1](docs/releases/0.33.1.md) holds
the Claude Code and Codex entrypoints, the 14 shared skills and their hooks.
