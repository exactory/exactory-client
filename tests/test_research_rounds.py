"""Development rounds: decisions, reviews, admissions, assessments and the round gate."""
from __future__ import annotations

import copy
from pathlib import Path
import tempfile
from unittest.mock import patch

from literature_fixtures import FIELDS
from research_fixtures import atom, client, entry, xml_response
from research_harness import predictions, principles, publication, resources, rounds
from research_harness.acquisition import collect_cohort
from research_harness.cli import status_report
from research_harness.cohort_evidence import cohort_report
from research_harness.errors import ResearchError
from research_harness.evaluation import Evaluation
from integration_fixtures import account_fixture_citations
from rounds_fixtures import RoundsCase


class RoundDecisionTests(RoundsCase):


    pass


class RoundReviewTests(RoundsCase):


    pass


class RoundAdmissionTests(RoundsCase):


    pass


class RoundLiteratureTests(RoundsCase):


    pass


class PredictionTests(RoundsCase):

    pass


class RoundAssessmentTests(RoundsCase):


    pass


class RoundGateTests(RoundsCase):
    def gate(self):
        from research_harness.gates import gate_report
        return gate_report(self.store, "round")

    @staticmethod
    def gate_codes(report):
        return [o["code"] for o in report["obligations"]]


class RoundStatusTests(RoundsCase):
    def gate_report(self):
        from research_harness.gates import gate_report
        return gate_report(self.store, "round")

    def test_status_at_evaluate_carries_publication_and_round_obligations_in_priority_order(self):
        from research_harness.cli import status_report
        from research_harness.report_views import status_summary
        self.pin()
        self.set_stage("literature")
        report = status_report(self.store)
        self.assertNotIn("round_decision_missing", [o["code"] for o in report["obligations"]])
        self.assertIn("research_intent_missing", [o["code"] for o in report["obligations"]])
        self.assertEqual(report["round"]["number"], 1)
        self.set_stage("evaluate")
        report = status_report(self.store)
        self.assertEqual([o["code"] for o in report["obligations"]], ["research_intent_missing"])
        self.assertFalse(report["ready"])
        self.assertEqual(report["next"]["code"], "research_intent_missing")
        (self.root / "draft/paper.pdf").write_bytes(b"%PDF-1.4\n% changed\n%%EOF")
        report = status_report(self.store)
        self.assertEqual({o["code"] for o in report["obligations"]}, {"publication_artifact_changed", "research_intent_missing"})
        self.assertEqual(report["counts"]["obligations"], len(report["obligations"]))
        summary = status_summary(status_report(self.store))
        self.assertEqual(summary["round"], rounds.round_summary(self.gate_report()))

    def test_a_manuscript_awaiting_reviews_is_led_to_the_reviews_before_the_round(self):
        from research_harness.cli import status_report
        self.pin(reviews=0, measure=False)
        self.set_stage("evaluate")
        codes = [o["code"] for o in status_report(self.store)["obligations"]]
        self.assertEqual(set(codes), {"manuscript_reviews_required", "research_intent_missing"})

    def test_the_round_summary_is_bounded_and_carries_the_active_round(self):
        from research_harness.cli import status_report
        from research_harness.operations import prepared_mutation
        # Before any admission: no limits, no development account, no progress and no usage.
        summary = status_report(self.store)["round"]
        self.assertEqual((summary["number"], summary["active"], summary["limits"], summary["budget"], summary["progress"],
                          summary["usage"]), (1, False, None, None, None, None))
        decision, review, admission = self.open_round()
        self.record_purpose("downstream", "downstream-r2")
        summary = status_report(self.store)["round"]
        self.assertEqual((summary["number"], summary["active"], summary["decision"], summary["assessed"]), (2, True, None, False))
        self.assertEqual(summary["progress"], {"fresh_purposes": ["downstream"], "exemplar": False, "cycles": 0,
                                               "new_claims": 0, "dropped_claims": 0, "readings": 0})
        self.assertIsNone(summary["measurement"])
        # The admitted round's limits, the development budget line and the usage since the admission (spec sections 12 and 14).
        self.assertEqual(summary["limits"], admission["resource_limits"])
        self.assertEqual(summary["budget"]["rounds"], {"limit": None, "charged": 1, "reserved": 0, "unknown": 0})
        self.assertEqual(summary["usage"]["literature"]["network_requests"], 0)
        self.assertTrue(set(summary["usage"]) <= {"literature", "experiment"})
        self.assertEqual(sorted(summary), ["active", "analysis", "assessed", "budget", "decision", "limits", "measurement",
                                           "number", "obligations", "progress", "usage"])
        self.run_round_work("r2-work")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        # A charge inside the round, through the real account: the usage is the difference since the admission.
        self.mutate(lambda store, payload, **identity: prepared_mutation(store, "test.charge", payload,
                    lambda records, value: ([resources.charge(records, "literature", {"network_requests": 3})], {}), **identity), {})
        summary = status_report(self.store)["round"]
        self.assertEqual((summary["active"], summary["decision"], summary["assessed"]), (True, None, False))
        self.assertEqual(summary["usage"]["literature"]["network_requests"], 3)
        self.mutate(rounds.assess_round, self.assess_payload(admission, bundle))
        summary = status_report(self.store)["round"]
        self.assertEqual((summary["active"], summary["decision"], summary["assessed"]), (False, None, True))
        self.assertEqual((summary["progress"]["cycles"], summary["progress"]["new_claims"]), (1, 1))
        # Adopting a managed workspace preserves the historical report. Its new
        # authorization obligation does not turn old evidence into approval.
        self.set_stage("evaluate")
        managed_summary = status_report(self.store)["round"]
        self.assertEqual(managed_summary, summary)
        self.assertEqual({o["code"] for o in self.gate_report()["obligations"]}, {"research_intent_missing"})
        # The manuscript changed after the assessment: no bundle is current, and the round's counts are still reported.
        (self.root / "draft/paper.pdf").write_bytes(b"%PDF-1.4\n% changed\n%%EOF")
        summary = status_report(self.store)["round"]
        self.assertEqual((summary["active"], summary["assessed"], summary["progress"]["cycles"]), (False, False, 1))


class ConstitutionUpgradeTests(RoundsCase):
    """Legacy claim hashes retain their old standing; synthesis staleness is advisory.

    This fixture's earlier contract has different bytes from the archived v6
    compatibility contract. Adoption clears only its configuration obligation.
    """

    def assert_advisory_synthesis(self):
        preparation = status_report(self.store)["preparation"]
        self.assertTrue(preparation["advisory"])
        self.assertIn("synthesis_dependencies_stale", {o["code"] for o in preparation["obligations"]})

    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.shipped = principles.CONSTITUTION_PATH.read_text(encoding="utf-8")
        self.policy = Path(directory.name) / "RESEARCH_CONSTITUTION.md"
        earlier = self.shipped.split("\n## Development across rounds")[0].replace("Version: 4", "Version: 2", 1)
        self.assertNotEqual(earlier, self.shipped)
        self.policy.write_text(earlier, encoding="utf-8")
        patcher = patch.object(principles, "CONSTITUTION_PATH", self.policy)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()

    def codes(self):
        return sorted({o["code"] for o in status_report(self.store)["obligations"]})

    def upgrade(self):
        """The plugin update: the distributed constitution becomes the shipped Version 4."""
        self.policy.write_text(self.shipped, encoding="utf-8")

    def adopt(self):
        previous = self.store.snapshot()["records"]["configuration"]["research"]["constitution"]["sha256"]
        self.mutate(principles.revalidate_constitution, {"previous_sha256": previous, "reason": "Adopt Version 4."})

    def test_a_study_before_evaluate_keeps_claims_current_across_constitution_adoption(self):
        self.set_stage("experiment")
        self.assertEqual(self.codes(), ["research_intent_missing"])
        self.upgrade()
        self.assertEqual(self.codes(), ["constitution_revalidation_required", "research_intent_missing"])
        self.assert_advisory_synthesis()
        self.adopt()
        self.assertEqual(self.codes(), ["research_intent_missing"])
        self.assert_advisory_synthesis()

    def test_a_study_at_evaluate_keeps_its_pin_across_adoption_and_repins_changed_science(self):
        bundle = self.pin()
        self.set_stage("evaluate")
        self.assertEqual(self.codes(), ["research_intent_missing"])
        self.upgrade()
        self.assertEqual(self.codes(), ["constitution_revalidation_required", "readiness_required", "research_intent_missing"])
        self.assert_advisory_synthesis()
        self.adopt()
        self.assertEqual(self.codes(), ["research_intent_missing"])
        self.assert_advisory_synthesis()
        self.refresh_synthesis("v3")
        self.recandidate("v3", alternative="not_useful")
        self.assertEqual(self.codes(), ["publication_readiness_stale", "research_intent_missing"])
        from managed_strategy_fixtures import result_decision
        result_decision(self)
        self.assertNotIn('research_intent_missing', self.codes())
        self.assertIn('publication_readiness_stale', self.codes())
        current = self.pin(identifier="paper-v3")
        self.assertNotEqual(current['digest'], bundle['digest'])
        self.assertNotIn('publication_readiness_stale', self.codes())
        self.assertIn('research_post_measurement_decision_required', self.codes())
