"""Antigravity packaging and shared-hook behavior through the Antigravity adapter."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parent.parent
UPDATE_MESSAGE = "[exactory] The Exactory plugin was updated during this session; start a new session."
EXPECTED_MULTI_TOOL_WARNINGS = frozenset({"hooks/hooks.json"})


def _read_frontmatter_lines(path: Path) -> list[str]:
    lines = path.read_text(encoding="utf-8").splitlines()
    return lines[1 : lines.index("---", 1)]


def _iter_antigravity_handlers(config: dict):
    group = config["exactory"]
    for event in ("PreToolUse", "PostToolUse"):
        for matcher_group in group[event]:
            for handler in matcher_group["hooks"]:
                yield event, matcher_group["matcher"], handler
    for event in ("SessionStart", "PreInvocation", "Stop"):
        for handler in group[event]:
            yield event, None, handler


class TestAntigravityPackage(unittest.TestCase):
    def test_manifest_matches_claude_metadata_and_declares_square_logo(self) -> None:
        manifest_path = ROOT / ".antigravity-plugin/plugin.json"
        self.assertTrue(manifest_path.is_file(), "Missing .antigravity-plugin/plugin.json")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        claude = json.loads((ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["name"], claude["name"])
        self.assertEqual(manifest["displayName"], "Exactory")
        self.assertEqual(manifest["version"], claude["version"])
        self.assertEqual(manifest["license"], claude["license"])
        self.assertEqual(manifest["homepage"], claude["homepage"])
        self.assertEqual(manifest["repository"], claude["repository"])
        self.assertEqual(manifest["author"]["name"], claude["author"]["name"])
        self.assertTrue(manifest["author"]["url"].startswith("https://"))
        self.assertNotIn("skills", manifest)
        prompts = manifest["suggestedPrompts"]
        self.assertTrue(1 <= len(prompts) <= 3)
        self.assertTrue(all(isinstance(item, str) and item.strip() for item in prompts))
        logo_path = ROOT / manifest["logo"]
        self.assertTrue(logo_path.is_file(), f"Missing logo: {logo_path}")
        svg = ET.fromstring(logo_path.read_text(encoding="utf-8"))
        view_box = [float(part) for part in svg.attrib["viewBox"].split()]
        self.assertEqual(len(view_box), 4)
        self.assertEqual(view_box[2], view_box[3])

    def test_every_shared_skill_declares_matching_name_frontmatter(self) -> None:
        skill_paths = sorted((ROOT / "skills").glob("*/SKILL.md"))
        self.assertTrue(skill_paths)
        for path in skill_paths:
            with self.subTest(skill=path.parent.name):
                frontmatter = _read_frontmatter_lines(path)
                self.assertIn(f"name: {path.parent.name}", frontmatter)
                self.assertTrue(any(line.startswith("description:") for line in frontmatter))

    def test_root_hooks_json_routes_every_shared_hook_in_antigravity_format(self) -> None:
        hooks_path = ROOT / "hooks.json"
        self.assertTrue(hooks_path.is_file(), "Missing root hooks.json")
        adapted = json.loads(hooks_path.read_text(encoding="utf-8"))
        self.assertEqual(list(adapted.keys()), ["exactory"])
        group = adapted["exactory"]
        original = json.loads((ROOT / "hooks/hooks.json").read_text(encoding="utf-8"))["hooks"]

        for event in ("PreToolUse", "PostToolUse"):
            expected = [
                handler["command"].split("/")[-1].rstrip('"')
                for matcher_group in original[event]
                for handler in matcher_group["hooks"]
            ]
            actual = [
                handler["command"].split()[-1]
                for matcher_group in group[event]
                for handler in matcher_group["hooks"]
                if "./antigravity/hook.py" in handler["command"]
            ]
            self.assertCountEqual(actual, expected)
            for matcher_group in group[event]:
                matcher = matcher_group["matcher"]
                for legacy in ("Bash", "exec_command", "Write", "Edit", "apply_patch"):
                    self.assertNotIn(legacy, matcher.split("|"))

        for event in ("SessionStart", "Stop"):
            expected = [
                handler["command"].split("/")[-1].rstrip('"')
                for matcher_group in original[event]
                for handler in matcher_group["hooks"]
            ]
            # Antigravity requires a flat handler list for SessionStart, PreInvocation, and Stop.
            self.assertTrue(all("command" in handler and "hooks" not in handler for handler in group[event]))
            actual = [
                handler["command"].split()[-1]
                for handler in group[event]
                if "./antigravity/hook.py" in handler["command"]
            ]
            self.assertCountEqual(actual, expected)

        self.assertIn("./antigravity/session_start.py", group["SessionStart"][0]["command"])
        self.assertEqual(len(group["PreInvocation"]), 1)
        self.assertIn("--flush-advisories", group["PreInvocation"][0]["command"])

        raw_text = hooks_path.read_text(encoding="utf-8")
        self.assertNotIn("CLAUDE_PLUGIN_ROOT", raw_text)
        self.assertNotIn("PLUGIN_ROOT", raw_text)

        guards = [
            matcher_group
            for matcher_group in group["PreToolUse"]
            if any("guard_attack_files.py" in h["command"] for h in matcher_group["hooks"])
        ]
        self.assertEqual(len(guards), 1)
        self.assertEqual(guards[0]["matcher"], "*")

    def test_antigravity_readme_links_resolve(self) -> None:
        readme = ROOT / "antigravity/README.md"
        self.assertTrue(readme.is_file(), "Missing antigravity/README.md")
        targets = {
            (readme.parent / value.split("#", 1)[0]).resolve()
            for value in re.findall(r"\[[^\]]+\]\(([^)]+)\)", readme.read_text(encoding="utf-8"))
            if not value.startswith(("https://", "http://", "#"))
        }
        self.assertIn((ROOT / "RESEARCH_CONSTITUTION.md").resolve(), targets)
        self.assertIn((ROOT / "docs/research-workflow.md").resolve(), targets)
        for target in targets:
            self.assertTrue(target.is_file(), f"Broken link target: {target}")

    def test_missing_scripts_deny_pre_tool_use_with_exit_zero_and_allow_other_events(self) -> None:
        config = json.loads((ROOT / "hooks.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory(prefix="exactory agy missing ") as scratch:
            for event, _, handler in _iter_antigravity_handlers(config):
                with self.subTest(event=event, command=handler["command"]):
                    process = subprocess.run(
                        ["/bin/sh", "-c", handler["command"]],
                        cwd=scratch,
                        input="{}",
                        capture_output=True,
                        text=True,
                        timeout=10,
                    )
                    self.assertEqual(process.returncode, 0, process.stderr)
                    self.assertEqual(process.stderr, UPDATE_MESSAGE + "\n")
                    output = json.loads(process.stdout)
                    if event == "PreToolUse":
                        self.assertEqual(output, {"decision": "deny", "reason": UPDATE_MESSAGE})
                    else:
                        self.assertEqual(output, {})

    def test_agy_plugin_validate_reports_no_errors_when_cli_is_present(self) -> None:
        agy_bin = shutil.which("agy")
        if agy_bin is None:
            self.skipTest("agy CLI is not installed on this machine")
        process = subprocess.run(
            [agy_bin, "plugin", "validate", "--json", str(ROOT)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(process.returncode, 0, process.stdout + process.stderr)
        report = json.loads(process.stdout)
        unexpected = [
            finding
            for finding in report.get("findings", [])
            if finding.get("severity") == "error"
            or (
                finding.get("severity") == "warning"
                and finding.get("file") not in EXPECTED_MULTI_TOOL_WARNINGS
                and not (
                    str(finding.get("file", "")).startswith("skills/")
                    and "only the first 24000 are loaded" in str(finding.get("message", ""))
                )
            )
        ]
        self.assertEqual(unexpected, [], json.dumps(unexpected, indent=2))
        self.assertEqual(report["components"]["skills"], len(list((ROOT / "skills").glob("*/SKILL.md"))))
        self.assertGreater(report["components"]["hooks"], 0)


class TestAntigravityHooks(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory(prefix="exactory agy ")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.artifacts = self.root / "artifacts"
        self.artifacts.mkdir()
        self.attack = self.root / "attack/sample"
        (self.attack / "units/1").mkdir(parents=True)
        (self.attack / "problem.json").write_text('{"claim":"sample"}', encoding="utf-8")
        (self.attack / "journal.jsonl").write_text("", encoding="utf-8")

    def invoke_hook(
        self,
        event: str,
        target: str,
        payload: dict | str | None = None,
        *,
        tool_name: str | None = None,
        tool_args: dict | None = None,
        conversation_id: str = "conv-1",
        extra_fields: dict | None = None,
    ) -> subprocess.CompletedProcess:
        if payload is None:
            body: dict = {
                "hookEventName": event,
                "cwd": str(self.root),
                "conversationId": conversation_id,
                "artifactDirectoryPath": str(self.artifacts),
            }
            if tool_name is not None:
                body["toolCall"] = {"id": "call-1", "name": tool_name, "args": tool_args or {}}
            if extra_fields:
                body.update(extra_fields)
            raw_input = json.dumps(body)
        elif isinstance(payload, str):
            raw_input = payload
        else:
            raw_input = json.dumps(payload)
        return subprocess.run(
            [sys.executable, str(ROOT / "antigravity/hook.py"), event, target],
            cwd=str(ROOT),
            input=raw_input,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def run_hook_json(self, event: str, target: str, **kwargs) -> dict:
        process = self.invoke_hook(event, target, **kwargs)
        self.assertEqual(process.returncode, 0, process.stderr)
        return json.loads(process.stdout)

    def write_checked_unit(self) -> None:
        (self.attack / "units/1/unit.json").write_text("{}", encoding="utf-8")
        (self.attack / "units/1/check-unit.json").write_text(
            json.dumps({"unit_sha256": hashlib.sha256(b"{}").hexdigest()}),
            encoding="utf-8",
        )

    def test_pre_tool_use_protects_attack_records_and_allows_safe_calls(self) -> None:
        for tool_name, tool_args in (
            ("write_file", {"Path": "attack/sample/tasks.json", "Content": "{}"}),
            ("edit_file", {"Path": "attack/sample/journal.jsonl", "Target": "", "Replacement": "x"}),
            ("run_command", {"CommandLine": "rm attack/sample/tasks.json"}),
        ):
            with self.subTest(tool=tool_name, args=tool_args):
                output = self.run_hook_json(
                    "PreToolUse", "guard_attack_files.py", tool_name=tool_name, tool_args=tool_args
                )
                self.assertEqual(output["decision"], "deny")
                self.assertIn("harness", output["reason"])

        for tool_name, tool_args in (
            ("write_file", {"Path": "attack/sample/notes.md", "Content": "ok"}),
            ("edit_file", {"Path": "attack/sample/notes.md", "Target": "a", "Replacement": "b"}),
            ("read_file", {"Path": "attack/sample/journal.jsonl"}),
            ("search_web", {"query": "exactory"}),
            ("run_command", {"CommandLine": "ls attack/sample"}),
        ):
            with self.subTest(allowed_tool=tool_name):
                output = self.run_hook_json(
                    "PreToolUse", "guard_attack_files.py", tool_name=tool_name, tool_args=tool_args
                )
                self.assertEqual(output, {"decision": "allow"})

    def test_pre_tool_use_denies_writes_into_generated_output_folders(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/output-views.json").write_text("{}", encoding="utf-8")
        for path in ("final/notes.md", "intermediate/index.json"):
            with self.subTest(denied=path):
                output = self.run_hook_json(
                    "PreToolUse", "guard_attack_files.py", tool_name="write_file", tool_args={"Path": path}
                )
                self.assertEqual(output["decision"], "deny")
                self.assertIn("work/", output["reason"])
        for path in ("intermediate/legacy/turn.json", "work/notes.md"):
            with self.subTest(allowed=path):
                output = self.run_hook_json(
                    "PreToolUse", "guard_attack_files.py", tool_name="write_file", tool_args={"Path": path}
                )
                self.assertEqual(output, {"decision": "allow"})

    def test_pre_tool_use_enforces_unit_flow(self) -> None:
        args = {"Path": "attack/sample/units/1/draft.md", "Content": "draft"}
        first = self.run_hook_json("PreToolUse", "enforce_unit_flow.py", tool_name="write_file", tool_args=args)
        self.assertEqual(first["decision"], "deny")
        self.assertIn("INVENTORY", first["reason"])
        (self.attack / "units/INVENTORY.md").write_text("inventory", encoding="utf-8")
        second = self.run_hook_json("PreToolUse", "enforce_unit_flow.py", tool_name="write_file", tool_args=args)
        self.assertEqual(second["decision"], "deny")
        self.assertIn("check-unit", second["reason"])
        self.write_checked_unit()
        third = self.run_hook_json("PreToolUse", "enforce_unit_flow.py", tool_name="write_file", tool_args=args)
        self.assertEqual(third, {"decision": "allow"})

    def test_pre_tool_use_reaches_experiment_and_decision_log_guards(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/study.json").write_text('{"stage": "experiment"}', encoding="utf-8")
        experiment = self.run_hook_json(
            "PreToolUse",
            "guard_experiment_exec.py",
            tool_name="run_command",
            tool_args={"CommandLine": "sudo rm -rf /"},
        )
        self.assertEqual(experiment["decision"], "deny")
        self.assertIn("privilege", experiment["reason"])

        decision = self.run_hook_json(
            "PreToolUse",
            "enforce_decision_log.py",
            tool_name="run_command",
            tool_args={"CommandLine": "exactory-lab state set --stage complete"},
        )
        self.assertEqual(decision["decision"], "deny")
        self.assertIn("decision", decision["reason"])

    def test_pre_tool_use_denies_malformed_payloads_with_exit_zero(self) -> None:
        cases = [
            "{invalid",
            [],
            {"hookEventName": "PreToolUse", "cwd": str(self.root)},
            {"hookEventName": "PreToolUse", "cwd": str(self.root), "toolCall": "bad"},
            {"hookEventName": "PreToolUse", "cwd": str(self.root), "toolCall": {"name": "write_file", "args": "bad"}},
            {"hookEventName": "PreToolUse", "cwd": str(self.root), "toolCall": {"name": "write_file", "args": {"Path": ""}}},
            {"hookEventName": "PreToolUse", "cwd": str(self.root), "toolCall": {"name": "edit_file", "args": {"Path": 17}}},
            {"hookEventName": "PreToolUse", "cwd": 17, "toolCall": {"name": "run_command", "args": {"CommandLine": "ls"}}},
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                output = self.run_hook_json("PreToolUse", "guard_attack_files.py", payload=payload)
                self.assertEqual(output["decision"], "deny")
                self.assertTrue(output["reason"])

        unknown = self.run_hook_json("PreToolUse", "../bin/exactory", tool_name="read_file", tool_args={"Path": "a"})
        self.assertEqual(unknown["decision"], "deny")
        self.assertIn("Unknown shared hook", unknown["reason"])

    def test_unknown_hook_fails_outside_pre_tool_use(self) -> None:
        process = self.invoke_hook("PostToolUse", "../bin/exactory", tool_name="read_file", tool_args={"Path": "a"})
        self.assertEqual(process.returncode, 2)
        self.assertIn("Unknown shared hook", process.stderr)

    def test_broken_managed_registry_allows_read_only_tools_and_adds_antigravity_guidance(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/math-search.json").write_text("{corrupt", encoding="utf-8")
        for tool_name, tool_args in (
            ("read_file", {"Path": "notes.md"}),
            ("search_web", {"query": "bounds"}),
            ("run_command", {"CommandLine": "ls"}),
        ):
            with self.subTest(tool=tool_name):
                output = self.run_hook_json(
                    "PreToolUse", "guard_attack_files.py", tool_name=tool_name, tool_args=tool_args
                )
                self.assertEqual(output, {"decision": "allow"})

        denied = self.run_hook_json(
            "PreToolUse", "guard_attack_files.py", tool_name="write_file", tool_args={"Path": "notes.md"}
        )
        self.assertEqual(denied["decision"], "deny")
        self.assertIn("agy plugin disable exactory", denied["reason"])

    def test_post_tool_use_records_authorship_only_for_whole_successful_tex_writes(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/draft.json").write_text("{}", encoding="utf-8")
        (self.root / "draft").mkdir()
        (self.root / "draft/paper.tex").write_text("paper", encoding="utf-8")
        authorship = self.root / ".exactory/authorship.json"

        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "record_paper_authorship.py",
                tool_name="edit_file",
                tool_args={"Path": "draft/paper.tex"},
            ),
            {},
        )
        self.assertFalse(authorship.exists())

        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "record_paper_authorship.py",
                tool_name="write_file",
                tool_args={"Path": "draft/paper.tex", "Append": True},
            ),
            {},
        )
        self.assertFalse(authorship.exists())

        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "record_paper_authorship.py",
                tool_name="write_file",
                tool_args={"Path": "draft/paper.tex"},
                extra_fields={"error": "file already exists"},
            ),
            {},
        )
        self.assertFalse(authorship.exists())

        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "record_paper_authorship.py",
                tool_name="write_file",
                tool_args={"Path": "draft/paper.tex", "Overwrite": True},
            ),
            {},
        )
        self.assertTrue(authorship.is_file())

    def test_post_tool_use_records_attack_activity_and_skips_failed_calls(self) -> None:
        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "record_attack_activity.py",
                tool_name="write_file",
                tool_args={"Path": "attack/sample/notes.md"},
                extra_fields={"error": "permission denied"},
            ),
            {},
        )
        self.assertFalse((self.attack / "activity.jsonl").exists())

        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "record_attack_activity.py",
                tool_name="write_file",
                tool_args={"Path": "attack/sample/notes.md"},
                conversation_id="agy-session-42",
            ),
            {},
        )
        rows = [json.loads(line) for line in (self.attack / "activity.jsonl").read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["target"], "notes.md")
        self.assertEqual(rows[0]["session_id"], "antigravity:agy-session-42")

    def test_post_tool_use_relays_bib_advisories_through_pre_invocation_once(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/draft.json").write_text("{}", encoding="utf-8")
        (self.root / "one.bib").write_text("@article{one, title={Missing ID}}", encoding="utf-8")
        (self.root / "two.bib").write_text("@article{two, title={Also Missing ID}}", encoding="utf-8")

        for filename in ("one.bib", "two.bib"):
            self.assertEqual(
                self.run_hook_json(
                    "PostToolUse",
                    "check_references_edit.py",
                    tool_name="edit_file",
                    tool_args={"Path": filename},
                    conversation_id="conv-a",
                ),
                {},
            )

        # Separate conversation must not receive conv-a advisories.
        self.assertEqual(
            self.run_hook_json("PreInvocation", "--flush-advisories", conversation_id="conv-b"),
            {},
        )

        flushed = self.run_hook_json("PreInvocation", "--flush-advisories", conversation_id="conv-a")
        message = flushed["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("Offline check of one.bib", message)
        self.assertIn("Offline check of two.bib", message)

        # Queue is drained after one PreInvocation injection.
        self.assertEqual(
            self.run_hook_json("PreInvocation", "--flush-advisories", conversation_id="conv-a"),
            {},
        )

    def test_symlinked_advisory_directory_is_ignored(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/draft.json").write_text("{}", encoding="utf-8")
        (self.root / "one.bib").write_text("@article{one, title={Missing ID}}", encoding="utf-8")
        outside = self.root / "outside"
        outside.mkdir()
        scratch = self.artifacts / "scratch"
        scratch.mkdir()
        (scratch / "exactory-advisories").symlink_to(outside)

        self.assertEqual(
            self.run_hook_json(
                "PostToolUse",
                "check_references_edit.py",
                tool_name="edit_file",
                tool_args={"Path": "one.bib"},
            ),
            {},
        )
        self.assertEqual(list(outside.iterdir()), [])
        self.assertEqual(self.run_hook_json("PreInvocation", "--flush-advisories"), {})

    def test_stop_autopilot_translates_continue_and_honors_idle_and_cancel(self) -> None:
        (self.root / ".exactory").mkdir()
        (self.root / ".exactory/study.json").write_text(
            json.dumps({"slug": "demo", "autopilot": True, "stage": "experiment", "status": "active"}),
            encoding="utf-8",
        )
        counter = self.root / ".exactory/autopilot_count"

        self.assertEqual(
            self.run_hook_json(
                "Stop",
                "continue_autopilot.py",
                extra_fields={"fullyIdle": False, "terminationReason": "NO_TOOL_CALL", "continuationActive": False},
            ),
            {},
        )
        self.assertFalse(counter.exists())

        self.assertEqual(
            self.run_hook_json(
                "Stop",
                "continue_autopilot.py",
                extra_fields={"fullyIdle": True, "terminationReason": "USER_CANCELED", "continuationActive": False},
            ),
            {},
        )
        self.assertFalse(counter.exists())

        cont = self.run_hook_json(
            "Stop",
            "continue_autopilot.py",
            extra_fields={"fullyIdle": True, "terminationReason": "NO_TOOL_CALL", "continuationActive": False},
        )
        self.assertEqual(cont["decision"], "continue")
        self.assertIn("ai-science advance 1/", cont["reason"])

        counter.chmod(0o644)
        counter.write_text("-1", encoding="utf-8")
        self.assertEqual(
            self.run_hook_json(
                "Stop",
                "continue_autopilot.py",
                extra_fields={"fullyIdle": True, "terminationReason": "NO_TOOL_CALL", "continuationActive": True},
            ),
            {},
        )
        reset = self.run_hook_json(
            "Stop",
            "continue_autopilot.py",
            extra_fields={"fullyIdle": True, "terminationReason": "NO_TOOL_CALL", "continuationActive": False},
        )
        self.assertEqual(reset["decision"], "continue")

    def test_managed_math_objective_resumes_guards_and_stops_for_antigravity_host(self) -> None:
        tests_dir = str(ROOT / "tests")
        if tests_dir not in sys.path:
            sys.path.insert(0, tests_dir)
        from test_math_search_hooks import managed_objective

        managed_objective(self.root / "managed", host="antigravity", session="conv-math")

        resumed = self.run_hook_json("SessionStart", "resume_attack.py", conversation_id="conv-math")
        self.assertIn("execute_node", resumed["injectSteps"][0]["systemMessage"]["systemMessage"])

        denied = self.run_hook_json(
            "PreToolUse",
            "guard_attack_files.py",
            tool_name="write_file",
            tool_args={"Path": ".exactory/math-search.lock", "Content": "x"},
            conversation_id="conv-math",
        )
        self.assertEqual(denied["decision"], "deny")
        self.assertIn("Discovery", denied["reason"])

        stopped = self.run_hook_json(
            "Stop",
            "continue_attack.py",
            conversation_id="conv-math",
            extra_fields={"fullyIdle": True, "terminationReason": "NO_TOOL_CALL", "continuationActive": False},
        )
        self.assertEqual(stopped["decision"], "continue")
        self.assertIn("Continue the focused objective", stopped["reason"])

    def test_session_start_bootstrap_injects_quoted_bin_path(self) -> None:
        process = subprocess.run(
            [sys.executable, str(ROOT / "antigravity/session_start.py")],
            cwd=str(ROOT),
            input="{}",
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(process.returncode, 0, process.stderr)
        output = json.loads(process.stdout)
        message = output["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn(str(ROOT / "bin"), message)
        self.assertIn("PATH", message)
        self.assertIn("antigravity/README.md", message)
        self.assertIn("Antigravity", message)


if __name__ == "__main__":
    unittest.main()
