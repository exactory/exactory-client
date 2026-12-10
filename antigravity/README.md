# Exactory in Antigravity

The Antigravity plugin uses a single compiled Rust binary named `exactory`.
The plugin has no Python or Node.js runtime dependency.

The shared workflows stay under `skills/`.
The common policy is in the [research constitution](../RESEARCH_CONSTITUTION.md).
The managed workflow documents are in [research-workflow.md](../docs/research-workflow.md), [research-decisions.md](../docs/research-decisions.md), and [research-cli.md](../docs/research-cli.md).

POSIX shell wrappers under `bin/` resolve the `exactory` binary in this order:

1. `EXACTORY_BIN`
2. `bin/exactory-native`
3. `target/release/exactory`
4. `~/.local/bin/exactory`
5. `PATH`

The improvement loop requires Git.
Paper workflows that compile a PDF require a LaTeX compiler.

## Install the binary

From the plugin root, install the native binary into `bin/exactory-native`:

```sh
./scripts/install.sh --plugin-bin
```

If you prefer to build from source, compile the release binary with Cargo:

```sh
cargo build --release --bin exactory
```

## Automatic updates

In the default `auto` update mode, non-hook commands invoked through `bin/exactory` compare the running binary against `.claude-plugin/plugin.json`. If the versions differ and `EXACTORY_BIN` is unset, `exactory` verifies and installs the declared release into `bin/exactory-native` and re-runs once. Synchronous hook calls through `bin/exactory-hook` never access the network or update state files.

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
export PATH="<plugin-root>/bin:$PATH"
exactory whoami
```

Replace `<plugin-root>` with the absolute path that the `SessionStart` hook prints.
Quote paths that contain spaces.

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

- If the `exactory` binary is missing or the input payload is malformed, `PreToolUse` fails closed and denies the tool call.
- The `agy plugin disable exactory` command turns off the plugin and keeps its files on disk.
- The `PostToolUse` hook queues `.bib` advisories under `<artifactDirectoryPath>/scratch/exactory-advisories/`, and `PreInvocation` flushes them.
- If `fullyIdle` is `false` or `terminationReason` is terminal or canceled, the `Stop` hook bypasses continuation.
- Five shared skills exceed the 24,000-byte inline body cap in Antigravity: `ai-science`, `evaluate`, `math-conjecturer`, `math-solver`, and `verify`. When you use one of those five skills, read the full `skills/<name>/SKILL.md` file with `read_file` line ranges.

## Blind-review credentials and isolation status

Instrumented blind reviews (`bar`, `slate`, `native_math`, `result`, and `adjudicator`) currently support four adapters: `openai`, `anthropic`, `claude-cli`, and `codex-cli`.
Running those reviews from Antigravity requires active OpenAI or Anthropic credentials.
Local `exactory doctor` checks environment variable and binary presence only; run `exactory doctor --check-auth` for non-secret live auth status checks.

Antigravity does not ship a Gemini or local `agy` blind-review adapter yet.
The current `agy --print` interface exposes `--disable-slash-commands`, `--new-project`, and `--sandbox`, without flags matching `--tools ""` or user-config/rule exclusion needed to attest `EXCLUDED_SOURCES` in `crates/exactory-core/src/review.rs`.
Adding a zero-tool Gemini API transport remains an explicit product decision on acceptable blind-review isolation and request attestation.

## Native CLI mapping and store layout notes

The `exactory-research` wrapper forwards legacy hyphenated commands into the nested `exactory` subcommands:

| Legacy `exactory-research` form | Native `exactory` command |
| --- | --- |
| `exactory-research example <OP>` / `--list` | `exactory research example <OP>` / `--list` |
| `exactory-research problem-<subcmd>` | `exactory problem <subcmd>` |
| `exactory-research forming` / `form-outcome` | `exactory problem forming` / `form-outcome` |
| `exactory-research review-<subcmd>` | `exactory review <subcmd>` |
| `exactory-research value-review` | `exactory review value-review` |
| `exactory-research export --kind problem\|problem-override` | `exactory problem export --kind problem\|problem-override` |
| `exactory-research export --kind problem-openness` | `exactory problem openness-export` |
| `exactory-research export --kind outputs` | `exactory research export` |
| `exactory-research collect` | `exactory cohort collect` |

Additional `0.95.0-alpha.3` runtime notes:

- Legacy v0.94.x subcommands `fulltext`, `import-response`, `select-main-capture`, `forming-import`, `gate-override`, and `problem-search-origin` are not exposed in the Rust CLI. Import local PDF, UTF-8 plain text, or ISO-8859-1 (`.tex`/`.ltx`/`.sty`/`.bbl`) files with `exactory research import-fulltext --identifier <arxiv:|crossref:|datacite:|doi:|openalex:|url:>...`. `doi:` identifiers normalize case-insensitively to matching acquired `crossref:` work records, and legacy Latin-1 TeX imports retain raw bytes in `original` while storing a UTF-8 transcoded view in `text` (`source_encoding: "iso-8859-1"`).
- `exactory review probe --execute` and `exactory review run --execute` (alias `--live`) resolve `adapter`, `model`, and HTTP `endpoint` strictly from the stored `review_route` record, reject conflicting `--provider` or `--model` flags before executing, redact inline/masked API keys before emitting errors or persisting `transport_error.message`, and record `provider`, `model`, and `request_digest` on `review_probe_invocation`.
- Antigravity blind-review scope: `antigravity_cli_v1` is intentionally not registered in `REVIEW_ADAPTERS` because `agy --print` (`agy --help`) exposes no `--tools ""` or project-instructions/user-config exclusion flags required to attest `EXCLUDED_SOURCES`. Instrumented blind reviews therefore require OpenAI or Anthropic routes (`openai_responses`, `openai_responses_v1`, `anthropic_messages`, `claude_cli_v1`, `codex_cli_v1`, `codex_cli_framed_v1`, `codex_cli_visual_v1`).
- `exactory problem openness-export --preview` renders the schema-2 openness packet and gap forecast without `assignment_id` or `reviewer_id` and without writing artifacts under `.exactory/`.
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
