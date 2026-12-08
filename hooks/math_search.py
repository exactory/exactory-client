#!/usr/bin/env python3
"""Shared host normalization and pointer discovery, without controller semantics.

Only reported direct file/shell operations are checked. Unreported nested tools
and arbitrary JavaScript or shell programs are not an enforcement boundary.
"""

from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import tempfile
import time
import uuid

CONTROLLER_TIMEOUT = 20
# The longest file name, in bytes, that the supported hosts' file systems (APFS, ext4) accept.
NAME_MAX = 255
LAUNCHER = Path(__file__).resolve().parents[1] / "bin/exactory-math"
sys.path.insert(0, str(LAUNCHER.parent.parent / "skills/math-solver/harness"))
from search_controller.runtime import WRITER_RUNTIME_FILENAME, is_runtime_identity, read_runtime_identity

_SHELL_NAMES = {"Bash", "exec_command", "functions.exec_command"}
_FILE_NAMES = {"Write", "Edit", "Delete", "Read"}
SHELL_SEPARATORS = {";", "&&", "||", "|", "&"}
READ_ONLY_TOOLS = {"Read", "Glob", "Grep", "WebSearch", "WebFetch", "ToolSearch"}
READ_ONLY_COMMANDS = {"cat", "ls", "rg", "grep", "head", "tail", "wc", "pwd", "printf", "echo", "du"}
READ_ONLY_FALLBACK_COMMANDS = READ_ONLY_COMMANDS - {"rg", "printf", "pwd"}
CANNOT_CHECK_GUIDANCE_MSG = (
    "The guard still passes `Read`, `Glob`, `Grep`, `WebSearch`, `WebFetch` and `ToolSearch`. "
    "It also passes shell commands made only of `cat`, `ls`, `grep`, `head`, `tail`, `wc`, `echo` or `du` "
    "with plain arguments (no `$`, `*`, `?`, `[`, parentheses, braces, redirection or assignment, even quoted). "
    "Tell the user which call was denied and quote the diagnostic. Only the user can do the rest. "
    "`/cd <path>` to a directory outside the workspace that holds the record lets unrelated work continue, "
    "but other calls that name the record stay denied. To work in the record, the user can disable the plugin. "
    "On Claude Code, the user runs `/plugin disable exactory@exactory-ai`, then `/reload-plugins --force`. "
    "On Codex, the user disables the Exactory hooks in `/hooks`. "
    "An administrator-managed plugin or hook cannot be disabled this way."
)


class ManagedError(ValueError):
    """A recognized managed operation needs explicit recovery or a direct call."""


class ControllerReadError(ManagedError):
    """The installed runtime cannot read a record of unknown or different origin."""


# From Python 3.14 on, pathlib's exists(), is_file(), is_dir() and is_symlink() return False on every OSError
# (the pathlib reference, "Querying file type and status"). Discovery reads status directly on every version
# to distinguish expected absence from an unexpected check failure. Absence includes ENAMETOOLONG: a path
# too long to stat names no existing file. PermissionError and every other unexpected check failure still raise.
_ABSENT_ERRNOS = frozenset({errno.ENOENT, errno.ENOTDIR, errno.EBADF, errno.ELOOP, errno.ENAMETOOLONG})


def _read_mode(path, follow_symlinks=True):
    """The st_mode of `path`, or None for expected absence, including ENAMETOOLONG.

    A path too long to stat names no existing file; unexpected check failures still propagate.
    """
    try:
        return os.stat(path, follow_symlinks=follow_symlinks).st_mode
    except OSError as error:
        if error.errno in _ABSENT_ERRNOS:
            return None
        raise
    except ValueError:
        return None  # a path the OS cannot represent, such as one with an embedded null byte


def path_exists(path):
    return _read_mode(path) is not None


def is_regular_file(path):
    mode = _read_mode(path)
    return mode is not None and stat.S_ISREG(mode)


def is_directory(path):
    mode = _read_mode(path)
    return mode is not None and stat.S_ISDIR(mode)


def is_symlink(path):
    mode = _read_mode(path, follow_symlinks=False)
    return mode is not None and stat.S_ISLNK(mode)


def _unique(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ManagedError("Duplicate JSON field: " + key)
        value[key] = item
    return value


def read_json(path):
    if path.is_symlink():
        raise ManagedError("Managed pointer cannot be a symlink: " + str(path))
    return json.loads(path.read_text(), object_pairs_hook=_unique,
                      parse_constant=lambda value: (_ for _ in ()).throw(ManagedError("Invalid JSON constant")))


def normalize(payload):
    result = dict(payload)
    tool = payload.get("tool_name")
    raw = payload.get("tool_input", {})
    if tool in _SHELL_NAMES and isinstance(raw, dict):
        command = raw.get("cmd", raw.get("command"))
        workdir = raw.get("workdir", payload.get("cwd") or ".")
        if isinstance(workdir, str):
            result["cwd"] = str(resolve(workdir, Path(payload.get("cwd") or ".")))
        result["tool_name"] = "Bash"
        result["tool_input"] = {"command": command}
    return result


def resolve(raw, cwd):
    # Keep lexical owned paths visible even if a target is a symlink.
    return Path(os.path.abspath(str(cwd / raw)))


def session_id(payload):
    identity = payload.get("session_id")
    return (payload.get("_math_host", "claude") + ":" + identity
            if isinstance(identity, str) and identity.strip() else None)


def build_shell_lexer(command):
    lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|<>")
    lexer.whitespace_split = True
    lexer.commenters = ""
    return lexer


def shell_tokens(command):
    if not isinstance(command, str):
        raise ManagedError("Unsupported shell payload; use a direct exec_command with cmd and workdir")
    bootstrap = re.match(r'^\s*export PATH=([^;\n]+)[;\n]\s*', command)
    if bootstrap:
        value = bootstrap.group(1).replace('"', "").replace("'", "")
        if not value.endswith(":$PATH") or "$" in value[:-5] or "`" in value:
            raise ManagedError("Unsupported PATH bootstrap; use the documented direct command")
        command = command[bootstrap.end():]
    if any(character in command for character in ("\n", "\r", "$", "`")):
        raise ManagedError("Shell expansion and multiline programs are unsupported; use a direct command and a spec file")
    lexer = build_shell_lexer(command)
    return list(lexer)


def iter_simple_commands(tokens, separator_positions):
    start = 0
    while start < len(tokens):
        end = next((i for i in range(start, len(tokens)) if i in separator_positions), len(tokens))
        command = start
        data_position = None
        while command < end and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", tokens[command]):
            command += 1
        if command < end and Path(tokens[command]).name == "env":
            command += 1
            while command < end and (tokens[command].startswith("-")
                                     or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", tokens[command])):
                if tokens[command] in {"-u", "--unset", "-C", "--chdir"}:
                    command += 1
                command += 1
        if command < end:
            executable = Path(tokens[command]).name
            is_python = re.fullmatch(r"python(?:[0-9]+(?:\.[0-9]+)*)?", executable) is not None
            flags = ({"-c", "-m"} if is_python else
                     {"-c"} if executable in {"sh", "bash", "zsh", "dash", "ksh"} else
                     {"-e", "--eval", "-p", "--print"} if executable in {"node", "nodejs"} else set())
            for position in range(command + 1, end):
                if tokens[position] in flags and position + 1 < end:
                    data_position = position + 1
                    break
                if not tokens[position].startswith("-"):
                    break
            if is_python:
                command += 1
                while command < end and tokens[command].startswith("-"):
                    if tokens[command] in {"-c", "-m", "--", "-h", "--help", "-V", "--version"}:
                        break
                    if tokens[command] in {"-W", "-X", "--check-hash-based-pycs"}:
                        command += 1
                    command += 1
                if command < end and tokens[command] == "--":
                    command += 1
        yield start, command, end, data_position
        start = end + 1


def is_read_only(payload):
    """Recognize calls that can still run when the file guard cannot check them."""
    try:
        payload = normalize(payload)
        if payload.get("tool_name") in READ_ONLY_TOOLS:
            return True
        if payload.get("tool_name") != "Bash":
            return False
        command = payload["tool_input"]["command"]
        # shell_tokens accepts a PATH bootstrap for normal managed commands;
        # the fallback accepts neither that assignment nor expansions or newlines.
        if any(character in command for character in ("\n", "\r", "$", "`")):
            return False
        tokens = shell_tokens(command)
        allowed_separators = {";", "&&", "||", "|"}
        if not tokens or tokens[-1] in allowed_separators or any(
                (re.fullmatch(r"[;&|<>]+", token) and token not in allowed_separators)
                or any(character in token for character in "(){}") for token in tokens):
            return False
        separators = {index for index, token in enumerate(tokens) if token in allowed_separators}
        for start, command, end, _ in iter_simple_commands(tokens, separators):
            if start != command or command >= end:
                return False
            executable = tokens[command]
            arguments = tokens[command + 1:end]
            if executable not in READ_ONLY_FALLBACK_COMMANDS or any(
                    any(character in token for character in "*?[") for token in arguments):
                return False
        return True
    except Exception:
        return False


def argument_data(tokens):
    """Locate interpreter source/module arguments without interpreting their code.

    A program passed to -c/-e is an argument value, never a filesystem operand.
    Other explicit paths and the actual working directory remain discoverable.
    Managed arbitrary code is still rejected by guard's supported-command check.
    """
    separator_positions = {index for index, token in enumerate(tokens) if token in SHELL_SEPARATORS}
    return {data_position for _, _, _, data_position in iter_simple_commands(tokens, separator_positions)
            if data_position is not None}


def is_path_candidate(candidate):
    # A token with a component longer than any file name names no file; free text with a slash is one.
    return ("\n" not in candidate and "\x00" not in candidate
            and all(len(os.fsencode(part)) <= NAME_MAX for part in candidate.split("/")))


def operation_paths(payload):
    tool = payload.get("tool_name")
    raw = payload.get("tool_input")
    cwd = Path(payload.get("cwd") or ".").resolve()
    if isinstance(raw, dict) and tool in _FILE_NAMES and isinstance(raw.get("file_path"), str):
        return [resolve(raw["file_path"], cwd)]
    if tool == "Bash" and isinstance(raw, dict):
        try:
            tokens = shell_tokens(raw.get("command"))
        except (ValueError, TypeError):
            return []
        paths = []
        data = argument_data(tokens)
        for index, token in enumerate(tokens):
            if index in data:
                continue
            if not token or token.startswith("-") or token in {";", "&&", "|", ">", ">>", "<"}:
                continue
            candidate = token.split("=", 1)[-1] if token.startswith(("of=", "if=")) else token
            if is_path_candidate(candidate):
                paths.append(resolve(candidate, cwd))
        return paths
    return []


def _validate_identity(value):
    if (not isinstance(value, dict) or set(value) != {"path", "objective_id", "contract_digest"}
            or not all(isinstance(item, str) and item for item in value.values())
            or not Path(value["path"]).is_absolute()
            or not re.fullmatch(r"[0-9a-f]{64}", value["contract_digest"])):
        raise ManagedError("Malformed registered root identity")


def discover(payload, paths=None):
    paths = operation_paths(payload) if paths is None else paths
    cwd = Path(payload.get("cwd") or ".").resolve()
    roots, registries, bindings, direct = {}, set(), [], set()
    starts = [cwd, *[path.parent for path in paths]]
    visited = set()
    for start in starts:
        for parent in (start, *start.parents):
            if parent in visited:
                continue
            visited.add(parent)
            tree = parent / ".search/tree.json"
            if path_exists(tree) or is_symlink(tree):
                canonical = parent.resolve()
                roots.setdefault(canonical, None)
                direct.add(canonical)
            pointer = parent / ".exactory/math-search.json"
            explicit_registration = pointer in paths or pointer.with_suffix(".lock") in paths
            if not path_exists(pointer) and not is_symlink(pointer):
                continue
            if is_symlink(pointer.parent):
                if parent != cwd and not explicit_registration:
                    continue
                raise ManagedError("Discovery directory is a symlink; recover registration")
            try:
                value = read_json(pointer)
            except (OSError, ValueError):
                if parent != cwd and not explicit_registration:
                    continue
                raise
            if (not isinstance(value, dict) or set(value) != {"schema_version", "roots", "sessions"}
                    or type(value["schema_version"]) is not int or value["schema_version"] != 1
                    or not isinstance(value["roots"], list) or not isinstance(value["sessions"], dict)):
                if parent != cwd and not explicit_registration:
                    continue
                raise ManagedError("Malformed discovery registry; recover registration")
            applicable = parent == cwd or explicit_registration or any(
                isinstance(item, dict) and isinstance(item.get("path"), str)
                and any(is_same_or_ancestor(Path(item["path"]), path) for path in [cwd, *paths])
                for item in value["roots"])
            if not applicable:
                continue
            registries.add(pointer)
            seen = set()
            for identity in value["roots"]:
                _validate_identity(identity)
                root = Path(identity["path"])
                if root in seen or root.resolve() != root or (root in roots and roots[root] not in (None, identity)):
                    raise ManagedError("Conflicting registered root identity")
                seen.add(root)
                roots[root] = identity
            for key, pointer_entry in value["sessions"].items():
                if (not isinstance(key, str) or not re.match(r"^(codex|claude|antigravity):.+", key)
                        or not isinstance(pointer_entry, dict) or set(pointer_entry) != {"generation", "target"}
                        or not isinstance(pointer_entry["generation"], str)
                        or not re.fullmatch(r"[0-9a-f]{64}", pointer_entry["generation"])):
                    raise ManagedError("Malformed session discovery pointer")
                target = pointer_entry["target"]
                if target is not None:
                    if not isinstance(target, dict) or set(target) != {"root", "focus_request_id"}:
                        raise ManagedError("Malformed focus target")
                    _validate_identity(target["root"])
                    if target["root"] not in value["roots"] or not isinstance(target["focus_request_id"], str) or not target["focus_request_id"]:
                        raise ManagedError("Unregistered session focus target")
                if key == session_id(payload):
                    bindings.append(target)
    return {"roots": roots, "registries": registries, "bindings": bindings, "direct": direct}


def is_same_or_ancestor(root, path):
    return path == root or root in path.parents


def workspace_for(path):
    for directory in (path, *path.parents):
        if is_regular_file(directory / "problem.json") and (directory.parent.name == "attack"
                or path_exists(directory.parent / ".search/tree.json")):
            return directory
    return None


def read_writer_runtime(root):
    try:
        if (root / ".search").is_symlink():
            return None
        runtime = read_json(root / ".search" / WRITER_RUNTIME_FILENAME)
    except (OSError, ValueError, RecursionError):
        return None
    return runtime if is_runtime_identity(runtime) else None


def describe_runtime(runtime):
    return ("Exactory " + runtime["plugin_version"] + " (controller sha256 " + runtime["controller_digest"]
            + ", launcher " + runtime["launcher"] + ")")


def raise_controller_error(root, diagnostic):
    installed = read_runtime_identity(LAUNCHER)
    recorded = read_writer_runtime(root)
    if recorded is None:
        raise ControllerReadError("The installed controller " + describe_runtime(installed)
                                  + " cannot read this record: " + diagnostic
                                  + ". No writer runtime identity is recorded; use the runtime that wrote the record.")
    if any(recorded[field] != installed[field] for field in ("plugin_version", "controller_digest")):
        command = shlex.join([sys.executable, recorded["launcher"], "--attack-root", str(root), "search"])
        raise ControllerReadError("The installed controller " + describe_runtime(installed)
                                  + " cannot read a record written by " + describe_runtime(recorded) + ": " + diagnostic
                                  + ". Run the search command under the recorded runtime: " + command + " <command>.")
    raise ManagedError("Controller recovery required: " + diagnostic)


def controller_call(root, command, spec=None, session=None, focus=None, identity=None, *, deadline=None):
    if deadline is None:
        deadline = time.monotonic() + CONTROLLER_TIMEOUT

    def invoke_controller(command_argv):
        try:
            remaining_timeout = deadline - time.monotonic()
            if remaining_timeout <= 0:
                raise subprocess.TimeoutExpired(command_argv, CONTROLLER_TIMEOUT)
            return subprocess.run(command_argv, capture_output=True, text=True, timeout=remaining_timeout)
        except subprocess.SubprocessError as error:
            raise ManagedError("Controller recovery required after bounded invocation failed: " + str(error)) from error

    argv = [sys.executable, str(LAUNCHER), "--attack-root", str(root), "search", command, "--json"]
    with tempfile.TemporaryDirectory(prefix="math-hook-") as temporary:
        if spec is not None:
            path = Path(temporary) / "spec.json"
            path.write_text(json.dumps(spec))
            argv += ["--spec", str(path), "--internal", "--request-id", "hook-" + uuid.uuid4().hex]
        if session is not None:
            argv += ["--session-id", session]
        if focus is not None:
            argv += ["--focus-request-id", focus]
        if identity is not None:
            argv += ["--objective-id", identity["objective_id"], "--contract-digest", identity["contract_digest"]]
        process = invoke_controller(argv)
    if process.returncode:
        diagnostic = process.stderr.strip() or "no diagnostic"
        if command != "guard-status" or any(value is not None for value in (spec, session, focus, identity)):
            status_argv = [sys.executable, str(LAUNCHER), "--attack-root", str(root), "search", "guard-status", "--json"]
            status_process = invoke_controller(status_argv)
            if not status_process.returncode:
                raise ManagedError("Controller recovery required: " + diagnostic)
            diagnostic = status_process.stderr.strip() or "no diagnostic"
        raise_controller_error(root, diagnostic)
    result = json.loads(process.stdout, object_pairs_hook=_unique)
    if not isinstance(result, dict):
        raise ManagedError("Controller returned an unsupported JSON response; recover the controller")
    return result


def selected_root(payload, discovery):
    if session_id(payload) is None:
        raise ManagedError("Explicit session focus is required; missing host identity cannot authorize continuation")
    bindings = discovery["bindings"]
    if bindings:
        first = bindings[0]
        if first is None or any(value != first for value in bindings):
            raise ManagedError("Session focus is ambiguous or cleared; issue explicit search focus")
        root = Path(first["root"]["path"])
        if discovery["direct"] - {root}:
            raise ManagedError("Session focus conflicts with the current root; issue explicit search focus")
        return root, first["focus_request_id"], first["root"]
    if len(discovery["direct"]) == 1:
        root = next(iter(discovery["direct"]))
        return root, None, discovery["roots"][root]
    raise ManagedError("Explicit session focus is required; no unique binding was registered")


def context(event, message):
    return {"hookSpecificOutput": {"hookEventName": event, "additionalContext": "[math-solver] " + message}}


def lifecycle(payload, stop=False):
    event = "Stop" if stop else "SessionStart"
    try:
        found = discover(payload)
        if not found["roots"]:
            return None
        if stop and not found["bindings"] and not found["direct"]:
            return None
        root, focus, identity = selected_root(payload, found)
        session = session_id(payload)
        spec = None
        if stop:
            spec = {"delivery_id": payload.get("delivery_id"), "session_id": session,
                    "turn_id": payload.get("turn_id"), "stop_hook_active": payload.get("stop_hook_active")}
        result = controller_call(root, "hook-stop" if stop else "next", spec, session, focus, identity)
        if not stop:
            if result.get("kind") == "ended":
                return None
            return context(event, "Resume /exactory:math-solver at stage 0 from controller next: " + json.dumps(result))
        decision = result["decision"]
        if decision["kind"] == "continue":
            return {"decision": "block", "reason": "[math-solver] Continue the focused objective from controller next: " + json.dumps(decision["action"])}
        if decision["kind"] == "summary_then_stop":
            return {"decision": "block", "reason": "[math-solver] Objective continuation safety cap reached. Summarize progress once, then stop. Explicit operator search resume is required."}
        return None
    except ControllerReadError as error:
        return context(event, str(error))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        return context(event, "Recovery or explicit focus is required: " + str(error))


def guard(payload):
    """Return a managed denial reason, or None; legacy gates handle unmanaged nodes."""
    deadline = time.monotonic() + CONTROLLER_TIMEOUT
    payload = normalize(payload)
    inputs = [normalize(item) for item in payload.get("_math_guard_batch", [payload])]
    targets = []
    for item in inputs:
        paths = operation_paths(item)
        for path in tuple(paths):
            try:
                canonical = path.resolve()
            except OSError as error:
                if error.errno in _ABSENT_ERRNOS:
                    continue
                raise
            if canonical != path:
                paths.append(canonical)
        targets.append(paths)
    found = discover(payload, [path for paths in targets for path in paths])
    queried = set()
    for item, paths in zip(inputs, targets):
        tool = item.get("tool_name")
        cwd = Path(item.get("cwd") or ".").resolve()
        raw = item.get("tool_input")
        relevant = {root for root in found["roots"] if any(is_same_or_ancestor(root, path) for path in paths)}
        visible = json.dumps(raw)
        visible_roots = {root for root in found["roots"] if str(root) in visible
                         or os.path.relpath(root, cwd) + "/" in visible}
        if tool in READ_ONLY_TOOLS:
            continue
        if tool not in _FILE_NAMES | {"Bash"}:
            if visible_roots or any(is_same_or_ancestor(root, cwd) for root in found["roots"]):
                return ("Unsupported managed payload; use a direct apply_patch or exec_command so its targets can be checked. "
                        + CANNOT_CHECK_GUIDANCE_MSG)
            continue
        writing = tool in {"Write", "Edit", "Delete"}
        write_paths = paths
        if tool == "Bash":
            try:
                tokens = shell_tokens(raw.get("command") if isinstance(raw, dict) else None)
            except ValueError as error:
                if relevant or found["direct"] or visible_roots:
                    return str(error) + "; use a supported direct call. " + CANNOT_CHECK_GUIDANCE_MSG
                continue
            if not tokens:
                continue
            managed = relevant or found["direct"] or visible_roots or any(
                path in {pointer, pointer.with_suffix(".lock")} or is_same_or_ancestor(path, pointer)
                for path in paths for pointer in found["registries"])
            if not managed:
                continue
            unsupported = ("Unsupported managed shell operation; use a direct supported command "
                           "or controller search run. " + CANNOT_CHECK_GUIDANCE_MSG)
            separators = {index for index, token in enumerate(tokens) if token in SHELL_SEPARATORS}
            commands = list(iter_simple_commands(tokens, separators))
            if (tokens[-1] in SHELL_SEPARATORS or any(
                    token in {"&", "<", "<<", "<<<"} or re.fullmatch(r"[;&|<>]+", token)
                    and token not in {";", "&&", "||", "|", ">", ">>", ">|"} for token in tokens)):
                return unsupported
            supported = READ_ONLY_COMMANDS | {
                "exactory-math", "attack.py", "tee", "cp", "mv", "rm", "truncate", "dd", "sed"}
            for start, command, end, _ in commands:
                prefix_end = start
                while (prefix_end < end
                       and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", tokens[prefix_end])):
                    prefix_end += 1
                if prefix_end < end and Path(tokens[prefix_end]).name == "env":
                    prefix_end += 1
                    while (prefix_end < end
                           and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", tokens[prefix_end])):
                        prefix_end += 1
                if command >= end or prefix_end >= end:
                    return unsupported
                executable = Path(tokens[command]).name
                python_launcher = (command == prefix_end + 1
                                   and Path(tokens[prefix_end]).name in {"python", "python3"}
                                   and executable in {"exactory-math", "attack.py"})
                if (prefix_end != command and not python_launcher) or executable not in supported:
                    return unsupported
                arguments = tokens[command + 1:end]
                command_writes = (executable in {"tee", "cp", "mv", "rm", "truncate", "dd"}
                                  or any(token in {">", ">>", ">|"} for token in arguments)
                                  or (executable == "sed"
                                      and any(token.startswith("-i") for token in arguments)))
                if len(commands) > 1 and (executable not in READ_ONLY_COMMANDS or command_writes):
                    return unsupported
                if executable in READ_ONLY_COMMANDS and any(
                        any(character in token for character in "*?[") for token in arguments):
                    return unsupported
                if executable == "rg" and any(
                        token.startswith(("--pre", "--hostname-bin")) for token in arguments):
                    return unsupported
                writing = writing or command_writes
                if executable == "cp":
                    operands = []
                    options_done = False
                    for token in arguments:
                        if token == "--" and not options_done:
                            options_done = True
                        elif token.startswith("-") and not options_done:
                            if not re.fullmatch(r"-[afHiLnPpRrv]+", token):
                                return unsupported
                        else:
                            if token in {">", ">>", ">|"} or any(character in token for character in "*?["):
                                return unsupported
                            operands.append(token)
                    if len(operands) < 2:
                        return unsupported
                    # A copy reads its sources. A move still modifies both ends.
                    write_paths = []
                    if is_path_candidate(operands[-1]):
                        destination = resolve(operands[-1], cwd)
                        write_paths = [destination, destination.resolve()]
        if writing:
            for path in write_paths:
                if any(path in {pointer, pointer.with_suffix(".lock")} or is_same_or_ancestor(path, pointer)
                       for pointer in found["registries"]):
                    return "Discovery pointers and locks are owned by search init/focus/resume; use the controller command"
                for root in relevant:
                    if not is_same_or_ancestor(root, path):
                        continue
                    relative = path.relative_to(root).as_posix()
                    if (relative == "." or relative == ".search" or relative.startswith(".search/")
                            or relative == "SEARCH_TREE.md" or re.fullmatch(r"[^/]+/LINEAGE\.md", relative)):
                        return "Controller snapshots, artifacts, and generated views are owned by search commands; use the controller"
                    workspace = workspace_for(path)
                    if workspace is not None:
                        native = path.relative_to(workspace).as_posix()
                        if native == "." or re.fullmatch(
                                r"journal\.jsonl|openings\.json|parent\.json|tasks\.json|activity\.jsonl|"
                                r"deterministic/[^/]+/(result\.json|inspection\.log|axioms-check\.lean)|"
                                r"units/\d+/check-unit\.json|units/FINISHED\.json", native):
                            return "Native records are owned by their validated exactory-math commands; use the direct controller workflow"
        queried.update(relevant)
    for root in sorted(queried):
        controller_call(root, "guard-status", identity=found["roots"][root], deadline=deadline)
    return None
