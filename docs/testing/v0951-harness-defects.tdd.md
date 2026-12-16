# TDD Evidence Report: v0.95.1 Harness Defect Fixes

## Scope

This report records the RED and GREEN test evidence for the six abstracted defect classes fixed in release `0.95.1` (resolving harness improvement records `20261213143800`, `20261214173400`, and `20261214192500`).

## Test suites added

- `crates/exactory-core/tests/v0951_harness_defects.rs` (10 integration tests)
- `crates/exactory-core/tests/v0951_astra_review_regressions.rs` (10 integration tests covering all 9 Astra 6.3 Round 1 merge criteria plus PreToolUse/gate/scoped-review security boundaries)
- `crates/exactory-core/tests/v0951_astra_round3_adversarial.rs` (9 adversarial integration tests covering all 9 Astra 6.3 Round 2/3 merge requirements)
- `crates/exactory-core/tests/v0951_astra_round4_regressions.rs` (18 targeted regression tests covering P0-A..F, P1-A, P1-C..L, and P2-A..D from Astra 6.3 Round 3 review, backed by genuine `0.95.0` binary fixture `crates/exactory-core/tests/fixtures/v0950_golden_math_search.json`)
- `crates/exactory-core/tests/v0951_astra_round5_regressions.rs` (11 targeted regression tests covering all 20 findings P0-1..6, P1-1..10, and P2-1..4 plus every requested regression extension from Astra 6.3 Round 4 review)
- `crates/exactory-core/tests/v0951_astra_round6_regressions.rs` (11 targeted regression tests covering all 20 findings P0-A..D, P1-A..L, and P2-A..D plus every requested Section 6 boundary extension from Astra 6.3 Round 5 review, upgraded with passing controls for Round 6 Section 4A..D)
- `crates/exactory-core/tests/v0951_astra_round7_regressions.rs` (8 targeted regression tests covering all 18 findings P0-1..2, P1-1..12, and P2-1..4 from Astra 6.3 Round 6 review, upgraded in Round 8 with isolated single-field negative assessment controls and deterministic delivery-hook revision-retry verification)
- `crates/exactory-core/tests/v0951_astra_round8_regressions.rs` (8 targeted regression tests covering all 18 findings P0-A..C, P1-A..K, and P2-A..D plus all 9 Section 7 merge criteria from Astra 6.3 Round 7 review, backed by genuine `0.95.0` execution-store fixture `crates/exactory-core/tests/fixtures/v0950_golden_execution_store.json`)
- `crates/exactory-core/src/execution.rs` unit test (`supervised_launch_handshake_blocks_workload_until_pid_persisted_and_aborts_on_failure`, testing real POSIX stdin-gated launch boundaries, abrupt pipe-EOF exit 126, and generation-bound `start_time` PID-reuse detection)
- `crates/exactory-agent/tests/review_runner_wiremock.rs` (live recording HTTP provider tests `problem_result_assignment_delivers_native_review_subject_to_live_provider` and `checkpoint_assignment_from_contract_a_cannot_authorize_identical_checkpoint_in_contract_b` covering P1-B, P0-5, and P1-D cross-contract checkpoint isolation end-to-end)
- `crates/exactory-cli/tests/v0951_harness_cli.rs` (3 CLI integration tests)
- `crates/exactory-cli/src/main.rs` unit tests (multicall routing and quiet background diagnostic policy)
- Updated `crates/exactory-core/tests/stage4_math_search.rs`, `crates/exactory-core/tests/v095_alpha4_fixes.rs`, `crates/exactory-core/tests/v095_alpha8_wave_a1.rs`, `crates/exactory-core/tests/v095_alpha10_wave_a3.rs`, `crates/exactory-cli/tests/cli_integration.rs`, and `crates/exactory-cli/tests/v095_alpha7_cli.rs` to reflect multi-level nesting, strict structured JSON referee envelopes with immutable `packet_sha256` bindings, explicit reduction `route_id` bindings, claim-specific verified reviews for `cross_family_attested`, and newly exposed `budget`/`gate-override` examples.

## RED phase (commit `eb6a97d9`)

Before modifying production code, the failing reproducers confirmed every target defect:

1. `float_roundtrip_preserves_event_73_digest_and_boundary_f64_values`: failed with `store integrity mismatch: event 1 digest mismatch` on exact IEEE-754 value `0x400f54c8b6f9b7f8` (`3.9163984579999997`).
2. `lab_init_and_draft_init_initialize_verified_v2_store_and_reject_non_finite_floats`: failed with `store_missing` after `lab init` and `draft init`.
3. `bind_run_validates_example_preserves_admission_and_blocks_script_collision`: failed because input-vs-script collision was accepted, `1e300` timeout panicked or succeeded, and `bind-run` example lacked `metric_output`.
4. `pretool_hook_narrows_managed_scope_and_enforces_unified_protected_paths`: failed with `command '/opt/homebrew/bin/python3.11' is not allowlisted` on `work/` heredoc and version probes, and `GuardAttackFiles` failed to block direct `.exactory/store-v2.json` writes.
5. `math_solver_supports_multilevel_nesting_and_spinoff_handoffs`: failed with `native_nesting_depth_exceeded` on grandchild creation and missing `handoff` command.
6. `isolated_same_family_review_tracks_degraded_standing_and_blocks_escalation_and_parent_delivery`: failed with missing `packet_sha256` on `review-packet` and missing `isolated-same-family:` support.
7. `gate_override_never_flips_objective_readiness_and_enforces_instruction_confinement`: failed because `evaluate_research_gate` returned `ready: true` when an override existed or ignored ID-keyed overrides.
8. `math_search_and_check_lookup_resolve_relative_paths_against_workspace`: failed because `math search --workspace-root W --attack-root attack` wrote `tree.json` into `cwd/attack` instead of `W/attack`.
9. `ai_science_lifecycle_subcommands_check_flags_and_multicall_routing_work`: failed on `lab init` followed by `research status` (`store_missing`) and unrecognized lifecycle subcommands.

## GREEN phase and Astra 6.3 review hardening

After implementing the six defect-class fixes, sibling sweeps, all 29 findings (5 P0, 15 P1, 9 P2) from Astra 6.3 (`gpt-6.3-astra`, `xhigh`) Round 1 review, all 22 findings (6 P0, 11 P1, 5 P2) plus Criterion 7 and all 9 Round 3 merge requirements from Astra 6.3 Round 2 review, all 22 findings (6 P0, 12 P1, 4 P2) plus all 19 Round 4 regression requirements from Astra 6.3 Round 3 review, all 20 findings (6 P0, 10 P1, 4 P2) plus every Round 5 regression extension from Astra 6.3 Round 4 review, all 20 findings (4 P0, 12 P1, 4 P2) plus every Section 6 regression extension and Section 7 documentation alignment from Astra 6.3 Round 5 review, all 18 findings (2 P0, 12 P1, 4 P2) plus all Section 4 regression upgrades and sibling fixes from Astra 6.3 Round 6 review, and all 18 findings (3 P0, 11 P1, 4 P2) plus all Section 6 test-quality upgrades and Section 7 merge criteria from Astra 6.3 Round 7 review:

- `cargo test --workspace --locked` passed across `exactory-core`, `exactory-agent`, and `exactory-cli` (including all 10 tests in `v0951_harness_defects.rs`, all 10 tests in `v0951_astra_review_regressions.rs`, all 9 adversarial tests in `v0951_astra_round3_adversarial.rs`, all 18 tests in `v0951_astra_round4_regressions.rs`, all 11 tests in `v0951_astra_round5_regressions.rs`, all 11 tests in `v0951_astra_round6_regressions.rs`, all 8 tests in `v0951_astra_round7_regressions.rs`, all 8 tests in `v0951_astra_round8_regressions.rs`, the `execution.rs` supervised-handshake unit test, all 4 live wiremock tests in `review_runner_wiremock.rs`, all 3 tests in `v0951_harness_cli.rs`, all 24 `docs/research-cli-examples.json` domain validator round-trips, and all existing regression suites).
- `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo fmt --all -- --check`, `! grep -rn '#\[allow(' crates/`, `sh -n` on shell wrappers, `exactory plugin generate --root . --check`, and `git diff --check` all passed.
- Live read-only verification confirmed `./target/release/exactory research --workspace /Users/ryshiro/exactory/exactory-research/studies/haar-purity-subsystem-geometry record-check` passes cleanly on the real event 73 store without modifying any stored bytes.
