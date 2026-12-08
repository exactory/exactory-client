#!/usr/bin/env python3
"""Generate hook launchers and Codex entrypoints from shared registrations."""
from __future__ import annotations

import argparse
import copy
import json
from pathlib import Path
import re
import shlex
import sys

ROOT = Path(__file__).resolve().parent.parent
UPDATE_MESSAGE = "[exactory] The Exactory plugin was updated during this session; start a new session."
ANTIGRAVITY_TOOL_MAP = {
    "*": "*",
    "Bash": "run_command",
    "exec_command": "run_command",
    "Write": "write_file",
    "Edit": "edit_file",
}


def build_hook_command(root_variable: str, script: str, event: str, argument: str = "") -> str:
    """Keep the startup diagnostic and event-specific status outside the cache files."""
    path = f'"${{{root_variable}}}/{script}"'
    missing_exit = {"PreToolUse": 2, "PostToolUse": 1, "SessionStart": 1, "Stop": 0}[event]
    return (
        f"[ -f {path} ] || {{ "
        f"printf '%s\\n' {shlex.quote(UPDATE_MESSAGE)} >&2; exit {missing_exit}; }}; "
        f"exec python3 {path}" + (f" {argument}" if argument else "")
    )


def map_antigravity_matcher(matcher: str) -> str:
    """Translate Claude/Codex tool matchers into unique Antigravity tool names."""
    mapped = [ANTIGRAVITY_TOOL_MAP[token] for token in matcher.split("|")]
    return "|".join(dict.fromkeys(mapped))


def build_antigravity_command(script: str, event: str, argument: str = "") -> str:
    """Wrap an Antigravity plugin hook with an exit-0 update diagnostic."""
    path = f'"./{script}"'
    missing_stdout = (
        json.dumps({"decision": "deny", "reason": UPDATE_MESSAGE})
        if event == "PreToolUse"
        else "{}"
    )
    suffix = f" {event} {argument}" if argument else ""
    return (
        f"[ -f {path} ] || {{ "
        f"printf '%s\\n' {shlex.quote(UPDATE_MESSAGE)} >&2; "
        f"printf '%s\\n' {shlex.quote(missing_stdout)}; exit 0; }}; "
        f"exec python3 {path}{suffix}"
    )


def build_antigravity_hooks(source_hooks: dict) -> dict:
    """Build the root hooks.json configuration consumed natively by Antigravity."""
    group: dict[str, list[dict]] = {}
    for event in ("PreToolUse", "PostToolUse"):
        entries = []
        for matcher_group in source_hooks[event]:
            handlers = []
            for handler in matcher_group["hooks"]:
                script = handler["command"].rsplit("/", 1)[1].rstrip('"')
                timeout = handler.get("timeout", 15)
                if script == "guard_attack_files.py":
                    timeout = max(timeout, 30)
                handlers.append({
                    "type": "command",
                    "command": build_antigravity_command("antigravity/hook.py", event, script),
                    "timeout": timeout,
                })
            entries.append({
                "matcher": map_antigravity_matcher(matcher_group["matcher"]),
                "hooks": handlers,
            })
        group[event] = entries

    group["SessionStart"] = [{
        "type": "command",
        "command": build_antigravity_command("antigravity/session_start.py", "SessionStart"),
        "timeout": 10,
    }]
    for matcher_group in source_hooks["SessionStart"]:
        for handler in matcher_group["hooks"]:
            script = handler["command"].rsplit("/", 1)[1].rstrip('"')
            group["SessionStart"].append({
                "type": "command",
                "command": build_antigravity_command("antigravity/hook.py", "SessionStart", script),
                "timeout": max(handler.get("timeout", 0), 30),
            })

    group["PreInvocation"] = [{
        "type": "command",
        "command": build_antigravity_command("antigravity/hook.py", "PreInvocation", "--flush-advisories"),
        "timeout": 10,
    }]

    group["Stop"] = []
    for matcher_group in source_hooks["Stop"]:
        for handler in matcher_group["hooks"]:
            script = handler["command"].rsplit("/", 1)[1].rstrip('"')
            group["Stop"].append({
                "type": "command",
                "command": build_antigravity_command("antigravity/hook.py", "Stop", script),
                "timeout": max(handler.get("timeout", 0), 30),
            })

    return {"exactory": group}


def build_files() -> dict[Path, str]:
    files = {}
    for skill in sorted((ROOT / "skills").glob("*/SKILL.md")):
        frontmatter = skill.read_text(encoding="utf-8").split("---", 2)[1]
        description = re.search(r"^description: (.+)$", frontmatter, re.MULTILINE)
        if description is None:
            raise ValueError(f"Missing description: {skill}")
        name = skill.parent.name
        files[ROOT / "codex/skills" / name / "SKILL.md"] = (
            f"---\nname: {name}\ndescription: {description.group(1)}\n---\n\n"
            f"# Exactory: {name}\n\n"
            "First read [Codex runtime instructions](../../README.md).\n"
            "Read the [common research constitution](../../../RESEARCH_CONSTITUTION.md).\n"
            f"Then read and execute the [shared {name} workflow](../../../skills/{name}/SKILL.md).\n"
            "Resolve that workflow's relative links from its own directory.\n"
        )
    config = json.loads((ROOT / "hooks/hooks.json").read_text(encoding="utf-8"))
    for event, groups in config["hooks"].items():
        for group in groups:
            for handler in group["hooks"]:
                script = handler["command"].rsplit("/", 1)[1].rstrip('"')
                handler["command"] = build_hook_command("CLAUDE_PLUGIN_ROOT", f"hooks/{script}", event)
    files[ROOT / "hooks/hooks.json"] = json.dumps(config, indent=2) + "\n"
    antigravity_hooks = build_antigravity_hooks(copy.deepcopy(config["hooks"]))
    files[ROOT / "hooks.json"] = json.dumps(antigravity_hooks, indent=2) + "\n"
    for event, groups in config["hooks"].items():
        for group in groups:
            if "Write" in group.get("matcher", "") or "Edit" in group.get("matcher", ""):
                group["matcher"] += "|apply_patch"
            for handler in group["hooks"]:
                script = handler["command"].rsplit("/", 1)[1].rstrip('"')
                handler["command"] = build_hook_command("PLUGIN_ROOT", "codex/hook.py", event, script)
                # Math validation and lifecycle handlers share a bounded lookup.
                if event in ("SessionStart", "Stop") or script == "guard_attack_files.py":
                    handler["timeout"] = max(handler.get("timeout", 0), 30)
    config["hooks"]["SessionStart"].insert(0, {"hooks": [{
        "type": "command",
        "command": build_hook_command("PLUGIN_ROOT", "codex/session_start.py", "SessionStart"),
        "timeout": 10,
    }]})
    config["description"] = "Codex adapter for the shared Exactory hooks. Generated by codex/generate.py."
    files[ROOT / "codex/hooks.json"] = json.dumps(config, indent=2) + "\n"
    managed = copy.deepcopy(config)
    managed["description"] = "Managed Codex hooks. Generated by codex/generate.py."
    for event, groups in managed["hooks"].items():
        for group in groups:
            for handler in group["hooks"]:
                parts = shlex.split(handler["command"])
                entrypoint = "session_start.py" if parts[-1].endswith("/session_start.py") else "hook.py"
                arguments = "" if entrypoint == "session_start.py" else " " + parts[-1]
                handler["command"] = (
                    "exec @PYTHON@ -I -B @DISPATCHER@ " + event + " " + entrypoint + arguments
                )
    files[ROOT / "hook_runtime/registrations.json"] = json.dumps(managed, indent=2) + "\n"
    return files


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check generated files without writing")
    args = parser.parse_args()
    files = build_files()
    stale = []
    for path, contents in files.items():
        if args.check:
            if not path.is_file() or path.read_text(encoding="utf-8") != contents:
                stale.append(str(path.relative_to(ROOT)))
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(contents, encoding="utf-8")
    expected_entries = {path for path in files if path.name == "SKILL.md"}
    stale.extend(str(path.relative_to(ROOT)) for path in
                 (ROOT / "codex/skills").glob("*/SKILL.md") if path not in expected_entries)
    if stale:
        print("Generated files need regeneration or removal: " + ", ".join(stale), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
