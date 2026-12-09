"""G1, G4, K7 and K8 for the chain kinds of 0.92.0: a v7 final in pages, the math protocol v2, the session rules v4
and the parts protocol v3. Every plan is executed with the real command; only the transport and the clock are stubs."""
from __future__ import annotations

import unittest
from unittest.mock import patch

from ci import continuity_guard as guard
from ci.evidence_tests import require_evidence_tests
import continuity_forms_fixtures as forms
import continuity_stage3_fixtures as stage3
from research_harness import review_failure_class as failures, review_route_capacity as capacity, stop_classes
from research_harness.review_continuation import _describe_chain
from test_series_code_reach import record_reachable_errors


class FormSizeRowTests(unittest.TestCase):
    """K8: each turn of each new kind, protocol and form, and each size outcome, ends at a replacement on the same
    route and reviewer that passes the preflight, or at the decision stop with every answer executed to its end."""
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def execute_size_rows(self, family):
        """Each turn of the family is built once and each of its six rows works on a copy of its store; the number
        of turns and rows, each a real command on a store, is what needs the time of these tests (parts v3 the most,
        because each command of its series reads two large bodies)."""
        turns = [turn for name, turn in guard.list_form_turns(capacity.list_capacity_recovery_rows())
                 if name == family and (name, turn) not in guard.FORM_SIZE_GAPS]
        executed = []
        for form in forms.iterate_turns(self, family, turns):
            turn = form.turn
            for outcome, detail in guard.SIZE_OUTCOMES:
                if family == 'math-v2' and turn == 'final' and outcome == 'input_over_limit':
                    continue
                with self.subTest(turn=turn, outcome=outcome, detail=detail), forms.fork_store(form):
                    executed.append(forms.build_size_row(self, form, outcome, detail))
        if family == 'math-v2':
            form = forms.build_attested_math_final(self)
            for outcome, detail in guard.SIZE_OUTCOMES:
                if outcome == 'input_over_limit':
                    with self.subTest(turn='final', outcome=outcome, detail=detail), forms.fork_store(form):
                        executed.append(forms.build_size_row(self, form, outcome, detail))
        turns = [row for row in guard.list_form_turns(capacity.list_capacity_recovery_rows()) if row[0] == family]
        gaps = {key: reason for key, reason in guard.FORM_SIZE_GAPS.items() if key[0] == family}
        self.assertEqual(guard.validate_form_size_rows(executed, turns, gaps), [])
        return executed

    def test_k8_table_requires_a_complete_row_or_a_named_gap_for_each_turn(self):
        turns = [('family', 'first'), ('family', 'second')]

        def build_row(outcome, detail):
            call = dict(id='attempt', request_digest='digest', request='request', recorded_revision=1)
            boundary = dict(kind='assignment', id='following', prior_head='head', eligible=True, preflight=dict(fits=True),
                            record=dict(id='following', recorded_revision=2), subject={})
            return dict(family='family', turn='first', outcome=outcome, detail=detail, attempt_id='attempt',
                        request_digest='digest', call=call, accepted_commands=['review-assignment'],
                        assignment_id='head', subject={}, boundary=boundary)
        rows = [build_row(outcome, detail) for outcome, detail in guard.SIZE_OUTCOMES]
        gaps = {('family', 'second'): 'No builder reaches this turn.'}
        self.assertEqual(guard.validate_form_size_rows(rows, turns, gaps), [])
        self.assertTrue(guard.validate_form_size_rows(rows[:-1], turns, gaps))
        self.assertTrue(guard.validate_form_size_rows(rows, turns, {}))
        self.assertTrue(guard.validate_form_size_rows(rows, turns, {('family', 'second'): ''}))
        for extra in (('family', 'first'), ('family', 'third')):
            self.assertTrue(guard.validate_form_size_rows(rows, turns, {**gaps, extra: 'A gap beside the rows.'}))
        rows[0]['boundary'].pop('preflight')
        self.assertTrue(guard.validate_form_size_rows(rows, turns, gaps))

    def test_k8_session_v4_request_final_and_pages(self):
        self.execute_size_rows('session-v4')

    def test_k8_parts_v3_read_and_pages(self):
        self.execute_size_rows('parts-v3')

    def test_k8_v7_page_and_closing(self):
        self.execute_size_rows('v7-pages')

    def test_k8_math_v2_reading_and_final(self):
        rows = self.execute_size_rows('math-v2')
        input_stops = [row for row in rows if row['turn'] == 'final' and row['outcome'] == 'input_over_limit']
        self.assertCountEqual([row['detail'] for row in input_stops], [None, 'compacted'])
        for row in input_stops:
            self.assertEqual(row['plan']['state'], 'stop')
            self.assertEqual(row['boundary']['protocol'], forms.reading.MATH_PROTOCOL_V2)

    def test_k8_math_final_exports_both_answers_after_a_new_search(self):
        from test_research_problem_openness_minimum import ProblemOpennessMinimumTests

        form = forms.build_attested_math_final(self)
        for detail in (None, 'compacted'):
            with self.subTest(detail=detail), forms.fork_store(form):
                stopped, _, _ = forms.drive_failures(
                    self, form, forms.fail_size_request('input_over_limit', detail), 'input_over_limit', limit=4)
                self.assertEqual((stopped['state'], stopped['code']), ('stop', 'review_input_too_large'))
                extra = ProblemOpennessMinimumTests.search(form.case, form.case.versions)
                current = form.plan()
                self.assertEqual((current['state'], current['code']), (stopped['state'], stopped['code']))
                journeys = forms.execute_stop_answers(self, form, current)
                self.assertEqual(len(journeys), 2)
                for journey, answer in zip(journeys, current['details']['decision']['then']):
                    [step] = answer['steps']
                    self.assertEqual(step['chooses'].count('openness'), 1)
                    self.assertNotIn('openness', step['payload'])
                    self.assertTrue(any(row.get('search_ids') == [extra['id']] for row in step['prerequisites']))
                    self.assertEqual(journey['accepted_commands'],
                                     ['search review-packet', 'review-assignment', 'review-assignment'])


# The turn of each family on which the rows of one plan run; the other turns of the family take the same plan with
# the same command (the exploration of the lane report), so they are folded into this row.
FINAL_TURNS = {'session-v4': 'final', 'parts-v3': 'closing', 'v7-pages': 'closing', 'math-v2': 'final'}
FIRST_TURNS = {'session-v4': 'request', 'parts-v3': 'read', 'v7-pages': 'page', 'math-v2': 'reading'}
CHAIN_KINDS = {'session-v4': 'session', 'parts-v3': 'parts_v2:problem_result', 'v7-pages': 'reading',
               'math-v2': 'reading'}


class FormOutcomeRowTests(unittest.TestCase):
    """G1 for the outcomes that are not size limits and for the conditions of D2 4.6 that a chain kind can change."""
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def execute_families(self, method):
        for family in guard.FORM_FAMILIES.values():
            with self.subTest(family=family):
                try:
                    with record_reachable_errors('plan_next'):
                        method(family)
                finally:
                    self.doCleanups()


# The turns whose floor ends in the decision stop of D2 (K7, point 3 of the brief of record): a page, a closing page and
# a condensing turn of each family that has them. The v7 page and the v7 condensing turn have their rows in 0.91.0 and
# in lane d2-page-replacement (FLOOR_EVIDENCE).
FLOOR_TURNS = {'session-v4': ('page', 'closing', 'combine'), 'parts-v3': ('page', 'closing'),
               'v7-pages': ('closing',), 'math-v2': ('page', 'closing', 'combine')}
FLOOR_EVIDENCE = (
    'test_openness_page_replacement.PageReplacementTests.test_floor_retries_once_then_executes_export_and_route_answers',
    'test_continuity_guard_stage3.Stage3MatrixTests.test_g1_k8_v7_positions_execute_each_size_outcome_to_next_assignment',
)


class FormRequiredStopTests(unittest.TestCase):
    """K7: each required stop of the entries that 0.92.0 completes has a registry row, its fixture sends no request
    to the transport, and the steps of every answer are executed to their end."""
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def execute_floors(self, family):
        """Each replacement is a smaller task on the same route until the floor, whose decision stop is executed
        with every answer. The walk of a turn down its levels is what needs the time of these tests."""
        executed = {}
        for form in forms.iterate_turns(self, family, FLOOR_TURNS[family]):
            with self.subTest(turn=form.turn), forms.fork_store(form), record_reachable_errors('plan_next'):
                replacements, stop, journeys = forms.walk_to_floor(self, form)
                self.assertIn(stop['code'], stop_classes.STOP_REGISTRY)
                self.assertEqual(stop_classes.classify_stop(stop['code']), 'decision')
                self.assertTrue(journeys)
                executed[form.turn] = journeys
        return executed


# The tests of the unit lanes that hold the positions of a split (finding 3 of the Astra review of the plan, part c:
# a failed page followed by its authenticated split pages passes the replacement check, a child page that splits
# again has its own position, and two over-limit attempts in one unchanged position fail) and the capacity split of
# a page that carries a refusal.
G4_EVIDENCE = (
    'test_verification_criterion.StoredSessionVerificationTests.test_real_page_split_and_nested_split_keep_new_positions',
    'test_verification_criterion.StoredSessionVerificationTests.test_real_parent_and_child_page_failures_both_count_in_the_bounds',
    'test_verification_criterion.StoredSessionVerificationTests.test_real_floor_one_extra_run_is_one_failure_and_second_fails_position',
    'test_verification_criterion.VerificationCriterionTests.test_two_over_limit_attempts_in_one_position_and_recorded_limit_answer_fail',
    'test_verification_criterion.StoredSessionVerificationTests.test_real_closing_split_gives_each_condensing_turn_a_position',
    'test_openness_page_replacement.PageReplacementTests.test_capacity_split_after_refusal_keeps_notice_and_starts_new_page_positions',
)


class FormCountingTests(unittest.TestCase):
    """G4 with the positions of a final in pages: the pages of a split are new positions, a capacity replacement
    spends none of the two replacements that carry a refusal, and the executable plans end (the floor rows)."""
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


# G8 for the math chain: the selection of the turns of a v1 chain (lane d1-math-carried) and the v2 chain that
# carries them to a recorded review.
MATH_CARRY_EVIDENCE = (
    'test_openness_reading_math_v2.MathV2CarriedTests.test_a25_stopped_v1_turns_are_carried_without_repeating_units_to_a_recorded_review',
    'test_openness_carried_math.MathStoppedChainTests.test_g8_three_readings_survive_ruling_24_2_final_stop_and_keep_record_digests',
)


class FormJourneyTests(unittest.TestCase):
    """Point 5 of the brief of record: the handoffs between the forms, as journeys to a recorded review."""


class FormFindingTests(unittest.TestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()

    def prepare(self, cls):
        return forms.prepare_unit_fixture(self, cls, 'runTest')


    def assert_recovered_call_boundaries(self, form, due):
        from itertools import cycle
        from research_harness import review_budget, review_state_evaluation
        from research_harness.errors import ResearchError

        with patch.object(failures, 'datetime', due):
            healthy = form.plan()
            self.assertEqual(healthy['state'], 'run')
            charged = review_budget.read_budget_usage(form.records())['charged_calls']
            forms.matrix.execute(form.case, 'review-budget', dict(max_calls=charged, reason='All calls charged.'))
            with self.subTest(boundary='budget'), patch.object(forms.protocol.transport, 'send_request') as send:
                revision = form.case.store.revision
                plans = [form.plan(), form.plan()]
                for blocked in plans:
                    with self.assertRaises(ResearchError) as refused:
                        forms.matrix.execute(form.case, 'review-run', healthy['payload'])
                    self.assertEqual(refused.exception.code, 'review_budget_exhausted')
                    self.assertEqual((blocked['state'], blocked['code']), ('stop', refused.exception.code))
                    self.assertEqual(blocked['details']['message'], refused.exception.message)
                    self.assertEqual(blocked['details']['decision']['then'][0]['steps'][0]['command'], 'review-budget')
                self.assertEqual(plans[0], plans[1])
                self.assertEqual(form.case.store.revision, revision)
                send.assert_not_called()
            with self.subTest(boundary='standalone recovery'):
                records = form.records()
                for outcome in (
                    failures.plan_recovered_runtime(records, form.case.artifacts, form.assignment()),
                    failures.plan_after_failure(records, form.case.artifacts, form.head),
                ):
                    self.assertEqual((outcome['state'], outcome['code']), ('stop', 'review_budget_exhausted'))
            forms.matrix.execute(form.case, 'review-budget', dict(max_calls=charged + 1, reason='One more call.'))
            recovered = form.plan()
            self.assertEqual((recovered['state'], recovered['payload']), ('run', healthy['payload']))
            pin = form.records()['review_route'][form.assignment()['route_id']]['runtime']
            with self.subTest(boundary='stale route'), patch.object(forms.protocol.transport, 'runtime',
                    return_value=dict(pin, version='changed')), patch.object(forms.protocol.transport, 'send_request') as send:
                stale = form.plan()
                with self.assertRaises(ResearchError) as refused:
                    forms.matrix.execute(form.case, 'review-run', recovered['payload'])
                self.assertEqual(refused.exception.code, 'review_route_runtime_stale')
                self.assertEqual(stale['code'], refused.exception.code)
                self.assertEqual(stale['details']['refusal'],
                                 dict(code=refused.exception.code, message=refused.exception.message))
                self.assertEqual(stale['details']['step']['command'], 'review-context')
                send.assert_not_called()
            fingerprint = cycle(('before', 'after'))
            with self.subTest(boundary='runtime drift'), patch.object(
                    review_state_evaluation, '_runtime_fingerprint', side_effect=fingerprint), patch.object(
                    forms.protocol.transport, 'send_request') as send:
                records = form.records()
                drifted = [failures.plan_recovered_runtime(records, form.case.artifacts, form.assignment()),
                           failures.plan_after_failure(records, form.case.artifacts, form.head), form.plan()]
                with self.assertRaises(ResearchError) as refused:
                    forms.matrix.execute(form.case, 'review-run', recovered['payload'])
                for outcome in drifted:
                    self.assertEqual((outcome['state'], outcome['code']), ('stop', refused.exception.code))
                    self.assertEqual(outcome['details']['step']['command'], 'review-series')
                send.assert_not_called()
            with patch.object(forms.protocol.transport, 'send_request', side_effect=forms.respond_with(form.answer())) as send:
                receipt = forms.matrix.execute(form.case, recovered['command'], recovered['payload'])
            self.assertEqual(receipt['status'], 'completed')
            send.assert_called_once()
            self.assertEqual(review_budget.read_budget_usage(form.records())['remaining_calls'], 0)


    def assert_closing_plan_keeps_derived_objects_in_memory(self, form):
        from research_harness.artifacts import ArtifactStore

        references = {}
        original_put = ArtifactStore.put

        def observe(store, data, media_type):
            reference = original_put(store, data, media_type)
            references[reference['sha256']] = reference
            return reference

        with patch.object(ArtifactStore, 'put', observe):
            forms.protocol.prepare_assignment_call(form.records(), form.case.artifacts, form.assignment(), dispatch=True)
        self.assertTrue(references, 'The dispatch preparation materializes a combined object.')

        def artifact_files():
            return sorted(str(path.relative_to(form.case.root)) for path in
                          (form.case.root / 'research/sources').rglob('*') if path.is_file())

        for present in (True, False):
            with self.subTest(present=present):
                if not present:
                    for reference in references.values():
                        path = form.case.root / reference['path']
                        path.rename(form.case.root / ('derived-' + reference['sha256']))
                before = artifact_files()
                revision = form.case.store.revision
                with patch.object(ArtifactStore, 'put', autospec=True, side_effect=original_put) as publish:
                    selected = form.plan()
                    self.assertEqual(selected['state'], 'run')
                self.assertEqual(artifact_files(), before)
                publish.assert_not_called()
                self.assertEqual(form.case.store.revision, revision)

        from research_harness.errors import ResearchError
        reference = next(iter(references.values()))
        (form.case.root / reference['path']).write_bytes(b'X' * reference['size'])
        before = artifact_files()
        with patch.object(forms.protocol.transport, 'send_request') as send, patch.object(
                ArtifactStore, 'put', autospec=True, side_effect=original_put) as publish:
            blocked = form.plan()
            publish.assert_not_called()
            with self.assertRaises(ResearchError) as refused:
                forms.matrix.execute(form.case, 'review-run', selected['payload'])
            self.assertEqual(refused.exception.code, 'review_invocation_unverified')
            self.assertEqual((blocked['state'], blocked.get('code')), ('stop', refused.exception.code))
            self.assertEqual(blocked['details']['message'], refused.exception.message)
            send.assert_not_called()
        self.assertEqual(artifact_files(), before)
        self.assertEqual(form.case.store.revision, revision)


class ThirdRoundTests(unittest.TestCase):
    def setUp(self):
        self.select_session_rules_v3()
        super().setUp()

    def select_session_rules_v3(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)

    def prepare(self, cls):
        return forms.prepare_unit_fixture(self, cls, 'runTest')


class FourthRoundTests(unittest.TestCase):

    pass


class FifthRoundTests(unittest.TestCase):
    def setUp(self):
        # Recording a route reads the platform of the host. The caches that this read fills stay inside the test: the
        # offline reader of record-check takes a warm cache as a permitted local observation.
        import platform
        for name, value in (('_platform_cache', {}), ('_uname_cache', None)):
            patcher = patch.object(platform, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)


class SixthRoundTests(unittest.TestCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        super().setUp()


class ControllerObjectiveStopTests(unittest.TestCase):
    pass


if __name__ == '__main__':
    unittest.main()
