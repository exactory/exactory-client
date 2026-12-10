# Exactory in Codex

The Codex plugin uses the same single compiled Rust binary named `exactory`.
The wrappers under `bin/` require no Python or Node.js runtime.

The shared workflows stay under `skills/`.
Generated thin wrappers stay under `codex/skills/`.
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

1. Read the common policy and the shared `SKILL.md` linked from the wrapper in `codex/skills/`.
2. Resolve relative links inside `SKILL.md` from that shared skill directory.
3. Run commands from the user workspace.

The plugin root is the parent directory of `codex/`.
An exported `PATH` does not persist across shell calls.
At the start of each shell call that uses an Exactory command, prepend `<plugin-root>/bin` to `PATH`:

```sh
export PATH="<plugin-root>/bin:$PATH"
exactory whoami
```

Replace `<plugin-root>` with the absolute path of the installed plugin directory.
Quote paths that contain spaces.

## Tool mapping

| Shared instruction or tool | Codex behavior |
| --- | --- |
| `/exactory:<name>` | Read and run the corresponding skill wrapper under `codex/skills/` (linked to `skills/<name>/SKILL.md`) |
| Shell commands | Run the session shell tool with `<plugin-root>/bin` prepended to `PATH` |
| `apply_patch` | The Rust hook adapter inspects the patch and checks each file separately |

## Lifecycle hooks

The Codex manifest points to `codex/hooks.json`, which calls `bin/exactory-hook` and runs `exactory plugin hook --host codex`.
The adapter runs synchronously without an async runtime or a Python interpreter.
For `apply_patch` calls, the adapter checks every target file in the patch before the edit proceeds.
If the `exactory` binary is missing or the input payload is malformed, `PreToolUse` denies the tool call.

## Maintain generated files

After you edit a hook definition or skill description, regenerate and check the files from the plugin root:

```sh
exactory plugin generate --root .
exactory plugin generate --root . --check
```

The `--check` flag writes no files.
If any generated file is missing or outdated, the command exits nonzero.
