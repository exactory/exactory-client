"""Candidates are immutable, sourced questions with provisional potential grades."""

import copy

from research_harness.evidence import digest
from test_research_problem_claims import ProblemCase


def build_candidate(identifier="candidate-1", **changes):
    return dict({"id": identifier, "previous": None,
        "statement": r"For every $n$, does $B(n)\leq n^2$ hold?",
        "source": {"kind": "literature", "reference": "The bound is stated as open in the cited survey.", "evidence": []},
        "observation": "The survey checks the bound only for small n and states the general case as open.",
        "neighbours": [r"Does $B(n)\leq 2n^2$ hold for every $n$?"],
        "potential": {"significance": {"B1": 2, "B2": 1}, "priority": 2, "readiness": "pass"},
        "notes": "", "disposition": {"status": "open", "reason": "Compare it with the other candidates of the slate.",
                                      "evidence_needed": None}}, **changes)


def prospective_candidate(case, payload):
    """Add current write fields without changing builders used by stored records."""
    payload = copy.deepcopy(payload)
    if 'nearest' in payload and 'open_item' in payload:
        return payload
    records = case.store.snapshot()['records']
    full = next((row for row in records.get('reading', {}).values() if row.get('depth') == 'fulltext'), None)
    if full is None:
        note = case.record_full_reading(note_id='candidate-comparison')
        full = case.store.snapshot()['records']['reading'][note['reading_id']]
    evidence = [dict(kind='record', record_kind='reading', id=full['id'], digest=digest(full))]
    payload.setdefault('nearest', [dict(statement='The survey asks about the neighbouring bound.',
        difference='The candidate changes the exact bound and retains its stated domain.', evidence=evidence)])
    payload.setdefault('open_item', dict(item='The source leaves the candidate bound unexplained.', evidence=evidence,
        tie=dict(relation='The candidate is expected to explain the missing bound.', standing='expected', evidence=evidence)))
    return payload


def build_slate(identifier="slate-1", **changes):
    return dict({"id": identifier, "selected": ["candidate-1"], "deferred": [], "rejected": [],
        "bar_review_ids": ["review-bar-first", "review-bar-second"], "review_ids": [],
        "comparison": "The candidate removes the obstacle that the read survey names; no compared neighbour does.",
        "reason": "The candidate meets both bars at potential level 2."}, **changes)


class ProblemCandidateTests(ProblemCase):
    def setUp(self):
        super().setUp()
        self.initialize_problem()
        self.record_full_reading(note_id="candidate-comparison", number=60000)

    def load_candidates_module(self):
        from research_harness import problem_candidates
        return problem_candidates

    def record_candidate(self, payload):
        payload.update(prospective_candidate(self, payload))
        return self.mutate(self.load_candidates_module().record_candidate, payload)["result"]

    def record_forming_reference(self):
        from research_harness.problem_forming import record_forming
        from test_research_problem_forming import build_forming
        call = self.mutate(record_forming, build_forming())["result"]
        return {"kind": "record", "record_kind": "forming_call", "id": call["id"], "digest": digest(call)}

    def test_records_a_candidate_with_source_and_potential(self):
        reading = self.record_full_reading()
        saved_reading = self.store.snapshot()["records"]["reading"][reading["reading_id"]]
        payload = build_candidate(source={"kind": "literature", "reference": "Open question 3 of the read survey.",
            "evidence": [{"kind": "record", "record_kind": "reading", "id": reading["reading_id"], "digest": digest(saved_reading)}]},
            notes="The survey's construction gives the lower bound.",
            disposition={"status": "deferred", "reason": "The active line is not yet documented.",
                         "evidence_needed": "Recent results that cite the open question."})
        revision = self.store.revision
        saved = self.record_candidate(payload)
        records = self.store.snapshot()["records"]
        self.assertEqual(saved, dict(payload, recorded_revision=revision + 1))
        self.assertEqual(records["problem_candidate"]["candidate-1"], saved)
        self.assertEqual(self.load_candidates_module().find_current_candidates(records), {"candidate-1": saved})
        forming = self.record_forming_reference()
        for kind in self.load_candidates_module().SOURCE_KINDS:
            evidence = [forming] if kind == "phenomenon" else []
            candidate = build_candidate("candidate-" + kind, source={"kind": kind, "reference": "The recorded origin.", "evidence": evidence})
            with self.subTest(kind=kind):
                if kind in ("phenomenon", "thought_experiment"):
                    self.assert_retired_kind_refused(kind, lambda: self.record_candidate(candidate))
                else:
                    self.record_candidate(candidate)
        self.assertEqual(sorted(self.store.snapshot()["records"]["problem_candidate"]),
                         ["candidate-1"] + ["candidate-" + kind for kind in ("computation", "literature", "own_record", "section", "user")])
        self.assert_error("record_conflict", lambda: self.record_candidate(dict(payload, observation="A changed observation.")))

    def test_a_record_without_a_retired_kind_refuses_candidates_of_either_kind(self):
        forming = self.record_forming_reference()
        self.record_candidate(build_candidate(source={"kind": "own_record", "reference": "The recorded forming call.",
                                                      "evidence": [forming]}))
        for kind in ("phenomenon", "thought_experiment"):
            with self.subTest(kind=kind):
                candidate = build_candidate("retired", source={"kind": kind, "reference": "The recorded forming call.",
                                                               "evidence": [forming]})
                self.assert_retired_kind_refused(kind, lambda: self.record_candidate(candidate))
        self.assertEqual(list(self.store.snapshot()["records"]["problem_candidate"]), ["candidate-1"])

    def assert_ground_admits_candidates_of_its_own_kind(self, ground):
        forming = self.record_forming_reference()
        self.hold_retired_kind(ground, "phenomenon", forming)
        for kind, other in (("phenomenon", "thought_experiment"), ("thought_experiment", None)):
            payload = build_candidate("candidate-" + kind, source={"kind": kind, "reference": "The recorded forming call.",
                                                                   "evidence": [forming]})
            revision = self.store.revision
            saved = self.record_candidate(payload)
            self.assertEqual(saved, dict(payload, recorded_revision=revision + 1))
            self.assertEqual(self.store.snapshot()["records"]["problem_candidate"][payload["id"]], saved)
            if other is not None:
                refused = build_candidate("refused", source={"kind": other, "reference": "The recorded forming call.",
                                                             "evidence": [forming]})
                self.assert_retired_kind_refused(other, lambda: self.record_candidate(refused))
                self.hold_retired_kind(ground, other, forming)

    def test_a_restored_start_admits_candidates_of_its_own_kind_only(self):
        self.assert_ground_admits_candidates_of_its_own_kind("start")

    def test_a_stored_candidate_admits_candidates_of_its_own_kind_only(self):
        self.assert_ground_admits_candidates_of_its_own_kind("candidate")

    def test_a_stored_forming_call_admits_candidates_of_its_own_kind_only(self):
        self.assert_ground_admits_candidates_of_its_own_kind("forming_call")

    def test_a_new_version_of_a_candidate_of_a_retired_kind_is_recorded(self):
        forming = self.record_forming_reference()
        self.hold_retired_kind("candidate", "thought_experiment", forming)
        payload = build_candidate("revised", previous="earlier-thought_experiment", statement="Does the bound hold for odd $n$?",
                                  source={"kind": "thought_experiment", "reference": "The earlier candidate.", "evidence": []})
        saved = self.record_candidate(payload)
        records = self.store.snapshot()["records"]
        self.assertEqual(records["problem_candidate"]["revised"], saved)
        self.assertEqual(list(self.load_candidates_module().find_current_candidates(records)), ["revised"])

    def test_a_phenomenon_record_still_requires_a_cited_forming_call(self):
        self.restore_start("phenomenon")
        self.assert_error("problem_candidate_forming_missing", lambda: self.record_candidate(build_candidate(
            source={"kind": "phenomenon", "reference": "Several constructions.", "evidence": []})))
        self.assertNotIn("problem_candidate", self.store.snapshot()["records"])

    def test_records_a_phenomenon_candidate_with_evidence_and_projects_its_source(self):
        self.restore_start("phenomenon")
        reading = self.record_full_reading()
        saved_reading = self.store.snapshot()["records"]["reading"][reading["reading_id"]]
        forming = self.record_forming_reference()
        payload = build_candidate(source={"kind": "phenomenon",
            "reference": "The same bound appears in the read constructions; comparison produced this candidate.",
            "evidence": [{"kind": "record", "record_kind": "reading", "id": reading["reading_id"],
                          "digest": digest(saved_reading)}, forming]})
        revision = self.store.revision
        saved = self.record_candidate(payload)
        records = self.store.snapshot()["records"]
        self.assertEqual(saved, dict(payload, recorded_revision=revision + 1))
        self.assertEqual(records["problem_candidate"]["candidate-1"], saved)
        self.assertEqual(self.load_candidates_module().describe_candidates(records)[0]["source"],
                         {"kind": "phenomenon", "reference": payload["source"]["reference"]})

    def test_records_a_thought_experiment_candidate_with_reading(self):
        self.restore_start("thought_experiment")
        reading = self.record_full_reading()
        saved_reading = self.store.snapshot()["records"]["reading"][reading["reading_id"]]
        payload = build_candidate(source={"kind": "thought_experiment",
            "reference": "The packing seed, quadratic-bound reading: the expectation remains unresolved after the recorded reading.",
            "evidence": [{"kind": "record", "record_kind": "reading", "id": reading["reading_id"], "digest": digest(saved_reading)}]})
        revision = self.store.revision
        saved = self.record_candidate(payload)
        records = self.store.snapshot()["records"]
        self.assertEqual(saved, dict(payload, recorded_revision=revision + 1))
        self.assertEqual(records["problem_candidate"]["candidate-1"], saved)
        self.assertEqual(self.load_candidates_module().find_current_candidates(records), {"candidate-1": saved})

    def test_refuses_unknown_source_kind_and_bad_potential(self):
        cases = (("invalid_input", build_candidate(source={"kind": "rumour", "reference": "Heard elsewhere.", "evidence": []})),
                 ("invalid_input", build_candidate(source={"kind": "literature", "reference": "", "evidence": []})),
                 ("invalid_input", build_candidate(disposition={"status": "maybe", "reason": "Unclear.", "evidence_needed": None})),
                 ("invalid_rubric_grades", build_candidate(potential={"significance": {"B1": 4, "B2": 0}, "priority": 2})),
                 ("invalid_rubric_grades", build_candidate(potential={"significance": {"B1": 2, "B2": 0}})),
                 ("invalid_rubric_grades", build_candidate(potential={"significance": {"B1": 2, "B2": 0}, "priority": 2,
                                                                      "readiness": "yes"})))
        for index, (code, payload) in enumerate(cases):
            with self.subTest(case=index, code=code):
                self.assert_error(code, lambda: self.record_candidate(payload))
        self.assertNotIn("problem_candidate", self.store.snapshot()["records"])

    def test_previous_must_exist_and_supersedes(self):
        self.assert_error("problem_candidate_missing", lambda: self.record_candidate(build_candidate(previous="absent")))
        for previous in ([], {}):
            with self.subTest(previous=previous):
                self.assert_error("invalid_input", lambda: self.record_candidate(build_candidate(previous=previous)))
        first = self.record_candidate(build_candidate())
        other = self.record_candidate(build_candidate("candidate-2", statement="Does the bound hold for odd $n$?"))
        revised = self.record_candidate(build_candidate("candidate-1b", previous="candidate-1",
                                                        statement=r"For every $n \geq 3$, does $B(n)\leq n^2$ hold?"))
        records = self.store.snapshot()["records"]
        self.assertEqual(records["problem_candidate"]["candidate-1"], first)
        self.assertEqual(self.load_candidates_module().find_current_candidates(records),
                         {"candidate-2": other, "candidate-1b": revised})

    def test_candidate_evidence_references_are_validated(self):
        reading = self.record_full_reading()
        saved_reading = self.store.snapshot()["records"]["reading"][reading["reading_id"]]
        reference = {"kind": "record", "record_kind": "reading", "id": reading["reading_id"], "digest": "0" * 64}
        stale = build_candidate(source={"kind": "own_record", "reference": "The cash-out of the stalled attack.", "evidence": [reference]})
        self.assert_error("strategy_evidence_stale", lambda: self.record_candidate(stale))
        current = copy.deepcopy(stale)
        current["source"]["evidence"][0]["digest"] = digest(saved_reading)
        self.assertEqual(self.record_candidate(current)["source"], current["source"])
