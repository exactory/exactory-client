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


    def test_top_level_headings_are_preserved(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")
        self.assertEqual(
            re.findall(r"^## (.+)$", skill_text, re.MULTILINE),
            [
                "Security rule, before anything else",
                "Who can write",
                "The output folders",
                "Exploration",
                "Candidates and the slate",
                "Formulation",
                "The attempt",
                "Openness",
                "Value and the rubric",
                "Reviews and the decision",
                "Compose and post a problem",
                "What not to do",
            ],
        )
        self.assertTrue(skill_text.startswith("---\nname: math-conjecturer\n"))
        self.assertIn("\n---\n\n# Create and post open math problems\n", skill_text)

    def test_first_question_contract_and_cases_are_complete(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")
        exploration = extract_section_text(skill_text, "Exploration")
        start = exploration.index("### First-question contract\n")
        end = exploration.index(
            "\nCandidates come from five kinds of source.", start
        )
        contract = exploration[start:end]
        flat = " ".join(contract.split())

        self.assertEqual(
            [int(value) for value in re.findall(r"^Case (\d+)\.", contract, re.M)],
            list(range(1, 20)),
        )
        for required in (
            "exactory-problem-first-question-v1",
            "decided cases version 1",
            "A tie, a high potential grade or an attractive consequence cannot",
            "routine_basis = named_statement",
            "routine_basis = both_blind_bars",
            "including inherited context and refresh history",
            "A gap, suggestion or unclear item cannot support this basis.",
            "One isolated value does not establish a series.",
            "Exact rank differs from a lower bound on rank.",
            "Algebraic rank differs from analytic rank.",
            "Infinitude differs from asymptotic density.",
            "Passing that test gives no exemption from the first judgment.",
            "Permission to record an expected tie does not waive",
            "Proposal 20 is not an adopted case.",
            "they do not confer admission independently",
            "not thereby statistically independent evidence",
        ):
            with self.subTest(required=required):
                self.assertIn(required, flat)

        for number, line in enumerate(contract.splitlines(), start=1):
            with self.subTest(contract_line=number):
                self.assertLessEqual(len(line), 100)

    def test_historical_cases_keep_statement_and_access_limits(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")
        exploration = extract_section_text(skill_text, "Exploration")
        cases = {}
        matches = list(re.finditer(r"^Case (\d+)\.", exploration, re.M))
        for index, match in enumerate(matches):
            end = matches[index + 1].start() if index + 1 < len(matches) else len(
                exploration
            )
            cases[int(match.group(1))] = " ".join(
                exploration[match.start():end].split()
            )

        for number in range(6, 13):
            with self.subTest(case=number):
                self.assertIn("no full-text source opened", cases[number])

        self.assertIn("does not certify a proved equivalence", cases[6])
        self.assertIn("Already proved Roth and Faltings", cases[7])
        self.assertIn("sufficiently large exponents", cases[7])
        self.assertIn("every 2-connected cubic planar graph", cases[8])
        self.assertIn("Nonplanar cubic graphs and snarks", cases[8])
        self.assertIn("For each r in {0, 1}", cases[9])
        self.assertIn("0 < |d| < X", cases[9])
        self.assertIn("r_an(E^d/Q) = r", cases[9])
        self.assertIn("tends to 1/2", cases[9])
        self.assertIn("only abstract/introduction retrieval for S9c", cases[9])
        self.assertIn(
            "This does not assert that a full text was never opened.", cases[9]
        )
        self.assertIn("divergent-reciprocal-sum", cases[10])
        self.assertIn("independent of the finite field and the set", cases[11])
        self.assertIn("|K| >= C_n q^n", cases[11])
        self.assertIn("(n + 2)/2", cases[11])
        self.assertIn("remains at level 1", cases[11])
        self.assertIn("abstract/API retrievals", cases[12])
        self.assertIn("S12d as metadata", cases[12])
        self.assertIn("ranks 5, 6 and 7 is excluded", cases[12])
        self.assertIn("first-question candidate needing its tie", cases[18])
        self.assertIn("any independently supported routine judgment", cases[18])

    def test_selection_contract_precedes_potential(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")
        slate = " ".join(
            extract_section_text(skill_text, "Candidates and the slate").split()
        )
        for required in (
            "Before any nonempty selection",
            "one current v6 slate review in each effective bar slot",
            "context.first_question_round",
            "value.first_question",
            "first_question:<review-id>:<candidate-id>",
            "The first-question state is evaluated before potential.",
            "An adjudication cannot replace a missing review.",
            "Clearing one objection leaves the others in place.",
            "Its presence in history is not itself a blocker.",
            "Every supporting ground belongs to that objection.",
            "including uncontested grounds",
            "not_binding",
            "problem_slate_first_question_unreviewed",
            "problem_candidate_question_held",
            "problem_candidate_question_contested",
            "problem_slate_candidate_below_threshold",
            "An empty selection creates no new first-question pair requirement.",
            "An already posted subject retains its publication standing",
        ):
            with self.subTest(required=required):
                self.assertIn(required, slate)

        self.assertNotIn("Otherwise the review is optional", slate)
        self.assertNotIn("prefer the stated form", slate)

    def test_openness_accounts_and_count_certificate_are_consistent(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")
        openness = " ".join(
            extract_section_text(skill_text, "Openness").split()
        )
        value = " ".join(
            extract_section_text(skill_text, "Value and the rubric").split()
        )
        self.assertIn("finding version 3", openness)
        self.assertIn("field_has_question", openness)
        self.assertIn("does not claim that the candidate was proved or refuted", openness)
        self.assertIn("one openness reviewer cannot", openness)

        for required in (
            "Keep `accounts_version = 2`",
            "`relations.earlier_statement` means an earlier statement",
            "A comparison need not be an implication or equivalence",
            "A high B1 or B2 grade cannot waive A3.",
            "E-F requires significance at least 2",
            "E-A and E-N require at least 3",
            "`A + E - M`",
            "When this nonnegative upper bound is less than 1",
            "`|N - 10| <= 1`",
            "`11 <= N <= 11`",
            "negative computed upper bound indicates inconsistent premises",
            "Finding the candidate itself printed supports refusal",
        ):
            with self.subTest(required=required):
                self.assertIn(required, value)

    def test_search_way_order_and_question_with_cases_are_preserved(self) -> None:
        skill_text = SKILL_PATH.read_text(encoding="utf-8")
        exploration = extract_section_text(skill_text, "Exploration")
        ways = re.findall(
            r"^\d\. `(raise_deferred|pose_stated_item|study_refutation|"
            r"attack_stated_question|next_exploration)` applies",
            exploration,
            re.MULTILINE,
        )
        self.assertEqual(
            ways,
            [
                "raise_deferred",
                "pose_stated_item",
                "study_refutation",
                "attack_stated_question",
                "next_exploration",
            ],
        )
        formulation = " ".join(
            extract_section_text(skill_text, "Formulation").split()
        )
        self.assertIn("only when neither form is possible", formulation)
        self.assertIn("partial result or note", formulation)

if __name__ == "__main__":
    unittest.main()
