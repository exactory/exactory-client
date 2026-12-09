"""Focused selections of the original test_research_rounds tests."""
from __future__ import annotations

import test_research_rounds as fixtures
from test_research_rounds import (
    Evaluation,
    ResearchError,
    account_fixture_citations,
    copy,
    predictions,
    publication,
    resources,
    rounds,
)


class PredictionTests(fixtures.PredictionTests):
    def test_a_prediction_binds_the_bundle_the_cohort_and_a_blind_assessor(self):
        self.assert_error("publication_bundle_missing", lambda: self.mutate(predictions.record_prediction,
                                                                            self.prediction_payload({"digest": "0" * 64}, "predictor-0")))
        bundle = self.pin(measure=False)
        recorded = self.mutate(predictions.record_prediction, self.prediction_payload(bundle, "predictor-a"))["result"]
        self.assertEqual(recorded["prediction"]["percentile"], 30)
        self.assertEqual(recorded["bundle_digest"], bundle["digest"])
        wrong_cohort = self.prediction_payload(bundle, "predictor-b")
        wrong_cohort["prediction"]["category"] = "cs.CL"
        self.assert_error("prediction_cohort_mismatch", lambda: self.mutate(predictions.record_prediction, wrong_cohort))
        wrong_band = self.prediction_payload(bundle, "predictor-c", percentile=10, band=(20, 40))
        self.assert_error("invalid_prediction", lambda: self.mutate(predictions.record_prediction, wrong_band))
        out_of_range = self.prediction_payload(bundle, "predictor-c", percentile=100, band=(90, 101))
        self.assert_error("invalid_prediction", lambda: self.mutate(predictions.record_prediction, out_of_range))
        again = self.prediction_payload(bundle, "Predictor-A")
        self.assert_error("manuscript_prediction_duplicate", lambda: self.mutate(predictions.record_prediction, again))
        author = self.prediction_payload(bundle, "cycle-author")
        self.assert_error("review_not_independent", lambda: self.mutate(predictions.record_prediction, author))
        sighted = self.prediction_payload(bundle, "predictor-d")
        sighted["blind"] = False
        self.assert_error("review_not_independent", lambda: self.mutate(predictions.record_prediction, sighted))
        stale = self.prediction_payload(bundle, "predictor-e")
        stale["bundle_digest"] = "0" * 64
        self.assert_error("publication_review_stale", lambda: self.mutate(predictions.record_prediction, stale))

    def test_measurement_summary_reports_medians_and_spreads(self):
        bundle = self.pin(measure=False)
        self.measure(bundle, "one", percentiles=(30, 25, 40))
        summary = predictions.measurement_summary(self.store.snapshot()["records"], bundle)
        self.assertEqual(summary["predictions"], {"count": 3, "percentile": {"median": 30, "spread": [25, 40]}})
        self.assertEqual(summary["reviews"]["count"], 3)
        self.assertEqual(sorted(summary["reviews"]), ["contribution", "count", "overall", "presentation", "soundness"])
        self.assertEqual(summary["reviews"]["overall"], {"median": 6, "spread": [6, 6]})
        self.assertEqual(summary["reviews"]["contribution"], {"median": 3, "spread": [3, 3]})
        # Two more reviews by one assessor on this bundle, as records written before the duplicate
        # rule existed: the assessor's latest stands, as the publication gate selects it.
        saved = self.store.snapshot()["records"]["manuscript_review"]["measure-one-1"]
        self.write_record("manuscript_review", dict(saved, id="measure-one-1-later", reviewed_revision=self.store.revision + 1,
                                                    assessor=dict(saved["assessor"], id="Measure-One-1"), core=dict(saved["core"], overall=10)))
        summary = predictions.measurement_summary(self.store.snapshot()["records"], bundle)
        self.assertEqual(summary["reviews"]["count"], 3)
        self.assertEqual(summary["reviews"]["overall"], {"median": 6, "spread": [6, 10]})
        self.write_record("manuscript_review", dict(saved, id="measure-one-1-superseded", reviewed_revision=0, core=dict(saved["core"], overall=1)))
        summary = predictions.measurement_summary(self.store.snapshot()["records"], bundle)
        self.assertEqual(summary["reviews"]["count"], 3)
        self.assertEqual(summary["reviews"]["overall"], {"median": 6, "spread": [6, 10]})
        self.assertEqual({r["id"] for r in publication.publication_report(self.store)["reviews"] if r["id"].startswith("measure-one-1")},
                         {"measure-one-1-later"})
        empty = predictions.measurement_summary(self.store.snapshot()["records"], {"digest": "0" * 64})
        self.assertEqual(empty["predictions"], {"count": 0, "percentile": {"median": None, "spread": None}})
        self.assertEqual(empty["reviews"]["count"], 0)
        self.assertEqual(empty["reviews"]["overall"], {"median": None, "spread": None})


class RoundAssessmentTests(fixtures.RoundAssessmentTests):
    def test_a_productive_round_is_assessed_with_derived_progress(self):
        from research_harness.operations import prepared_mutation
        from research_harness.reading import record_reading
        decision, review, admission = self.open_round()
        # An abstract reading inside the round is not one of the round's full readings.
        self.mutate(record_reading, self.abstract_note(self.links[1]["version_id"], "abstract-r2"))
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2", measure=False)
        self.measure(bundle, "r2")
        # A charge inside the round, through the real account: the round's usage is the difference since its opening.
        self.mutate(lambda store, payload, **identity: prepared_mutation(store, "test.charge", payload,
                    lambda records, value: ([resources.charge(records, "literature", {"network_requests": 3})], {}), **identity), {})
        assessed = self.mutate(rounds.assess_round, self.assess_payload(admission, bundle))["result"]
        derived = assessed["derived"]
        self.assertEqual(sorted(derived["fresh_purposes"]), ["changes", "downstream", "exemplars", "next_step"])
        self.assertTrue(derived["exemplar"])
        self.assertEqual(derived["cycles"], ["cycle-r2"])
        self.assertEqual((derived["new_claim_ids"], derived["dropped_claim_ids"]), (["wider"], []))
        self.assertEqual((derived["revised_claim_ids"], derived["superseded_claim_ids"]), ([], []))
        self.assertEqual(derived["measurement"]["predictions"]["count"], 3)
        self.assertEqual(derived["measurement"], predictions.measurement_summary(self.store.snapshot()["records"], bundle))
        # The round read its exemplar in full once; its admission charged the round, and the charge above its requests.
        self.assertEqual(derived["readings"], 1)
        self.assertEqual(derived["usage"]["literature"]["network_requests"], 3)
        self.assertEqual(derived["usage"]["development"]["rounds"], 1)
        self.assertEqual((assessed["successful"], assessed["unproductive"]), (True, False))
        self.assertEqual((assessed["round_id"], assessed["bundle_digest"]), (admission["id"], bundle["digest"]))
        self.assertEqual(assessed["assessed_revision"], self.store.revision)
        self.assert_error("round_already_assessed", lambda: self.mutate(rounds.assess_round, self.assess_payload(admission, bundle)))

    def test_a_productive_round_without_an_observed_criterion_is_unsuccessful(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        assessed = self.mutate(rounds.assess_round, self.assess_payload(admission, bundle, observed=False))["result"]
        self.assertEqual((assessed["successful"], assessed["unproductive"]), (False, False))

    def test_a_round_assessed_on_a_superseded_bundle_is_assessed_again_on_the_current_one(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        superseded = self.pin(self.claims("wider"), identifier="paper-r2")
        first = self.mutate(rounds.assess_round, self.assess_payload(admission, superseded))["result"]
        (self.root / "draft/abstract.txt").write_text("The exact finite bound was enumerated over the wider range.")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2-revised")
        # The assessment binds the superseded bundle: the closing decision needs one on the current bundle.
        stop = self.decision_payload(bundle, closes=2, decision="stop")
        self.assert_error("round_assessment_missing", lambda: self.mutate(rounds.record_round, stop))
        again = dict(self.assess_payload(admission, bundle), id="round-2-assessment-revised")
        second = self.mutate(rounds.assess_round, again)["result"]
        self.assertEqual((second["round_id"], second["bundle_digest"]), (admission["id"], bundle["digest"]))
        self.assertEqual(rounds.assessment_for(self.store.snapshot()["records"], admission["id"])["id"], second["id"])
        self.assertNotEqual(first["id"], second["id"])
        self.assertEqual(self.mutate(rounds.record_round, stop)["result"]["decision"], "stop")
        third = dict(again, id="round-2-assessment-third")
        self.assert_error("round_already_assessed", lambda: self.mutate(rounds.assess_round, third))

    def test_an_earlier_round_is_not_assessed_on_a_later_round_bundle(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        first = self.mutate(rounds.assess_round, self.assess_payload(admission, bundle))["result"]
        self.open_round(bundle, closes=2, statement="Extend the finite bound to every integer in [0, 7].")
        self.run_round_work("r3")
        later = self.pin(self.claims("wider"), identifier="paper-r3")
        # Round 2 is closed; its assessment stands as the one its decision was made on.
        stale = dict(self.assess_payload(admission, later), id="round-2-assessment-late")
        self.assert_error("invalid_round", lambda: self.mutate(rounds.assess_round, stale))
        self.assertEqual(rounds.assessment_for(self.store.snapshot()["records"], admission["id"])["id"], first["id"])

    def test_an_unproductive_round_is_unsuccessful_even_when_a_criterion_is_observed(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2", new_cycle=False)
        bundle = self.pin(identifier="paper-r2")
        assessed = self.mutate(rounds.assess_round, self.assess_payload(admission, bundle, observed=True))["result"]
        self.assertEqual((assessed["successful"], assessed["unproductive"]), (False, True))
        self.assertEqual(assessed["derived"]["cycles"], [])
        self.assertEqual(assessed["derived"]["new_claim_ids"], [])

    def test_an_unproductive_round_lacks_a_fresh_search_the_round_exemplar_or_a_new_cycle(self):
        from research_harness.reading import require_fulltext
        decision, review, admission = self.open_round()
        # A verification-profile exemplar requirement inside the round is not the round's exemplar.
        self.mutate(require_fulltext, {"id": "exemplar-verification-r2", "profile": "verification", "version_id": self.links[1]["version_id"],
                                       "purpose": "exemplar", "reason": "A verification-profile requirement is not the round's exemplar."})
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        records = self.store.snapshot()["records"]
        evaluation = Evaluation(records, self.artifacts)
        self.assertFalse(rounds.derive_progress(records, evaluation, admission, bundle)["unproductive"])
        # As if the round had opened with the `changes` search it recorded: three purposes fresh, not four.
        stale_search = copy.deepcopy(admission)
        stale_search["opening"]["search_selection"]["changes"] = records["search_selection"]["research:changes"]["search_id"]
        progress = rounds.derive_progress(records, evaluation, stale_search, bundle)
        self.assertEqual((progress["fresh_purposes"], progress["unproductive"]), (["downstream", "exemplars", "next_step"], True))
        # As if the round had opened with the exemplar requirement it recorded.
        stale_exemplar = copy.deepcopy(admission)
        stale_exemplar["opening"]["requirement_ids"].append("exemplar-r2")
        progress = rounds.derive_progress(records, evaluation, stale_exemplar, bundle)
        self.assertEqual((progress["exemplar"], progress["unproductive"]), (False, True))
        # As if the round had opened with the cycle it planned and assessed.
        stale_cycle = copy.deepcopy(admission)
        stale_cycle["opening"]["cycle_ids"].append("cycle-r2")
        progress = rounds.derive_progress(records, evaluation, stale_cycle, bundle)
        self.assertEqual((progress["cycles"], progress["unproductive"]), ([], True))

    def test_claims_continuity_marks_revised_superseded_and_dropped_claims(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        records = self.store.snapshot()["records"]
        evaluation = Evaluation(records, self.artifacts)
        rewritten = [{"id": "bound", "claim": "The maximum is 10."}, {"id": "wider", "claim": "Claim wider holds."}]
        bundle = self.pin(rewritten, identifier="paper-rewritten")
        progress = rounds.derive_progress(self.store.snapshot()["records"], evaluation, admission, bundle)
        self.assertEqual((progress["changed_claim_ids"], progress["revised_claim_ids"], progress["dropped_claim_ids"]), (["bound"], [], []))
        bundle = self.pin(self.claims("wider", revised=["bound"]), identifier="paper-revised")
        progress = rounds.derive_progress(self.store.snapshot()["records"], evaluation, admission, bundle)
        self.assertEqual((progress["new_claim_ids"], progress["revised_claim_ids"], progress["dropped_claim_ids"]), (["wider"], ["bound"], []))
        self.assertEqual(progress["changed_claim_ids"], [])
        bundle = self.pin(self.claims("wider", superseded=["bound"]), identifier="paper-superseded")
        progress = rounds.derive_progress(self.store.snapshot()["records"], evaluation, admission, bundle)
        self.assertEqual((progress["superseded_claim_ids"], progress["dropped_claim_ids"]), (["bound"], []))
        (self.root / "evidence/claims.json").write_text('[{"id": "wider", "claim": "Claim wider holds."}]')
        bundle = self.mutate(publication.prepare_publication, {"id": "paper-dropped", "files": {"pdf": "draft/paper.pdf",
            "abstract": "draft/abstract.txt", "bibliography": "draft/references.bib", "claims": "evidence/claims.json", "sources": None},
            "claim_evidence": [{"claim_id": "wider", "evidence": [self.result_evidence(self.execution_payload)]}],
            "citation_accounting": account_fixture_citations(self)})["result"]
        progress = rounds.derive_progress(self.store.snapshot()["records"], evaluation, admission, bundle)
        self.assertEqual(progress["dropped_claim_ids"], ["bound"])
        without = rounds.derive_progress(self.store.snapshot()["records"], evaluation, admission, None)
        self.assertEqual((without["new_claim_ids"], without["changed_claim_ids"], without["dropped_claim_ids"], without["measurement"]),
                         ([], [], [], None))
        self.assertEqual((without["cycles"], without["unproductive"]), (["cycle-r2"], True))

    def test_every_criterion_and_stop_condition_is_judged_once_on_the_current_bundle(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        stale = self.assess_payload(admission, bundle)
        stale["bundle_digest"] = "0" * 64
        self.assert_error("round_bundle_mismatch", lambda: self.mutate(rounds.assess_round, stale))
        absent = self.assess_payload(admission, bundle)
        absent["round_id"] = "absent"
        self.assert_error("unknown_round", lambda: self.mutate(rounds.assess_round, absent))
        for edit in (lambda p: p.update(criteria=[]),
                     lambda p: p["criteria"].append(dict(p["criteria"][0])),
                     lambda p: p["criteria"][0].update(id=["sc-wider"]),
                     lambda p: p.update(round_id=["round-2"]),
                     lambda p: p["criteria"][0]["evidence"].append({"kind": "review", "review_id": ["x"]}),
                     lambda p: p["criteria"][0].update(status="passed"),
                     lambda p: p["stop_conditions"][0].update(id="other")):
            payload = self.assess_payload(admission, bundle)
            edit(payload)
            self.assert_error("invalid_round", lambda: self.mutate(rounds.assess_round, payload))

    def test_every_criterion_of_a_two_criterion_goal_is_judged_with_evidence(self):
        payload = self.decision_payload(self.pin())
        payload["next"]["goal"]["success_criteria"].append(
            {"id": "sc-scope", "kind": "scope", "statement": "The assessed scope covers [0, 5] under the stated assumptions."})
        decision, review, admission = self.open_round(payload=payload)
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        # Only sc-wider judged; sc-wider judged without evidence.
        for edit in (lambda p: p["criteria"].pop(), lambda p: p["criteria"][0].update(evidence=[])):
            payload = self.assess_payload(admission, bundle)
            edit(payload)
            self.assert_error("invalid_round", lambda: self.mutate(rounds.assess_round, payload))
        judged = self.assess_payload(admission, bundle)
        judged["criteria"][1]["status"] = "unresolved"
        assessed = self.mutate(rounds.assess_round, judged)["result"]
        self.assertEqual([c["id"] for c in assessed["payload"]["criteria"]], ["sc-wider", "sc-scope"])
        self.assertTrue(assessed["successful"])


class RoundGateTests(fixtures.RoundGateTests):
    def test_a_stop_after_an_assessed_round_permits_deposit(self):
        from research_harness.gates import validate_transition
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        self.mutate(rounds.assess_round, self.assess_payload(admission, bundle))
        stop = self.mutate(rounds.record_round, self.decision_payload(bundle, closes=2, decision="stop"))["result"]
        self.mutate(rounds.record_round_review, self.review_payload(stop))
        records = self.store.snapshot()["records"]
        validate_transition(records, Evaluation(records, self.artifacts), {"stage": "evaluate", "status": "pending"},
                            {"stage": "deposit", "status": "pending"})

    def test_a_stop_decision_makes_the_gate_ready(self):
        bundle = self.pin()
        decision = self.mutate(rounds.record_round, self.decision_payload(bundle, decision="stop"))["result"]
        self.mutate(rounds.record_round_review, self.review_payload(decision))
        report = self.gate()
        self.assertEqual((report["ready"], report["decision"], report["next"]), (True, "stop", None))
        # The decision needed the bundle's complete measurement, which the fixture recorded with the pin.
        self.assertEqual((report["measurement"]["complete"], report["measurement"]["reviews"]["count"]), (True, 3))

    def test_a_stop_does_not_enter_a_development_round(self):
        from research_harness.gates import validate_transition
        bundle = self.pin()
        decision = self.mutate(rounds.record_round, self.decision_payload(bundle, decision="stop"))["result"]
        self.mutate(rounds.record_round_review, self.review_payload(decision))
        records = self.store.snapshot()["records"]
        with self.assertRaises(ResearchError) as raised:
            validate_transition(records, Evaluation(records, self.artifacts), {"stage": "evaluate", "status": "pending"},
                                {"stage": "literature", "status": "pending"})
        self.assertEqual((raised.exception.code, raised.exception.details["decision"]), ("readiness_required", "stop"))

    def test_an_exhausted_development_budget_is_a_round_gate_obligation(self):
        from research_harness.resources import set_budget
        limits = {unit: None for unit in ("network_requests", "source_bytes", "readings", "screenings",
                                          "model_input_tokens", "model_output_tokens", "wall_seconds", "rounds")}
        self.mutate(set_budget, {"profile": "research", "purpose": "development", "limits": dict(limits, rounds=1),
                                 "reason": "One development round at most."})
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        bundle = self.pin(self.claims("wider"), identifier="paper-r2")
        self.mutate(rounds.assess_round, self.assess_payload(admission, bundle))
        report = self.gate()
        self.assertEqual(self.gate_codes(report), ["resource_budget_exhausted", "round_decision_missing"])
        self.assertEqual((report["obligations"][0]["purpose"], report["obligations"][0]["unit"]), ("development", "rounds"))
        self.assertEqual(report["budget"]["rounds"], {"limit": 1, "charged": 1, "reserved": 0, "unknown": 0})
        another = self.decision_payload(bundle, closes=2, statement="Extend the finite bound to every integer in [0, 7].")
        self.assert_error("resource_budget_exhausted", lambda: self.mutate(rounds.record_round, another))
        stop =self.mutate(rounds.record_round, self.decision_payload(bundle, closes=2, decision="stop"))["result"]
        self.assertEqual(self.gate_codes(self.gate()), ["resource_budget_exhausted", "round_review_missing"])
        self.mutate(rounds.record_round_review, self.review_payload(stop))
        report = self.gate()
        self.assertEqual((report["ready"], report["decision"]), (True, "stop"))

    def test_the_gate_reports_the_round_claims_and_the_stale_assessment(self):
        from research_harness.gates import validate_transition
        decision, review, admission = self.open_round()
        self.run_round_work("r2")
        bundle = self.pin(identifier="paper-r2")
        report = self.gate()
        self.assertEqual(self.gate_codes(report), ["round_claim_missing", "round_assessment_missing"])
        self.assertEqual((report["decision"], report["assessed"]), (None, False))
        (self.root / "evidence/claims.json").write_text('[{"id": "wider", "claim": "Claim wider holds."}]')
        bundle = self.mutate(publication.prepare_publication, {"id": "paper-dropped", "files": {"pdf": "draft/paper.pdf",
            "abstract": "draft/abstract.txt", "bibliography": "draft/references.bib", "claims": "evidence/claims.json", "sources": None},
            "claim_evidence": [{"claim_id": "wider", "evidence": [self.result_evidence(self.execution_payload)]}],
            "citation_accounting": account_fixture_citations(self)})["result"]
        report = self.gate()
        self.assertEqual(self.gate_codes(report), ["round_claims_dropped", "round_assessment_missing"])
        self.assertEqual(report["obligations"][0]["claim_ids"], ["bound"])
        bundle = self.pin([{"id": "bound", "claim": "The maximum is 10."}, {"id": "wider", "claim": "Claim wider holds."}], identifier="paper-changed")
        self.assertEqual(self.gate_codes(self.gate()), ["round_claims_dropped", "round_assessment_missing"])
        bundle = self.pin(self.claims("wider"), identifier="paper-r2-final")
        self.assertEqual(self.gate_codes(self.gate()), ["round_assessment_missing"])
        # The publication gate passes on this bundle; the round rule refuses deposit with the active round's obligations.
        records = self.store.snapshot()["records"]
        with self.assertRaises(ResearchError) as raised:
            validate_transition(records, Evaluation(records, self.artifacts), {"stage": "evaluate", "status": "pending"},
                                {"stage": "deposit", "status": "pending"})
        self.assertEqual((raised.exception.code, raised.exception.details["action"]), ("readiness_required", "entering deposit"))
        self.assertEqual([o["code"] for o in raised.exception.details["obligations"]], ["round_assessment_missing"])
        self.mutate(rounds.assess_round, self.assess_payload(admission, bundle))
        report = self.gate()
        self.assertEqual((self.gate_codes(report), report["assessed"]), (["round_decision_missing"], True))
        # Claims continuity holds after the assessment too: an assessed round whose bundle drops an opening claim cannot close.
        dropped = self.pin([{"id": "wider", "claim": "Claim wider holds."}], identifier="paper-r2-dropped")
        self.mutate(rounds.assess_round, dict(self.assess_payload(admission, dropped), id="round-2-assessment-dropped"))
        report = self.gate()
        self.assertEqual((self.gate_codes(report), report["assessed"]), (["round_claims_dropped"], True))
        self.assertEqual(report["obligations"][0]["claim_ids"], ["bound"])
        with self.assertRaises(ResearchError) as raised:
            self.mutate(rounds.record_round, self.decision_payload(dropped, closes=2, decision="stop"))
        self.assertEqual((raised.exception.code, raised.exception.details["claim_ids"]), ("round_claims_dropped", ["bound"]))
        bundle = self.pin(self.claims("wider"), identifier="paper-r2-kept")
        self.mutate(rounds.assess_round, dict(self.assess_payload(admission, bundle), id="round-2-assessment-kept"))
        self.assertEqual(self.gate_codes(self.gate()), ["round_decision_missing"])
        (self.root / "draft/abstract.txt").write_text("The exact finite bound was enumerated and extended.")
        self.pin(self.claims("wider"), identifier="paper-r2-revised")
        report = self.gate()
        self.assertEqual((self.gate_codes(report), report["active"], report["round"]), (["round_assessment_missing"], False, 2))

    def test_the_gate_walks_from_bundle_to_decision_to_review_to_admission(self):
        self.assertIn("publication_bundle_missing", self.gate_codes(self.gate()))
        bundle = self.pin()
        self.assertEqual(self.gate_codes(self.gate()), ["round_decision_missing"])
        decision = self.mutate(rounds.record_round, self.decision_payload(bundle))["result"]
        self.assertEqual(self.gate_codes(self.gate()), ["round_review_missing"])
        self.mutate(rounds.record_round_review, self.review_payload(decision, verdict="not_approved"))
        self.assertEqual(self.gate_codes(self.gate()), ["round_review_pending"])
        review = self.mutate(rounds.record_round_review, self.review_payload(decision, assessor="second"))["result"]
        report = self.gate()
        self.assertEqual((self.gate_codes(report), report["decision"]), (["round_admission_missing"], "continue"))
        self.assertEqual((report["decision_id"], report["next"]), (decision["id"], decision["payload"]["next"]))
        self.assertFalse(report["ready"])
        self.mutate(rounds.admit_round, {"id": "round-2", "round_id": decision["id"], "review_id": review["id"], "reason": "Open."})
        report = self.gate()
        self.assertTrue(report["active"])
        self.assertEqual(report["round"], 2)
        # The admitted decision opened the round the gate now closes: it is not the decision the gate reports.
        self.assertEqual((report["decision"], report["decision_id"], report["next"], report["assessed"]), (None, None, None, False))
        self.assertIn("round_assessment_missing", self.gate_codes(report))
        self.assertIn("round_cycle_missing", self.gate_codes(report))
        self.assertIn("round_exemplar_missing", self.gate_codes(report))
        self.assertEqual(sorted(o["purpose"] for o in report["obligations"] if o["code"] == "round_search_missing"),
                         ["changes", "downstream", "exemplars", "next_step"])
        self.assertEqual(report["progress"]["cycles"], [])

    def test_transitions_follow_the_round_gate(self):
        from research_harness.gates import validate_transition
        evaluate, literature = {"stage": "evaluate", "status": "pending"}, {"stage": "literature", "status": "pending"}
        deposit = {"stage": "deposit", "status": "pending"}

        def transition(target):
            records = self.store.snapshot()["records"]
            return validate_transition(records, Evaluation(records, self.artifacts), evaluate, target)
        self.assert_error("readiness_required", lambda: transition(literature))
        bundle = self.pin()
        # The publication gate passes on the pinned bundle; the round rule refuses deposit without a decision.
        with self.assertRaises(ResearchError) as raised:
            transition(deposit)
        self.assertEqual(raised.exception.details["action"], "entering deposit")
        self.assertEqual([o["code"] for o in raised.exception.details["obligations"]], ["round_decision_missing"])
        decision, review, admission = self.open_round(bundle)
        transition(literature)
        # Inside the round the readiness behind the publication gate is stale, so the publication gate refuses deposit first.
        with self.assertRaises(ResearchError) as raised:
            transition(deposit)
        self.assertEqual(raised.exception.details["action"], "evaluate completion")

    def test_two_unsuccessful_rounds_exhaust_a_direction(self):
        decision, review, admission = self.open_round()
        self.run_round_work("r2", new_cycle=False)
        bundle = self.pin(identifier="paper-r2")
        self.mutate(rounds.assess_round, self.assess_payload(admission, bundle, observed=False))
        decision, review, admission = self.open_round(bundle, closes=2, statement="Extend the finite bound to every integer in [0, 7].")
        self.run_round_work("r3", new_cycle=False)
        bundle = self.pin(identifier="paper-r3")
        self.mutate(rounds.assess_round, self.assess_payload(admission, bundle, observed=False))
        same = self.decision_payload(bundle, closes=3, statement="Extend the finite bound to every integer in [0, 9].")
        self.assert_error("round_direction_exhausted", lambda: self.mutate(rounds.record_round, same))
        other = self.decision_payload(bundle, closes=3, direction="horizontal", statement="Apply the bound to a neighbouring category.")
        other["candidates"][0]["direction"] = "horizontal"
        self.mutate(rounds.record_round, other)
        reopened = self.decision_payload(bundle, closes=3, statement="Extend the finite bound to every integer in [0, 9].",
                                         reopening={"round_id": "round-2", "reason": "A new measurement changed the picture.",
                                                    "evidence": [{"kind": "review", "review_id": "paper-r3-gate-1"}]})
        recorded = self.mutate(rounds.record_round, reopened)["result"]
        self.assertEqual(recorded["payload"]["next"]["reopening"]["round_id"], "round-2")
