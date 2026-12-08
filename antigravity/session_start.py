#!/usr/bin/env python3
"""Give Antigravity the installed command path and shared workflow conventions."""
from __future__ import annotations

import json
from pathlib import Path
import shlex
import sys

PLUGIN_ROOT_DIR = Path(__file__).resolve().parent.parent


def build_startup_payload() -> dict:
    """Build the SessionStart injectSteps payload with the quoted bin path."""
    bin_path = shlex.quote(str(PLUGIN_ROOT_DIR / "bin"))
    readme_path = PLUGIN_ROOT_DIR / "antigravity/README.md"
    message = (
        f"Exactory is enabled in Antigravity. Read {readme_path} before you use its skills. "
        "Run commands from the user's workspace. In EACH run_command call that uses an Exactory CLI, "
        f"first run: export PATH={bin_path}:\"$PATH\". "
        "A previous shell export does not persist across run_command calls. "
        "The shared /exactory:<name> references name the corresponding installed Exactory skill (<name>). "
        "Use Antigravity tools for shell commands (run_command), file edits (write_file and edit_file), "
        "file reads (read_file), questions (ask_question), and subagents (invoke_subagent). "
        "Five shared skills exceed Antigravity's 24,000-byte inline cap (ai-science, evaluate, "
        "math-conjecturer, math-solver, verify); read their full SKILL.md with read_file line ranges when used. "
        "Preserve all workspace checks and approval requirements."
    )
    return {"injectSteps": [{"systemMessage": {"systemMessage": message}}]}


def main() -> int:
    print(json.dumps(build_startup_payload()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
