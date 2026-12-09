"""Tests for the plugin manifest, the marketplace manifest, and the file layout."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import py_compile
import tempfile
import unittest
import warnings
from unittest import mock
from pathlib import Path

_PLUGIN_ROOT = Path(__file__).resolve().parent.parent
_MARKETPLACE_MANIFEST_PATH = (
    _PLUGIN_ROOT.parent / "marketplace" / ".claude-plugin" / "marketplace.json"
)


def _compile_python_source(path: Path) -> None:
    """Compile one source; a compile-time warning, such as an invalid escape
    sequence, is an error (Python 3.12 reports it as a SyntaxWarning)."""
    with tempfile.TemporaryDirectory() as scratch_dir, warnings.catch_warnings():
        warnings.simplefilter("error")
        py_compile.compile(str(path), cfile=os.path.join(scratch_dir, "out.pyc"), doraise=True)


def _load_bin_module(command_name: str):
    loader = importlib.machinery.SourceFileLoader(
        f"manifest_{command_name.replace('-', '_')}", str(_PLUGIN_ROOT / "bin" / command_name)
    )
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class TestPluginManifest(unittest.TestCase):
    def test_plugin_manifest_parses_and_carries_the_release_version(self) -> None:
        manifest = json.loads((_PLUGIN_ROOT / ".claude-plugin" / "plugin.json").read_text())
        self.assertEqual(manifest["name"], "exactory")
        self.assertEqual(manifest["version"], "0.94.1")

    def test_every_bin_user_agent_carries_the_manifest_version(self) -> None:
        version = json.loads(
            (_PLUGIN_ROOT / ".claude-plugin" / "plugin.json").read_text()
        )["version"]
        expected_ua_prefixes = {
            "exactory": f"exactory-client/{version}",
            "exactory-check": f"exactory-check/{version}",
            "exactory-derive": f"exactory-derive/{version}",
            "exactory-draft": f"exactory-draft/{version}",
            "exactory-lab": f"exactory-lab/{version}",
            "exactory-cohort": f"exactory-cohort/{version}",
            "exactory-research": f"exactory-research/{version}",
        }
        # `exactory-math` makes no request: it runs the math-solver harness in place,
        # so it carries no user agent and is not in the mapping above. Neither does
        # `exactory-runtime`, which installs and publishes managed hook releases locally.
        # Files only. CI compiles every bin before it runs the tests, and on Python 3.12
        # that writes a `bin/__pycache__` directory, which is a build artifact and not a
        # command this assertion is about.
        bin_names = sorted(
            path.name for path in (_PLUGIN_ROOT / "bin").iterdir() if path.is_file()
        )
        self.assertEqual(bin_names, sorted(list(expected_ua_prefixes) + ["exactory-math", "exactory-runtime"]))
        for command_name, expected_ua_prefix in expected_ua_prefixes.items():
            with self.subTest(command=command_name):
                module = _load_bin_module(command_name)
                self.assertTrue(module._USER_AGENT.startswith(expected_ua_prefix))


class TestMarketplaceManifest(unittest.TestCase):
    def setUp(self) -> None:
        if not _MARKETPLACE_MANIFEST_PATH.exists():
            self.skipTest("the marketplace repo is not checked out next to this one")

    def test_marketplace_lists_one_plugin_and_the_rename(self) -> None:
        manifest = json.loads(_MARKETPLACE_MANIFEST_PATH.read_text())
        self.assertEqual([entry["name"] for entry in manifest["plugins"]], ["exactory"])
        self.assertEqual(manifest["renames"], {"exactory-verifier": "exactory"})


class TestSkillLayout(unittest.TestCase):
    def test_every_skill_directory_has_a_skill_file_with_frontmatter(self) -> None:
        skill_dirs = [path for path in (_PLUGIN_ROOT / "skills").iterdir() if path.is_dir()]
        self.assertTrue(skill_dirs)
        for skill_dir in skill_dirs:
            with self.subTest(skill=skill_dir.name):
                lines = (skill_dir / "SKILL.md").read_text().splitlines()
                self.assertEqual(lines[0], "---")
                frontmatter = lines[1 : lines.index("---", 1)]
                self.assertIn(f"name: {skill_dir.name}", frontmatter)
                self.assertTrue(any(line.startswith("description:") for line in frontmatter))


class TestExecutableSources(unittest.TestCase):
    def test_math_stop_deadlines_allow_the_status_lookup_to_finish(self) -> None:
        spec = importlib.util.spec_from_file_location(
            "manifest_math_search", _PLUGIN_ROOT / "hooks/math_search.py"
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with mock.patch.object(module.subprocess, "run") as status:
            status.return_value.returncode = 0
            status.return_value.stdout = '{"kind":"execute_node","node_id":"sample"}'
            module.controller_call(Path("attack"), "next", session="codex:session")
        lookup_timeout = status.call_args.kwargs["timeout"]
        for config_path in ("hooks/hooks.json", "codex/hooks.json", "hooks.json"):
            with self.subTest(host_config=config_path):
                config = json.loads((_PLUGIN_ROOT / config_path).read_text())
                if config_path == "hooks.json":
                    stop_handlers = config["exactory"]["Stop"]
                else:
                    stop_handlers = [handler for group in config["hooks"]["Stop"]
                                     for handler in group["hooks"]]
                handlers = [handler for handler in stop_handlers
                            if "continue_attack.py" in handler["command"]]
                self.assertEqual(len(handlers), 1)
                self.assertGreater(handlers[0]["timeout"], lookup_timeout)

    def test_every_bin_command_has_a_shebang_and_compiles(self) -> None:
        bin_files = sorted(path for path in (_PLUGIN_ROOT / "bin").iterdir() if path.is_file())
        self.assertTrue(bin_files)
        for path in bin_files:
            with self.subTest(command=path.name):
                self.assertTrue(path.read_text().startswith("#!"))
                _compile_python_source(path)

    def test_every_research_harness_module_compiles_without_warnings(self) -> None:
        modules = sorted((_PLUGIN_ROOT / "research_harness").glob("*.py"))
        self.assertTrue(modules)
        for path in modules:
            with self.subTest(module=path.name):
                _compile_python_source(path)

    def test_every_hook_script_has_a_shebang_and_compiles(self) -> None:
        hooks_dir = _PLUGIN_ROOT / "hooks"
        self.assertTrue(hooks_dir.is_dir())
        hook_scripts = sorted(hooks_dir.glob("*.py"))
        self.assertTrue(hook_scripts)
        for path in hook_scripts:
            with self.subTest(script=path.name):
                self.assertTrue(path.read_text().startswith("#!"))
                _compile_python_source(path)


if __name__ == "__main__":
    unittest.main()
