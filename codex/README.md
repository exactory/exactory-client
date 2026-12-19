# Exactory in Codex

The Codex plugin uses the same single compiled Rust binary named `exactory`.
The wrappers under `bin/` require no Python or Node.js runtime.

The shared workflows stay under `skills/`.
Generated thin wrappers stay under `codex/skills/`.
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

In the default `auto` update mode, non-hook commands invoked through `bin/exactory` compare the running binary against `.claude-plugin/plugin.json`. If the manifest declares a newer version and `EXACTORY_BIN` is unset, `exactory` verifies and installs the declared release into `bin/exactory-native` and re-runs once. Synchronous hook calls through `bin/exactory-hook` never access the network or update state files.

To change the update mode, run `exactory config set-default --update-mode <auto|ask|off>` or set `EXACTORY_UPDATE_MODE`. To install the plugin manifest binary manually, run `exactory update --plugin-bin` with `EXACTORY_PLUGIN_ROOT` set.

## Run a skill

1. Read the common policy and the shared `SKILL.md` linked from the wrapper in `codex/skills/`.
2. Resolve relative links inside `SKILL.md` from that shared skill directory.
3. Run commands from the user workspace.

The plugin root is the parent directory of `codex/`.
An exported `PATH` does not persist across shell calls.
At the start of each shell call that uses an Exactory command, prepend `<plugin-root>/bin` to `PATH`:

```sh
export PATH="/absolute/path/to/plugin/bin":"$PATH"; exactory --version
export PATH="/absolute/path/to/plugin/bin":"$PATH"; exactory research status --summary
```

Replace `/absolute/path/to/plugin` with the absolute path of the installed plugin directory.
Keep the directory quoted, including when it contains spaces. Run the
second example in a research workspace. The launcher preserves the
working directory. No shell profile change is needed.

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
Separate changes to unit metadata or evidence from changes to its draft
or evaluation. Run `exactory math check-unit SLUG N` between edits.

A normal Codex `PreToolUse` allow has empty stdout. A policy denial can
exit 0 with `permissionDecision: "deny"` in the host response. A missing
binary or malformed JSON blocks the request with exit 2.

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

## Maintain generated files

After you edit a hook definition or skill description, regenerate and check the files from the plugin root:

```sh
exactory plugin generate --root .
exactory plugin generate --root . --check
```

The read-only check covers 17 Codex skill wrappers, three hook manifests
and nine executable compatibility wrappers. It also checks the launcher
and helper. Missing, stale or incorrectly packaged files fail the check.
See [hook checks](../docs/testing/codex-managed-hooks.md) for smoke tests.
