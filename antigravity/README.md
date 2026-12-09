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

## Maintain generated files

After you edit a hook definition or skill description, regenerate and check the files from the plugin root:

```sh
exactory plugin generate --root .
exactory plugin generate --root . --check
agy plugin validate .
```
