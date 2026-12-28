# Exactory in Antigravity

The Antigravity plugin uses a single compiled Rust binary named `exactory`.
The plugin has no Python or Node.js runtime dependency.

The shared workflows stay under `skills/`.
The common policy is in the [research constitution](../RESEARCH_CONSTITUTION.md).
The managed workflow documents are in [research-workflow.md](../docs/research-workflow.md), [research-decisions.md](../docs/research-decisions.md), and [research-cli.md](../docs/research-cli.md).

## Install and check the launcher

Use the unified Rust CLI for all new commands. A standalone install with
`./scripts/install.sh` installs one native `exactory` in `$HOME/.local/bin`,
or the directory selected by `EXACTORY_INSTALL_DIR` or `--dest DIR`.
For a clean 0.95.3 plugin installation, start with the complete plugin
release and run these commands from its root.

```sh
./scripts/install.sh --plugin-bin
./bin/exactory --version
./bin/exactory plugin generate --root . --check
```

The plugin uses `bin/exactory`, `bin/_resolve_exactory.sh`, the separate
`bin/exactory-hook` launcher and nine executable regular files for legacy
compatibility aliases. These wrappers dispatch to the same Rust binary.
The installer puts it at `bin/exactory-native`. To build from source, run
`cargo build --release --locked --bin exactory`.

The resolver tries `EXACTORY_BIN`, the plugin's `bin/exactory-native` and
`target/release/exactory`, then `$HOME/.local/bin/exactory` and absolute
PATH entries, in that order. An invalid explicit override stops resolution.
Correct or unset it before retrying. Never point it at a wrapper.

For a partial install, rerun `./scripts/install.sh --plugin-bin` to restore
missing aliases, even if all nine are absent. An older relative link to
`exactory` can still work during an upgrade. For a missing launcher or
helper, an unexpected file or link, or a failed generated-file check,
restore a clean copy of the same plugin release. Do not overwrite an
unknown target. Repeat the checks and start a fresh session. Keep files
used by older sessions until they finish.

The improvement loop requires Git. PDF compilation requires LaTeX.

## Automatic updates

In the default `auto` update mode, non-hook commands invoked through `bin/exactory` compare the running binary against `.claude-plugin/plugin.json` using SemVer precedence (`cmp_precedence`). If the manifest declares a strictly newer version and `EXACTORY_BIN` is unset, `exactory` verifies and installs the declared release into `bin/exactory-native` (probing live `--version` for historical hashless update records so healthy newer binaries are never downgraded) and re-runs once. Running a local binary newer than the manifest never triggers a downgrade or sync notice. HTTP 404 responses for an unpublished release tag enter a 6-hour cooldown, and non-TTY or machine-readable JSON commands suppress startup sync notices on stderr unless `--verbose` is passed. Synchronous hook calls through `bin/exactory-hook` never access the network or update state files.

To change the update mode, run `exactory config set-default --update-mode <auto|ask|off>` or set `EXACTORY_UPDATE_MODE`. To install the plugin manifest binary manually, run `exactory update --plugin-bin` with `EXACTORY_PLUGIN_ROOT` set.

## Run a skill

1. Run `/<name>` in chat, or read `skills/<name>/SKILL.md`.
2. Resolve relative links inside `SKILL.md` from that skill directory.
3. Run commands from the user workspace.

The plugin root is the parent directory of `antigravity/`.
Each `run_command` call starts a new shell session.
An exported `PATH` does not persist across `run_command` calls.
At the start of each `run_command` call that uses an Exactory CLI, prepend `<plugin-root>/bin` to `PATH`:

```sh
export PATH="/absolute/path/to/plugin/bin":"$PATH"; exactory --version
export PATH="/absolute/path/to/plugin/bin":"$PATH"; exactory research status --summary
```

Replace `/absolute/path/to/plugin` with the absolute path that the `SessionStart` hook prints.
Keep the directory quoted, including when it contains spaces. Run the
second example in a research workspace. The launcher preserves the
working directory. No shell profile change is needed.

## Tool mapping

| Shared instruction | Antigravity tool |
| --- | --- |
| `/exactory:<name>` | Run `/<name>` or read `skills/<name>/SKILL.md` |
| Shell commands | `run_command` (with `<plugin-root>/bin` prepended to `PATH`) |
| File edits | `write_file` or `edit_file` |
| File reads | `read_file` |
| Questions | `ask_question` |
| Subagents | `invoke_subagent` |

## Lifecycle hooks and limits

Antigravity reads `hooks.json` from the plugin root.
That configuration calls `bin/exactory-hook`.
The wrapper runs `exactory plugin hook --host antigravity ...` synchronously without an async runtime or a Python interpreter.

- Read the `PreToolUse` JSON decision. Antigravity receives `allow` or
  `deny` on stdout. A policy refusal, missing binary or malformed JSON
  can return a denial with exit 0.
- The `GuardAttackFiles` `PreToolUse` hook enforces direct file-tool writes and structured shell/interpreter screening for `.exactory/` and managed attack records. It allows read-only version probes, plain listing globs, null/fd redirections (`2>/dev/null`, `>&1`), and non-writing host plan-mode and UI control tools (`enter_plan_mode`, `exit_plan_mode`, `ask_question`, `update_steps`). Mutating, subagent, MCP, and unknown tools remain fail-closed. It is a policy screen rather than an OS sandbox, so untrusted child processes remain confined by the staging/execution environment and workspace integrity checks.
- The `agy plugin disable exactory` command turns off the plugin and keeps its files on disk.
- The `PostToolUse` hook queues `.bib` advisories under `<artifactDirectoryPath>/scratch/exactory-advisories/`, and `PreInvocation` flushes them.
- If `fullyIdle` is `false` or `terminationReason` is terminal or canceled, the `Stop` hook bypasses continuation.
- When a skill exceeds the 24,000-byte inline cap, use `read_file` line
  ranges to read its complete `skills/<name>/SKILL.md`.

### Hook diagnostics in 0.95.3

Hooks run synchronously and offline. Stdout is reserved for the host
protocol. A refusal or failure produces a bounded, structured diagnostic
on stderr. Check `host`, `event`, `target`, `classification`, `code`, `rule`
and `exit_code`. The working directory is represented by a redacted
`cwd_id`. Diagnostics omit raw commands, patches, stdin, instructions,
environment values, credentials, session IDs and absolute working paths.

Distinguish `policy_denial` and `invalid_input` from `controller_decision`,
`controller_error`, `resolution_error`, `process_error` and `output_error`.
A recognized operation with a missing or empty command or path is blocked.
Invalid UTF-8 and input over 16 MiB also fail closed. If the process
cannot report a failure, check the host's exit status, timeout or signal.
A denial that cannot reach the host must fail the call.

### Read-only archive inspection

The managed guard permits only these forms with a trusted system `tar`.

```text
tar -tf ARCHIVE [MEMBER]
tar -xOf ARCHIVE MEMBER
```

The first lists entries. The second sends one member to stdout. Use one
simple command and a local regular archive outside managed roots, protected
state, verifier state and generated views. A member is a literal relative
name inside the archive. Ordinary quoting is allowed. Traversal, option-like
names, globbing, substitutions, environment overrides, pipes, chaining,
redirection, extra flags and extraction to disk are excluded. The exception
requires verified root and registry state and unambiguous executable and
archive paths. It never applies through a read-only fallback.

## Blind-review credentials and isolation status

Instrumented blind reviews (`bar`, `slate`, `native_math`, `result`, and `adjudicator`) support eight registered adapters (`REVIEW_ADAPTERS`): `openai_responses`, `openai_responses_v1`, `anthropic_messages`, `gemini_openai_compat`, `claude_cli_v1`, `codex_cli_v1`, `codex_cli_framed_v1`, and `codex_cli_visual_v1`.
The HTTP adapters need `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, or `GEMINI_API_KEY` (`gemini_openai_compat` posts a zero-tool request to the Gemini OpenAI-compatible `/v1/chat/completions` endpoint, tier `harness_constructed_http_wire`, retention control `unsupported_by_wire`). The CLI adapters need a logged-in `claude` or `codex` binary.
Local `exactory doctor` checks environment variable and binary presence only; run `exactory doctor --check-auth` for non-secret live auth status checks (it probes OpenAI and Anthropic keys live and reports `claude_cli` and `codex_cli` from local session files only, without billing or quota).

Antigravity does not ship a local `agy` blind-review adapter.
The current `agy --print` interface (`1.5.31`) exposes `--disable-slash-commands`, `--new-project`, and `--sandbox`, without flags matching `--tools ""` or user-config/rule exclusion needed to attest `EXCLUDED_SOURCES` in `crates/exactory-core/src/review.rs`.
Isolated same-family subagent reviews (fresh `invoke_subagent` conversations, or single-turn `agy --disable-slash-commands --output-format json -p=...` runs from a scratch directory) therefore cannot be recorded as instrumented `cross_family_attested` `value_review` records.
In native `math-solver` objectives, isolated same-family subagent reviews can be recorded through `exactory math search review` with `attestation_id: "isolated-same-family:<id>"` and a verified confined `reviewer.isolated_subagent` artifact (`blind_packet_sha256`, `artifact_path`, `artifact_sha256`, `author_context_excluded: true`); the controller records `standing: "isolated_same_family_review"`, `performer_independence: "isolated_same_family"`, and `independence_standing: "single_family_degraded"` with no instrumented isolation tier, binds any submitted `findings.openness.minimum` to both the referee artifact and workspace store, surfaces closure and supporting review standings separately in `exactory math search status`, `SEARCH_TREE.md`, and `final/math/SUMMARY.md`, and refuses delivering isolated same-family lineage into parent research stores.
In `ai-science` studies, `exactory research manuscript-review` accepts `performer_independence: "isolated_same_family"` with a verified confined `artifact_path` and `artifact_sha256`, deriving `independence_standing: "single_family_degraded"`.
For problem workspaces, archive raw isolated outputs with `exactory research artifact`, label them `isolated_same_family_subagent`, and record auxiliary-claim audits with `performer_independence: "isolated_same_family"` and `verification_standing: "single_family_degraded"`. Readiness and override manifests then report `auxiliary_claim_standing: "single_family_degraded"` instead of `unrefereed_session_only`; this never counts as `cross_family_attested`.
Subagent transport notes: keep inline JSON review replies below about 40 KB (larger replies were truncated near 48 KB), or have the reviewer read a packet file and write its JSON review to a file. When `TypeName: "research"` subagents stall in `thinking` with no output, file-mode `TypeName: "self"` subagents with an explicit model have completed reliably.

## Legacy compatibility aliases

This table translates historical scripts. Use the right column for new
commands. Only supported problem and review subcommands relocate. Check
`exactory problem --help` or `exactory review --help` for the available names.

| Legacy compatibility alias | Unified Rust CLI |
| --- | --- |
| `exactory-check` | `exactory check` |
| `exactory-cohort` | `exactory cohort` |
| `exactory-derive` | `exactory derive` |
| `exactory-draft` | `exactory draft` |
| `exactory-lab` | `exactory lab` |
| `exactory-math` | `exactory math` |
| `exactory-problem` | `exactory problem` |
| `exactory-review` | `exactory review` |
| `exactory-research` | `exactory research` except for the relocations below |
| `exactory-research problem-<command>` | `exactory problem <command>` |
| `exactory-research forming` | `exactory problem forming` |
| `exactory-research form-outcome` | `exactory problem form-outcome` |
| `exactory-research review-<command>` | `exactory review <command>` |
| `exactory-research value-review` | `exactory review value-review` |
| `exactory-research review-budget` | `exactory review budget` |
| `exactory-research budget` | `exactory research budget` |
| `exactory-research strategy-packet` | `exactory review strategy-packet` |
| `exactory-research export --kind problem` | `exactory problem export --kind problem` |
| `exactory-research export --kind problem-override` | `exactory problem export --kind problem-override` |
| `exactory-research export --kind problem-openness` | `exactory problem openness-export` |
| `exactory-research export --kind outputs` | `exactory research export` |
| `exactory-research --workspace W collect` | `exactory cohort collect --workspace W` |

## Store and review notes

Additional `0.95.2` runtime notes:

- `codex_cli_v1`, `codex_cli_framed_v1`, and `codex_cli_visual_v1` pin the audited Codex CLI `0.177.4` startup declaration tuples (`gpt-6.3-astra` / `gpt-6.2-astra` / `gpt-6.2-sol` and `gpt-6-astra` / `gpt-6.1-sol`) while keeping `0.159.2`, `0.162.1`, `0.167.0`, and `0.174.0` rollouts verifiable offline.
- `exactory math search review-packet` with no positional target normalizes `target_id` and `subject_envelope.target_id` to `objective_id`; `exactory math search status`, `SEARCH_TREE.md`, and `final/math/SUMMARY.md` surface review standings (`verified_assignment`, `isolated_same_family_review`, `local_unattested_review`) with closure and supporting reviews separated; and `exactory math search replan` and `exactory math journal add` accept an optional bounded `literature_pivot_check` provenance object for phase-pivot literature checks.
- Legacy v0.94.x subcommands `fulltext`, `import-response`, `select-main-capture`, `forming-import`, and `problem-search-origin` are not exposed in the Rust CLI. Import local PDF, UTF-8 plain text, or ISO-8859-1 (`.tex`/`.ltx`/`.sty`/`.bbl`) files with `exactory research import-fulltext --identifier <arxiv:|crossref:|datacite:|doi:|openalex:|url:>... --file <PATH> --saved-by <WHO> --obtained-from <URL> --obtained-at <RFC3339> --statement <TEXT> --request-id <ID> [--expected-revision N] [--check]`. The four provenance flags `--saved-by`, `--obtained-from`, `--obtained-at`, and `--statement` are required. The import always records `version_id` (arXiv imports no longer store `null`). `doi:` identifiers normalize case-insensitively to matching acquired `crossref:` work records, and legacy Latin-1 TeX imports retain raw bytes in `original` while storing a UTF-8 transcoded view in `text` (`source_encoding: "iso-8859-1"`).
- `exactory research` exposes the `ai-science` lifecycle subcommands (`intent`, `target`, `grand-challenge`, `standards`, `rationale`, `innovation`, `context`, `depth`, `strategy`, `work-item`, `research-lead`, `research-decision`, `source-impact`, `result`, `assess`, `manuscript`, `manuscript-review`, `manuscript-prediction`, `contribution-analysis`, `publication-scope`, `select-publication-scope`, `scoped-review`, `budget`, `gate-override`, `gate-auto-pass`, and `reconcile-run`). `gate-override` validates a workspace-confined instruction file under `context/` without flipping objective gate `ready` from `false` to `true`, `gate-auto-pass` refuses untrusted caller-supplied `stop_id` values, and `reconcile-run` recovers or flags interrupted `execute-run` attempts without re-running completed work. `exactory research init`, `artifact`, `bind-run`, `gate-override`, `manuscript-review`, `problem init`, `review probe` (file mode), and `review run` (file mode) support non-mutating `--check`. File-mode `review probe`, `review run`, and `review output-correction` record `origin: "imported"` and never count as harness-instrumented route verification or cross-family attestation.
- `exactory lab init` and `exactory draft init` initialize `.exactory/store-v2.json` alongside `.exactory/study.json` and `.exactory/draft.json` under a workspace initialization lock. `exactory math --workspace-root <DIR>` is global across `math` subcommands and resolves relative `--attack-root` paths against `<DIR>`. Managed math search supports multi-level `native_parent` nesting (up to depth 32), recoverable projections, typed native `FINISHED.json` synchronization via `exactory math search reconcile` (supporting `--check`), and standalone spin-off recording via `exactory math search handoff`.
- `exactory research query` runs live paced queries for `arxiv` (endpoint `atom`), `crossref` and `openalex` (endpoint `works`), and `hexagon` (`works` or `atom`); run `exactory research query --list-providers` for the current list and `--check` to validate a query without HTTP or store writes. Zero-hit captures record `verdict: "unscreened"`. Hexagon matches literal contiguous substrings without punctuation folding, so prefer short single tokens; the client limit is 50 bytes, and the live server may reject patterns longer than 32 characters. Other registries are acquire-only (`exactory research acquire --provider P --identifier ID --request-id ID`), which returns `title`, `authors`, `primary_category`, and `encoding_warnings`.
- `exactory research read` rejects `inspections[].link` entries whose `version_id`, `source_id`, or `artifact.sha256` belong to a different work (`reading_inspection_mismatch`); do not copy inspections between readings.
- `exactory review probe --execute` and `exactory review run --execute` (alias `--live`) resolve `adapter`, `model`, and HTTP `endpoint` strictly from the stored `review_route` record, reject conflicting `--provider` or `--model` flags before executing, redact inline/masked API keys before emitting errors or persisting `transport_error.message`, and record `provider`, `model`, and `request_digest` on `review_probe_invocation`.
- Antigravity blind-review scope: `antigravity_cli_v1` is intentionally not registered in `REVIEW_ADAPTERS` because `agy --print` (`agy --help`) exposes no `--tools ""` or project-instructions/user-config exclusion flags required to attest `EXCLUDED_SOURCES`. Instrumented blind reviews therefore use one of the eight registered routes (`openai_responses`, `openai_responses_v1`, `anthropic_messages`, `gemini_openai_compat`, `claude_cli_v1`, `codex_cli_v1`, `codex_cli_framed_v1`, `codex_cli_visual_v1`).
- `exactory problem openness-export --preview` renders the openness packet (`openness-minimum-v3` by default) and gap forecast without `assignment_id` or `reviewer_id` and without writing artifacts under `.exactory/`. `--spec` is optional with `--preview`; without it the packet binds the current statement and lists every search as a gap. Formulations match the core `statement` (the part before `\n\n---\n\n`) or a neighbour. A bound search matches when its `question` or one of its `queries` equals the formulation after whitespace normalization, or when the binding carries a non-empty `coverage_note` explaining how a short keyword search covers it.
- `exactory problem openness` accepts `--assignment-id` or `--file` (`{"assignment_id": ...}`) and `--check`.
- `exactory problem readiness` prints JSON and exits 0 when `ready` is true and 1 when `ready` is false (including the terminal `problem_already_posted` state); under `set -e`, capture the JSON with `|| true` and read `ready`.
- `exactory problem citation-metadata --file F` records provenance-backed UTF-8 `title`, `authors`, and `year` for an acquired work (title bytes must match the cited source artifact); export `citations.json` then uses them, which repairs upstream `U+FFFD` metadata. `exactory check lookup` reports `U+FFFD` and mojibake as non-blocking warnings.
- `exactory post-problem --paper` accepts only arXiv identifiers and Zenodo DOIs or record URLs (journal DOIs belong in `--citations-file`); unsupported values fail locally before any request. `--preflight-only` runs the render preflight without a receipt or creation request, and a `--receipt-file` left in `rejected_rate_limited` may be reused for the retry.
- `exactory problem export --kind problem` requires `readiness.ready == true`; `--kind problem-override` exports unready override bundles with `export_kind: "problem-override"` and full `readiness.json` (refused by `exactory problem posted`). Exports emit `statement.json`, `readiness.json`, `value.json`, `title.txt`, `statement.md` (joining `statement` and `statement_details` with `\n\n---\n\n`), `resolution-criteria.md`, `motivation.md`, `changes-if-resolved.md`, `current-state.md`, post-ready `citations.json` (`[{"citation", "locator"}]`), `citation-bindings.json`, `citation-refs.json` (`[{"bibliography": {...}}]`), and `manifest.json` under `final/problem/exports/<short_digest>/`.
- `exactory problem post-external` accepts `--check` for dry-run validation without incrementing the store revision and checks that `statement_digest` matches the canonical `problem_statement.statement_digest` (`manifest.statement_digest`), not `manifest.files["statement.json"]`.
- `exactory research example problem-attempt-literature` (or `problem_attempt_literature`) prints a `kind: "literature"` attempt template with full-text `{"reading_id", "version_id"}` entries.
- `fulltext_capture` records store extracted text artifact metadata at `value.text.path` (and raw files at `value.original.path`), unlike `local_artifact`, which stores it at `value.artifact.path`.

## Maintain generated files

After you edit a hook definition or skill description, regenerate and check the files from the plugin root:

```sh
exactory plugin generate --root .
exactory plugin generate --root . --check
agy plugin validate .
```

The read-only generator check validates 17 Codex skill wrappers, three hook
manifests and nine executable compatibility wrappers. It checks the launcher
and helper too. A missing, stale or incorrectly packaged file fails the check.
