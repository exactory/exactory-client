#!/usr/bin/env python3
"""Translate Antigravity hook payloads for the shared Exactory hook scripts."""
from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import sys
import time
import uuid

PLUGIN_ROOT_DIR = Path(__file__).resolve().parent.parent
SHARED_HOOKS_DIR = PLUGIN_ROOT_DIR / "hooks"
HOST_NAME = "antigravity"
FLUSH_FLAG = "--flush-advisories"
ADVISORY_SUBDIR_NAME = "exactory-advisories"
SUPPORTED_EVENTS = frozenset({"PreToolUse", "PostToolUse", "SessionStart", "PreInvocation", "Stop"})
STOP_BYPASS_REASONS = frozenset({
    "USER_CANCELED",
    "MAX_FORCED_INVOCATIONS",
    "MAX_TOKEN_BUDGET_EXCEEDED",
    "TERMINAL_CUSTOM_HOOK",
})
CLAUDE_DISABLE_MARKER = "/plugin disable exactory@exactory-ai"
ANTIGRAVITY_DISABLE_GUIDANCE_MSG = " On Antigravity, the user runs `agy plugin disable exactory`."
DEFAULT_GUIDANCE_MSG = (
    "Tell the user which call was denied and quote the diagnostic. Only the user can do the rest."
    + ANTIGRAVITY_DISABLE_GUIDANCE_MSG
)


def emit_json(payload: dict) -> None:
    """Write one protojson-compatible object to stdout."""
    print(json.dumps(payload))


def build_system_message(text: str) -> dict:
    """Wrap text in the Antigravity injectSteps systemMessage envelope."""
    return {"injectSteps": [{"systemMessage": {"systemMessage": text}}]}


def compute_conversation_key(raw: dict) -> str:
    """Hash conversationId into a filesystem-safe directory name."""
    conversation_id = raw.get("conversationId")
    if isinstance(conversation_id, str) and conversation_id.strip():
        return hashlib.sha256(conversation_id.encode("utf-8")).hexdigest()[:24]
    return "default"


def resolve_advisory_dir(raw: dict, *, create: bool) -> Path | None:
    """Return the symlink-free advisory queue directory, or None when unavailable."""
    artifact_dir = raw.get("artifactDirectoryPath")
    if not isinstance(artifact_dir, str) or not artifact_dir.strip():
        return None
    artifact_path = Path(artifact_dir)
    if not artifact_path.is_dir():
        return None
    current = artifact_path
    for part in ("scratch", ADVISORY_SUBDIR_NAME, compute_conversation_key(raw)):
        current = current / part
        if current.is_symlink():
            return None
        if current.exists():
            if not current.is_dir():
                return None
        elif create:
            current.mkdir(mode=0o700, exist_ok=True)
            if current.is_symlink() or not current.is_dir():
                return None
        else:
            return None
    return current


def queue_advisory(raw: dict, text: str) -> None:
    """Persist one PostToolUse advisory for injection on the next PreInvocation."""
    queue_dir = resolve_advisory_dir(raw, create=True)
    if queue_dir is None:
        return
    stamp = f"{time.time_ns()}-{uuid.uuid4().hex[:8]}"
    tmp_path = queue_dir / f".{stamp}.tmp"
    final_path = queue_dir / f"{stamp}.txt"
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        descriptor = os.open(tmp_path, flags, 0o600)
        try:
            handle = os.fdopen(descriptor, "w", encoding="utf-8")
        except Exception:
            os.close(descriptor)
            raise
        with handle:
            handle.write(text)
        os.replace(tmp_path, final_path)
    except OSError:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass


def flush_advisories(raw: dict) -> dict:
    """Read and remove queued advisories for the current conversation."""
    queue_dir = resolve_advisory_dir(raw, create=False)
    if queue_dir is None:
        return {}
    messages: list[str] = []
    open_flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    for entry in sorted(queue_dir.glob("*.txt")):
        if entry.is_symlink():
            continue
        try:
            descriptor = os.open(entry, open_flags)
            try:
                handle = os.fdopen(descriptor, "r", encoding="utf-8", errors="replace")
            except Exception:
                os.close(descriptor)
                raise
            with handle:
                content = handle.read().strip()
            entry.unlink(missing_ok=True)
            if content:
                messages.append(content)
        except OSError:
            continue
    try:
        queue_dir.rmdir()
    except OSError:
        pass
    if not messages:
        return {}
    return build_system_message("\n\n".join(messages))


def adapt_tool_call(tool_call: object) -> tuple[str, dict]:
    """Translate an Antigravity toolCall object into shared hook (tool_name, tool_input)."""
    if not isinstance(tool_call, dict):
        raise ValueError("Missing or invalid toolCall object")
    name = tool_call.get("name")
    if not isinstance(name, str) or not name.strip():
        raise ValueError("Missing or invalid toolCall.name")
    args = tool_call.get("args")
    if args is None:
        args = {}
    if not isinstance(args, dict):
        raise ValueError("Invalid toolCall.args object")

    if name == "run_command":
        return "Bash", {"command": args.get("CommandLine")}
    if name in ("write_file", "edit_file"):
        path_value = args.get("Path")
        if not isinstance(path_value, str) or not path_value.strip():
            raise ValueError(f"Missing or invalid Path for {name}")
        mapped_name = "Edit" if name == "edit_file" or args.get("Append") is True else "Write"
        return mapped_name, {"file_path": path_value}
    if name == "read_file":
        return "Read", {"file_path": args.get("Path", "")}
    if name == "search_web":
        return "WebSearch", dict(args)
    return name, dict(args)


def adapt_input_payload(event: str, raw: dict) -> dict:
    """Translate an Antigravity camelCase hook payload to the shared snake_case format."""
    adapted: dict = {
        "hook_event_name": event,
        "_math_host": HOST_NAME,
    }
    if "cwd" in raw and raw["cwd"] is not None:
        if not isinstance(raw["cwd"], str):
            raise ValueError("Invalid cwd: expected a string")
        adapted["cwd"] = raw["cwd"]
    else:
        workspace_paths = raw.get("workspacePaths")
        if isinstance(workspace_paths, list) and workspace_paths and isinstance(workspace_paths[0], str):
            adapted["cwd"] = workspace_paths[0]

    conversation_id = raw.get("conversationId")
    if isinstance(conversation_id, str) and conversation_id.strip():
        adapted["session_id"] = conversation_id

    if event in ("PreToolUse", "PostToolUse"):
        tool_name, tool_input = adapt_tool_call(raw.get("toolCall"))
        adapted["tool_name"] = tool_name
        adapted["tool_input"] = tool_input
    elif event == "Stop":
        continuation_active = raw.get("continuationActive")
        if isinstance(continuation_active, bool):
            adapted["stop_hook_active"] = continuation_active
        adapted["delivery_id"] = None
        adapted["turn_id"] = None
    return adapted


def load_shared_imports() -> None:
    """Ensure shared hook modules and research_harness are importable regardless of cwd."""
    for directory in (str(SHARED_HOOKS_DIR), str(PLUGIN_ROOT_DIR)):
        if directory not in sys.path:
            sys.path.insert(0, directory)


def run_shared_hook(script_path: Path, payload: dict) -> dict | None:
    """Execute one shared hook script in-process with isolated stdin and stdout."""
    load_shared_imports()
    output = io.StringIO()
    original_stdin = sys.stdin
    try:
        sys.stdin = io.StringIO(json.dumps(payload))
        with contextlib.redirect_stdout(output):
            try:
                runpy.run_path(str(script_path), run_name="__main__")
            except SystemExit as exc:
                if exc.code not in (None, 0):
                    raise RuntimeError(f"{script_path.name} exited with {exc.code}") from exc
    finally:
        sys.stdin = original_stdin
    raw_stdout = output.getvalue().strip()
    return json.loads(raw_stdout) if raw_stdout else None


def append_antigravity_guidance(reason: str) -> str:
    """Append the Antigravity disable command when recovery guidance lists other hosts."""
    if CLAUDE_DISABLE_MARKER in reason and "agy plugin disable exactory" not in reason:
        return reason + ANTIGRAVITY_DISABLE_GUIDANCE_MSG
    return reason


def format_failure_reason(error: Exception) -> str:
    """Format a PreToolUse denial reason when the adapter cannot check a call."""
    try:
        load_shared_imports()
        from math_search import CANNOT_CHECK_GUIDANCE_MSG

        guidance = append_antigravity_guidance(CANNOT_CHECK_GUIDANCE_MSG)
    except Exception:
        guidance = DEFAULT_GUIDANCE_MSG
    return f"[exactory] Antigravity hook failed: {error}. {guidance}"


def adapt_output_payload(event: str, raw: dict, result: dict | None) -> dict:
    """Translate a shared hook JSON response into the strict Antigravity protojson shape."""
    specific = result.get("hookSpecificOutput", {}) if isinstance(result, dict) else {}
    if event == "PreToolUse":
        if specific.get("permissionDecision") == "deny":
            reason = str(specific.get("permissionDecisionReason") or "Denied by Exactory hook.")
            return {"decision": "deny", "reason": append_antigravity_guidance(reason)}
        if isinstance(result, dict) and result.get("decision") == "block":
            reason = str(result.get("reason") or "Denied by Exactory hook.")
            return {"decision": "deny", "reason": append_antigravity_guidance(reason)}
        return {"decision": "allow"}

    if event == "PostToolUse":
        context_text = specific.get("additionalContext")
        if isinstance(context_text, str) and context_text.strip():
            queue_advisory(raw, context_text)
        return {}

    if event == "SessionStart":
        context_text = specific.get("additionalContext")
        if isinstance(context_text, str) and context_text.strip():
            return build_system_message(context_text)
        return {}

    if event == "Stop":
        if isinstance(result, dict) and result.get("decision") == "block":
            return {"decision": "continue", "reason": str(result.get("reason") or "")}
        context_text = specific.get("additionalContext")
        if isinstance(context_text, str) and context_text.strip():
            print(context_text, file=sys.stderr)
        return {}

    return {}


def parse_stdin_object() -> dict:
    """Read stdin and require a JSON object."""
    parsed = json.load(sys.stdin)
    if not isinstance(parsed, dict):
        raise ValueError("Expected a JSON object on stdin")
    return parsed


def run_hook_cli(argv: list[str]) -> int:
    """Dispatch one Antigravity hook invocation."""
    if len(argv) != 2:
        raise ValueError("Usage: hook.py <event> <script.py|--flush-advisories>")
    event, target = argv
    if event not in SUPPORTED_EVENTS:
        raise ValueError(f"Unsupported hook event: {event}")

    if event == "PreInvocation" and target == FLUSH_FLAG:
        raw_text = sys.stdin.read().strip()
        raw = json.loads(raw_text) if raw_text else {}
        emit_json(flush_advisories(raw) if isinstance(raw, dict) else {})
        return 0

    allowed_scripts = {path.name for path in SHARED_HOOKS_DIR.glob("*.py")}
    if target not in allowed_scripts:
        raise ValueError("Unknown shared hook")

    raw = parse_stdin_object()
    if event == "PostToolUse" and raw.get("error"):
        emit_json({})
        return 0
    if event == "Stop":
        if raw.get("fullyIdle") is False or raw.get("terminationReason") in STOP_BYPASS_REASONS:
            emit_json({})
            return 0

    adapted_input = adapt_input_payload(event, raw)
    shared_result = run_shared_hook(SHARED_HOOKS_DIR / target, adapted_input)
    emit_json(adapt_output_payload(event, raw, shared_result))
    return 0


def main() -> int:
    event = sys.argv[1] if len(sys.argv) > 1 else ""
    try:
        return run_hook_cli(sys.argv[1:])
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, IndexError) as exc:
        if event == "PreToolUse":
            print(f"[exactory] Antigravity hook failed: {exc}", file=sys.stderr)
            emit_json({"decision": "deny", "reason": format_failure_reason(exc)})
            return 0
        print(f"[exactory] Antigravity hook failed: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
