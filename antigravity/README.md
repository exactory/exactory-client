# Exactory in Antigravity

The Antigravity plugin uses the same shared skills, commands, and hooks as Claude Code and Codex.
The shared skills stay under `skills/`. The Python commands stay under `bin/`.

Read the [common research constitution](../RESEARCH_CONSTITUTION.md) and the
[managed workflow](../docs/research-workflow.md). For managed author research, read the
[scientific decision lifecycle](../docs/research-decisions.md) and the
[CLI reference](../docs/research-cli.md).

Python 3.9 or later is required for the commands. The improvement loop also requires Git.
Paper workflows that compile a PDF require a LaTeX compiler.

## Run a skill

1. Open the shared `SKILL.md` for the skill, or invoke `/<skill-name>` in chat.
2. Resolve relative links inside `SKILL.md` from that skill directory.
3. Run commands from the user workspace.

The plugin root is the parent of this `antigravity/` directory.
Each `run_command` call starts a new shell session, so an exported `PATH` does not persist.
At the start of each `run_command` call that invokes an Exactory command, prepend `<plugin-root>/bin` to `PATH`:

```sh
export PATH="/absolute/path/to/installed/exactory/bin:$PATH"
exactory whoami
```

Use the path of the installed plugin copy that the `SessionStart` message prints.
`exactory-math skill-dir` prints the shared `math-solver` directory.

## Tool mapping

| Shared instruction | Antigravity tool |
| --- | --- |
| `/exactory:<name>` | Invoke `/<name>` or read `skills/<name>/SKILL.md` |
| Run a shell command | `run_command` (with `PATH` set as above) |
| Write a file | `write_file` |
| Edit a file | `edit_file` |
| Read a file | `read_file` |
| Search the web | `search_web` |
| Ask the user | `ask_question` or a plain message |
| Delegate to a subagent | `invoke_subagent` |

## Independent reviewer routes

This plugin lets Antigravity run Exactory workflows as the host agent.
Verified isolated reviewer transport adapters currently cover `claude_cli_v1` and `codex_cli_*`.
Check the configured route and context evidence before claiming independent review approval.

## Lifecycle hooks and limits

Antigravity reads `hooks.json` directly from the plugin root.
The adapter `antigravity/hook.py` translates Antigravity camelCase tool payloads and responses for the shared scripts in `hooks/`.

- **Missing scripts after an update**: When a plugin update removes the files of a running session, each `PreToolUse` hook exits `0` and returns `{"decision": "deny"}` with the restart notice. Other hook events log the notice to stderr and return `{}`. Start a new session to load the updated plugin.
- **Fail-open host policy**: User and workspace hooks in Antigravity fail open if a hook crashes, times out, or prints invalid JSON.
- **Bibliography advisories**: Antigravity `PostToolUse` hooks do not accept `additionalContext`. When `check_references_edit.py` finds problems in a `.bib` file, the adapter queues the notice under `artifactDirectoryPath/scratch/` and injects it on the next `PreInvocation`.
- **Stop hooks and background work**: When `fullyIdle` is `false` (a background task or subagent is active) or `terminationReason` is `USER_CANCELED`, the `Stop` adapter returns `{}` so the session can wait or stop cleanly.
- **Disable the plugin**: Run `agy plugin disable exactory` to turn off the plugin without removing its files.
- **Large shared skills**: Five shared skills (`ai-science`, `evaluate`, `math-conjecturer`, `math-solver`, `verify`) exceed Antigravity's 24,000-byte inline body cap. When you run those skills, read the remaining lines of `skills/<name>/SKILL.md` with `read_file`.

## Maintain generated files

After you change `hooks/hooks.json` or a shared skill description, regenerate and check the files:

```sh
python3 codex/generate.py
python3 codex/generate.py --check
agy plugin validate .
```
