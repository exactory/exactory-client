"""Focused selections of the original test_research_rounds tests."""
from __future__ import annotations

import test_research_rounds as fixtures
from test_research_rounds import (
    FIELDS,
    atom,
    client,
    cohort_report,
    collect_cohort,
    entry,
    resources,
    rounds,
    xml_response,
)


class RoundAdmissionTests(fixtures.RoundAdmissionTests):
    def test_a_field_change_adds_a_category_the_cohort_lacks(self):
        bundle = self.pin()
        collections = self.store.snapshot()["records"]["collection"].values()
        cohort_category = next(iter(collections))["definition"]["primaryCategory"]
        decision, review = self.approve(self.field_change_payload(bundle, "arxiv", cohort_category))
        payload = {"id": "round-2", "round_id": decision["id"], "review_id": review["id"], "reason": "Same category."}
        self.assert_error("round_field_change_refused", lambda: self.mutate(rounds.admit_round, payload))

    def test_a_field_change_collects_only_the_category_difference(self):
        """Validation case R25: members the study already read keep their readings; only new members owe one."""
        self.open_round(payload=self.field_change_payload(self.pin(), "arxiv", "math.CO"))
        http, _, _ = client([xml_response(atom([entry("2601.%05dv1" % n, category="math.CO",
            abstract="Source %d studies bounded sequences and reports a finite example." % n) for n in (1, 9)], total=2))])
        added = collect_cohort(self.store, {"corpus": "arxiv", "primaryCategory": "math.CO", "windowStart": "2026-01-01",
                                            "windowEnd": "2026-01-31"}, http=http,
                               expected_revision=self.store.revision, request_id="cohort-difference")["collection_id"]
        records = self.store.snapshot()["records"]
        report = cohort_report(records, self.artifacts, sorted(records["collection"]))
        difference = {item["version_id"]: item["reading_id"] for item in report["inventory"] if item["collection_id"] == added}
        earlier = next(item for item in report["inventory"]
                       if item["collection_id"] != added and item["version_id"] == "arxiv:2601.00001v1")
        self.assertIsNotNone(earlier["reading_id"])
        self.assertEqual(sorted(difference), ["arxiv:2601.00001v1", "arxiv:2601.00009v1"])
        self.assertEqual(difference["arxiv:2601.00001v1"], earlier["reading_id"])
        self.assertIsNone(difference["arxiv:2601.00009v1"])
        self.assertEqual([(o["code"], o["version_id"]) for o in report["obligations"]],
                         [("cohort_abstract_reading_missing", "arxiv:2601.00009v1")])

    def test_a_field_change_stays_in_the_corpus_and_needs_literature_room(self):
        bundle = self.pin()
        decision, review = self.approve(self.field_change_payload(bundle, "pubmed", "q-bio.QM"))
        payload = {"id": "round-2", "round_id": decision["id"], "review_id": review["id"], "reason": "Move fields."}
        self.assert_error("round_field_change_refused", lambda: self.mutate(rounds.admit_round, payload))
        bare = self.field_change_payload(bundle, "arxiv", "math.CO")
        bare["next"]["resource_limits"] = {"experiment": {"wall_seconds": 10}}
        self.assert_error("round_field_change_refused", lambda: self.mutate(rounds.record_round, bare))

    def test_a_field_change_to_a_new_category_is_admitted(self):
        decision, review = self.approve(self.field_change_payload(self.pin(), "arxiv", "math.CO"))
        payload = {"id": "round-2", "round_id": decision["id"], "review_id": review["id"], "reason": "Add the category."}
        admission = self.mutate(rounds.admit_round, payload)["result"]
        self.assertEqual(admission["goal"]["field_change"], {"corpus": "arxiv", "primaryCategory": "math.CO"})

    def test_a_stop_decision_opens_no_round(self):
        stop, review = self.approve(self.decision_payload(self.pin(), decision="stop"))
        payload = {"id": "round-2", "round_id": stop["id"], "review_id": review["id"], "reason": "A stop opens nothing."}
        self.assert_error("invalid_round", lambda: self.mutate(rounds.admit_round, payload))

    def test_admission_needs_a_review_of_this_decision(self):
        bundle = self.pin()
        first, approving = self.approve(self.decision_payload(bundle))
        other = self.mutate(rounds.record_round, self.decision_payload(bundle, statement="Extend the finite bound to every integer in [0, 7]."))["result"]
        absent = {"id": "round-2", "round_id": "absent", "review_id": approving["id"], "reason": "No such decision."}
        self.assert_error("unknown_round_decision", lambda: self.mutate(rounds.admit_round, absent))
        self.assert_error("invalid_round", lambda: self.mutate(rounds.admit_round, dict(absent, round_id=[first["id"]])))
        self.assert_error("invalid_round", lambda: self.mutate(rounds.admit_round, dict(absent, round_id=first["id"], review_id=[approving["id"]])))
        borrowed = dict(absent, round_id=other["id"], reason="Borrowed approval.")
        self.assert_error("round_review_required", lambda: self.mutate(rounds.admit_round, borrowed))
        admitted = self.mutate(rounds.admit_round, dict(absent, round_id=first["id"], reason="The approved decision."))["result"]
        self.assertEqual(admitted["decision_id"], first["id"])

    def test_admission_needs_an_approved_continue_decision_and_records_the_opening_state(self):
        bundle = self.pin()
        decision = self.mutate(rounds.record_round, self.decision_payload(bundle))["result"]
        early = {"id": "round-2", "round_id": decision["id"], "review_id": "absent", "reason": "Too early."}
        self.assert_error("unknown_round_review", lambda: self.mutate(rounds.admit_round, early))
        review = self.mutate(rounds.record_round_review, self.review_payload(decision, verdict="not_approved"))["result"]
        pending = dict(early, review_id=review["id"])
        self.assert_error("round_review_required", lambda: self.mutate(rounds.admit_round, pending))
        approved = self.mutate(rounds.record_round_review, self.review_payload(decision, assessor="second-assessor"))["result"]
        before = self.store.snapshot()["records"]
        admission = self.mutate(rounds.admit_round, dict(early, review_id=approved["id"]))["result"]
        self.assertEqual((admission["number"], admission["objective"]), (2, self.objective))
        opening = admission["opening"]
        self.assertEqual((opening["bundle_id"], opening["claim_ids"], opening["cycle_ids"]), (bundle["id"], ["bound"], ["cycle-1"]))
        self.assertEqual(set(opening["search_selection"]), set(rounds.OPENING_PURPOSES))
        self.assertEqual(opening["search_selection"]["downstream"], None)
        self.assertEqual(opening["search_selection"]["direct"], "direct")
        self.assertEqual(opening["requirement_ids"], sorted(before.get("fulltext_requirement", {})))
        self.assertEqual(opening["fulltext_reading_count"], sum(1 for r in before["reading"].values() if r["depth"] == "fulltext"))
        self.assertEqual(opening["accounts"], resources.account_report(before, "research"))
        self.assertEqual(opening["accounts"]["literature"]["network_requests"]["charged"], 7)
        records = self.store.snapshot()["records"]
        self.assertEqual(rounds.current_number(records), 2)
        self.assertEqual(rounds.active_round(records)["id"], "round-2")
        again = {"id": "round-2b", "round_id": decision["id"], "review_id": approved["id"], "reason": "Twice."}
        self.assert_error("round_active", lambda: self.mutate(rounds.admit_round, again))

    def test_admission_needs_development_budget_room(self):
        from research_harness.resources import set_budget
        limits = {unit: None for unit in ("network_requests", "source_bytes", "readings", "screenings",
                                          "model_input_tokens", "model_output_tokens", "wall_seconds", "rounds")}
        self.mutate(set_budget, {"profile": "research", "purpose": "development", "limits": dict(limits, rounds=1),
                                 "reason": "One round."})
        decision, review = self.approve(self.decision_payload(self.pin()))
        self.mutate(set_budget, {"profile": "research", "purpose": "development", "limits": dict(limits, rounds=0),
                                 "reason": "No round after all."})
        payload = {"id": "round-2", "round_id": decision["id"], "review_id": review["id"], "reason": "Open."}
        self.assert_error("resource_budget_exhausted", lambda: self.mutate(rounds.admit_round, payload))

    def test_admission_needs_the_decision_bundle_to_be_current(self):
        decision, review = self.approve(self.decision_payload(self.pin()))
        (self.root / "draft/abstract.txt").write_text("Rewritten after the approval.")
        self.pin()
        payload = {"id": "round-2", "round_id": decision["id"], "review_id": review["id"], "reason": "Stale."}
        self.assert_error("round_review_stale", lambda: self.mutate(rounds.admit_round, payload))

    def test_admission_records_the_revision_and_limits_and_closes_only_the_current_round(self):
        decision, review, admission = self.open_round()
        self.assertEqual(admission["admitted_revision"], self.store.revision)
        self.assertEqual(admission["resource_limits"], decision["payload"]["next"]["resource_limits"])
        self.write_round_assessment(admission["id"], True, decision["bundle_digest"])
        payload = {"id": "round-2b", "round_id": decision["id"], "review_id": review["id"], "reason": "Round 1 is closed."}
        self.assert_error("round_number_mismatch", lambda: self.mutate(rounds.admit_round, payload))

    def test_admission_widens_the_objective_and_charges_the_development_budget(self):
        from research_harness.resources import set_budget
        limits = {unit: None for unit in ("network_requests", "source_bytes", "readings", "screenings",
                                          "model_input_tokens", "model_output_tokens", "wall_seconds", "rounds")}
        self.mutate(set_budget, {"profile": "research", "purpose": "development", "limits": dict(limits, rounds=1),
                                 "reason": "One development round at most."})
        wider = {"kind": "objective", "id": "wider-square-bound",
                 "statement": "For every integer n in [0, 5], n squared is at most 25, with equality at n = 5."}
        lineage = {"previous_id": self.objective["id"], "containment": "The range [0, 3] is contained in [0, 5]."}
        decision, review, admission = self.open_round(objective=wider, lineage=lineage)
        records = self.store.snapshot()["records"]
        self.assertEqual(records["configuration"]["research"]["target"], wider)
        self.assertEqual(records["objective_lineage"][wider["id"]]["round_id"], admission["id"])
        self.assertEqual(records["resource_account"]["research:development"]["charged"]["rounds"], 1)
        self.assertEqual(records["research_objective"][self.objective["id"]], self.objective)

    def test_an_exhausted_development_budget_refuses_the_decision(self):
        from research_harness.resources import set_budget
        limits = {unit: None for unit in ("network_requests", "source_bytes", "readings", "screenings",
                                          "model_input_tokens", "model_output_tokens", "wall_seconds", "rounds")}
        self.mutate(set_budget, {"profile": "research", "purpose": "development", "limits": dict(limits, rounds=0),
                                 "reason": "No development round."})
        bundle = self.pin()
        self.assert_error("resource_budget_exhausted", lambda: self.mutate(rounds.record_round, self.decision_payload(bundle)))


class RoundLiteratureTests(fixtures.RoundLiteratureTests):
    def test_a_development_purpose_is_a_search_purpose(self):
        from research_harness.synthesis import synthesis_report
        before = synthesis_report(self.store, "research")["literature_digest"]
        self.record_purpose("downstream", "downstream-early")
        self.assertEqual(self.store.snapshot()["records"]["search_selection"]["research:downstream"], {"search_id": "downstream-early"})
        # Before any round, a consequence search is history, not a judgment the sections rest on.
        self.assertEqual(synthesis_report(self.store, "research")["literature_digest"], before)

    def test_a_fresh_consequence_search_is_judged_like_the_five_purposes(self):
        self.open_round()
        self.record_purpose("downstream", "downstream-round-2")
        self.exemplar_requirement("round-2")
        stale = sorted(o["purpose"] for o in self.store_obligations() if o["code"] == "search_evidence_stale")
        self.assertEqual(stale, ["adjacent", "direct", "downstream", "originals", "recent", "theory"])
        self.record_purpose("downstream", "downstream-round-2b")
        self.assertNotIn("downstream", [o["purpose"] for o in self.store_obligations() if o["code"] == "search_evidence_stale"])

    def test_a_round_adds_at_most_forty_loop_readings(self):
        from research_harness import lineage
        from research_harness.principles import change_policy
        from research_harness.reading import record_reading_batch
        self.open_round()
        self.mutate(change_policy, {"previous": "exhaustive-v1", "policy": "lineage-v1", "reason": "Adopt the lineage policy."})
        versions = [self.metadata(n) for n in range(200, 200 + lineage.ROUND_LOOP_LIMIT + 6)]
        loop, plain = versions[:lineage.ROUND_LOOP_LIMIT + 1], versions[lineage.ROUND_LOOP_LIMIT + 1:]

        def make_item(version, in_loop):
            item = {"version_id": version, "note": "Read the complete abstract.",
                    "notes": {f: {"text": "The abstract discusses " + f + ".", "status": "present"} for f in FIELDS}}
            if in_loop:
                item["loop"] = {"purposes": ["recent"], "disposition": "out_of_scope", "source": "search"}
            return item

        def record_batch(name, loop_versions, plain_versions=()):
            return self.mutate(record_reading_batch, {"id": name, "depth": "abstract", "items":
                [make_item(v, True) for v in loop_versions] + [make_item(v, False) for v in plain_versions]})

        # The five plain readings in this batch are readings, not loop entries, so the round has one left.
        record_batch("round-loop-1", loop[:lineage.ROUND_LOOP_LIMIT - 1], plain)
        record_batch("round-loop-2", loop[lineage.ROUND_LOOP_LIMIT - 1:lineage.ROUND_LOOP_LIMIT])
        self.assert_error("round_loop_limit_reached", lambda: record_batch("round-loop-3", loop[-1:]))

    def test_an_active_round_requires_fresh_consequence_searches_and_an_exemplar(self):
        self.record_purpose("downstream", "downstream-early")
        self.assertNotIn("round_search_missing", self.codes())
        self.assertNotIn("round_exemplar_missing", self.codes())
        # The readiness review binds the search sources, so the early search is reviewed again before the pin.
        self.mutate(self.development().record_readiness_review, self.review(self.execution_payload, identifier="review-early"))
        self.open_round()
        missing = [o for o in self.store_obligations("research") if o["code"] == "round_search_missing"]
        self.assertEqual(sorted(o["purpose"] for o in missing), ["changes", "downstream", "exemplars", "next_step"])
        self.assertIn("round_exemplar_missing", self.codes())
        # The round's obligations belong to the research profile; the verification profile has no rounds.
        self.assertFalse({"round_search_missing", "round_exemplar_missing"} & self.codes("verification"))
        for purpose in ("downstream", "next_step", "exemplars"):
            self.record_purpose(purpose, purpose + "-round-2")
        missing = [o for o in self.store_obligations("research") if o["code"] == "round_search_missing"]
        self.assertEqual([o["purpose"] for o in missing], ["changes"])
        self.record_purpose("changes", "changes-round-2")
        self.assertNotIn("round_search_missing", self.codes())
        self.exemplar_requirement("round-2")
        self.assertNotIn("round_exemplar_missing", self.codes())

    def test_an_exemplar_the_round_opened_with_does_not_count(self):
        self.exemplar_requirement("early")
        self.foundation_searches(identifier_suffix="-early")
        self.refresh_synthesis("early")
        self.recandidate("early")
        bundle = self.pin()
        carried = [{"assessment_id": "assessment-early", "kind": "alternative", "question": "Does the bound extend beyond n = 3?",
                    "disposition": "deferred", "reason": "The wider range comes first."}]
        _, _, admission = self.open_round(bundle, carried=carried)
        self.assertEqual(admission["opening"]["requirement_ids"], ["exemplar-early"])
        self.assertIn("round_exemplar_missing", self.codes())
        self.exemplar_requirement("round-2")
        self.assertNotIn("round_exemplar_missing", self.codes())

    def test_development_searches_enter_the_judgments_that_synthesis_depends_on(self):
        from research_harness.synthesis import synthesis_report
        decision, _, admission = self.open_round()
        before = synthesis_report(self.store, "research")["literature_digest"]
        self.record_purpose("downstream", "downstream-round-2")
        inside = synthesis_report(self.store, "research")["literature_digest"]
        self.assertNotEqual(inside, before)
        # The round's judgments stay when the round is assessed, so what bound them inside the round stays current.
        self.write_round_assessment(admission["id"], True, decision["bundle_digest"])
        self.assertEqual(synthesis_report(self.store, "research")["literature_digest"], inside)
        # A judgment that stays is still checked after the assessment: a new full-text requirement stales it too.
        self.exemplar_requirement("late")
        self.assertIn("downstream", [o["purpose"] for o in self.store_obligations() if o["code"] == "search_evidence_stale"])
