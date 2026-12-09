"""Standalone text checks for the shared math-conjecturer skill."""
from __future__ import annotations

from pathlib import Path
import re
import unittest

SKILL_PATH = Path(__file__).resolve().parent.parent / "skills" / "math-conjecturer" / "SKILL.md"


def extract_section_text(markdown_text: str, heading: str) -> str:
    """Return the body of the top-level ``## <heading>`` section."""
    pattern = re.compile(rf"^## {re.escape(heading)}\n", re.MULTILINE)
    match = pattern.search(markdown_text)
    if match is None:
        raise AssertionError(f"Missing section heading: ## {heading}")
    next_match = re.search(r"^## ", markdown_text[match.end() :], re.MULTILINE)
    if next_match is None:
        return markdown_text[match.end() :]
    return markdown_text[match.end() : match.end() + next_match.start()]


class TestMathConjecturerSkillText(unittest.TestCase):
    def test_exact_reduction_and_two_count_passages_are_in_expected_sections(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")

        exploration_text = extract_section_text(skill_text, "Exploration")
        self.assertIn("exact_reduction", exploration_text)
        self.assertIn("An attack on a stated question.", exploration_text)

        formulation_text = extract_section_text(skill_text, "Formulation")
        self.assertIn("Record the rewriting in the forming call", formulation_text)

        value_text = extract_section_text(skill_text, "Value and the rubric")
        self.assertIn("A check by two counts.", value_text)


if __name__ == "__main__":
    unittest.main()
