# v0.97.1 guard-attack-files non-writing control tools: TDD evidence

Source record: `misc/harness-improvement/20261228121048-guard-attack-files-exit-plan-mode/README.md`.

RED checkpoint: commit `bf39258e` added three failing reproducer tests across `crates/exactory-core/tests/gates_unit.rs`, `crates/exactory-core/tests/plugin_hooks.rs`, and `crates/exactory-cli/tests/plugin_cli.rs`. All three compiled and failed on `0.97.0` (`503e7d74`) because `guard-attack-files` denied `enter_plan_mode`, `exit_plan_mode`, and sibling non-writing host control tools with `policy_denial` / `protected_attack_operation`.

GREEN checkpoint: commit `8680d47e` added `NON_WRITING_CONTROL_TOOL_NAMES` and `is_non_writing_tool_name` in `crates/exactory-core/src/gates.rs` and wired both `evaluate_attack_files_gate_with_plugin_root` and `is_read_only_fallback_action` through it. All three new tests and all existing suites in `gates_unit` (16/16), `plugin_hooks` (25/25), and `plugin_cli` (11/11) passed.

| # | Guarantee | Test target | Type | Result |
| --- | --- | --- | --- | --- |
| 1 | Non-writing host control tools pass `evaluate_attack_files_gate`, `evaluate_pre_tool_gate`, and `is_read_only_fallback_action` with protected-path args, inside managed search trees, and under corrupt `.exactory/math-search.json` | `crates/exactory-core/tests/gates_unit.rs::allows_non_writing_control_tools_and_keeps_mutating_or_unknown_tools_fail_closed` | unit | PASS |
| 2 | Execution, subagent, MCP, unknown, and case-variant tools stay fail-closed with rule `guard-attack-files` | `crates/exactory-core/tests/gates_unit.rs::allows_non_writing_control_tools_and_keeps_mutating_or_unknown_tools_fail_closed` | unit | PASS |
| 3 | Antigravity, Claude Code, and Codex `PreToolUse` `guard-attack-files` wire payloads allow all listed non-writing control tools and deny unsafe/unknown tools with redacted `policy_denial` diagnostics | `crates/exactory-core/tests/plugin_hooks.rs::allows_host_plan_transition_and_ui_control_tools_through_guard_attack_files` | integration | PASS |
| 4 | Both `exactory plugin hook` and `bin/exactory-hook` return exit 0 `{"decision":"allow"}` for Antigravity `exit_plan_mode` referencing protected paths and deny `CustomPatchTool` | `crates/exactory-cli/tests/plugin_cli.rs::allows_antigravity_exit_plan_mode_via_hook_cli_and_denies_unsupported_tool` | CLI integration | PASS |
