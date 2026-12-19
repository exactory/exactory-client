# Checking Codex hooks

Use the [Codex installation guide](../../codex/README.md) for a clean
plugin installation or to recover a partial installation. Run these
checks from a reviewed plugin root. Keep the unpacked release intact
while any session is using it.

## Check the Rust plugin

```sh
./bin/exactory --version
./bin/exactory plugin generate --root . --check
```

The 0.95.3 generator checks the launcher, resolver, nine regular-file
compatibility wrappers with executable permissions, Codex skill adapters
and host hook manifests. It writes no files. Check that the installed
`codex/hooks.json` uses the host's plugin root and `bin/exactory-hook`.
A standalone installation of the native CLI alone supplies no host hooks.

In a source checkout, run the Rust adapter and CLI tests.

```sh
cargo test --locked -p exactory-core --test plugin_hooks
cargo test --locked -p exactory-cli --test plugin_cli
```

## Check the host protocol

Use an empty test directory outside research records as the working
directory in each synthetic event. Set `WORKSPACE` to its absolute path
in the JSON below. Pipe one payload at a time to the wrapper from the
plugin root. The payload describes an operation for inspection. The hook
does not run that operation.

```sh
printf '%s\n' '{"cwd":"WORKSPACE","tool_name":"Bash","tool_input":{"command":"pwd"}}' |
  ./bin/exactory-hook codex pre-tool-use guard-attack-files
```

Compare that response with the native entrypoint using the same input.

```sh
printf '%s\n' '{"cwd":"WORKSPACE","tool_name":"Bash","tool_input":{"command":"pwd"}}' |
  ./bin/exactory plugin hook --host codex --event pre-tool-use --plugin-root "$PWD" guard-attack-files
```

Inspect stdout, stderr and exit status separately.

- A normal allow exits 0 with empty stdout. A policy denial can exit 0
  with one JSON document carrying `permissionDecision: "deny"`.
- Repeat with malformed JSON, then a recognized tool missing its command.
  Neither may allow the call. Malformed JSON exits 2 on Codex.
- In 0.95.3, check stderr for a bounded diagnostic identifying the host,
  event, target, classification, code and rule. Check that synthetic
  markers in commands, patches, paths, environment values and session IDs
  never appear. A process failure may require the host's timeout, signal
  or termination status.
- In an isolated fixture, test a protected write and an ordinary write.
  A patch changing bound evidence together with its draft or evaluation
  must fail. Verify file hashes after a refusal. For archive checks use
  the [read-only inspection policy](../../codex/README.md#read-only-archive-inspection).

## Check a real session

Start a fresh Codex session. Review and trust the installed hooks in
`/hooks`. Check for duplicate registrations. Exercise an ordinary tool and
a guarded operation in a test workspace. Verify that SessionStart uses the
expected release, each applicable event runs once, activity is recorded
only when appropriate and Stop returns one decision. Discovery alone
cannot establish that the host ran the hooks.

## Historical compatibility with retained v1 deployments

The former administrator-managed Codex 0.163.0 deployment used
`exactory-runtime`, an approved release registry, immutable
`releases/<sha256>/` bundles and per-account session bindings under
`~/.local/state/exactory-runtime`. Its Python dispatcher and smoke scripts
are absent from the Rust plugin. The Rust installer neither installs system
policy nor migrates those bindings.

Preserve the existing administrator-controlled prefix, approved registry,
private session state and exact release bytes for enrolled sessions.
A newer bundle cannot replace an old digest. Keep the deployment's own
reviewed procedures for recovery and retirement. Avoid enabling duplicate
plugin hooks while retained policy still runs. Test a fresh session after
any approved transition and verify that older sessions retain their
original runtime.
