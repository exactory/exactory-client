"""Focused selections of the original test_continuity_guard_forms tests."""
from __future__ import annotations

import test_continuity_guard_forms as fixtures
from test_continuity_guard_forms import (
    CHAIN_KINDS,
    FINAL_TURNS,
    FIRST_TURNS,
    FLOOR_EVIDENCE,
    _describe_chain,
    capacity,
    failures,
    forms,
    patch,
    record_reachable_errors,
    require_evidence_tests,
    stage3,
    stop_classes,
)


class FormOutcomeRowTests(fixtures.FormOutcomeRowTests):
    def test_g1_last_sequence_of_an_outcome_executes_both_answers_to_their_end(self):
        """Three sequences of failures on the final turn of four families, and both answers each; the final turns
        (a closing page of a series and of a v7 chain) are what needs the time of this test."""
        def execute(family):
            form = forms.build_turn(self, family, FINAL_TURNS[family])
            self.assertEqual(_describe_chain(form.assignment()), CHAIN_KINDS[family])
            respond = stage3.fail_outcome_request(form.case, 'answer_malformed')
            stop, counts, waits = forms.drive_failures(self, form, respond, 'answer_malformed')
            limit = failures.OUTCOME_ROWS['answer_malformed']['attempt_limit']
            self.assertEqual(counts, {sequence: limit for sequence in range(1, failures.SEQUENCE_LIMIT + 1)})
            self.assertEqual(set(waits), {'review_sequence_wait'})
            self.assertEqual((stop['state'], stop['code']), ('stop', 'review_turn_failures_exhausted'))
            journeys = forms.execute_stop_answers(self, form, stop)
            # "Keep this route" ends at a recorded action; "Move to another route" at a new head of the slot or chain.
            self.assertIn('action', {journey['end']['kind'] for journey in journeys})
        self.execute_families(execute)

    def test_g1_provider_refusal_takes_a_lower_level_on_the_same_route(self):
        def execute(family):
            form = forms.build_turn(self, family, FIRST_TURNS[family])
            plan, counts, _ = forms.drive_failures(self, form, forms.refuse_provider, 'provider_refused')
            self.assertEqual(counts, {1: failures.PROVIDER_REFUSAL_ATTEMPT_LIMIT})
            self.assertEqual(plan['state'], 'replace', plan)
            forms.check_replacement(self, form, plan)
        self.execute_families(execute)

    def test_g1_runtime_outcomes_execute_their_handoff_steps(self):
        """Seven failed runs and a route step on four families; the seven runs are what needs the time."""
        def execute(family):
            form = forms.build_turn(self, family, FIRST_TURNS[family])
            for outcome, runs in (('runtime_unavailable', 7), ('runtime_stale', 1)):
                with self.subTest(outcome=outcome), forms.fork_store(form):
                    plan, counts, _ = forms.drive_failures(self, form, stage3.fail_outcome_request(form.case, outcome), outcome)
                    self.assertEqual(counts, {1: runs})
                    self.assertEqual(plan['state'], 'handoff', plan)
                    self.assertIn(plan['code'], stop_classes.STOP_REGISTRY)
                    if outcome == 'runtime_stale':
                        self.assertEqual(plan['details']['renewal'], dict(admitted=False, route_id=None, lacks='record'))
                    forms.execute_handoff(self, form, plan)
        self.execute_families(execute)

    def test_g1_session_v4_and_series_v3_on_a_stale_route_repair_to_a_head_that_runs(self):
        """The rows that the merge of lane route-plan left to this lane: a continuation of a session v4 and of a
        series v3 whose route record pins another runtime takes the stale-route procedure (steps 8, 7, 1) to a
        context repair on a route record with the installed runtime, and the repaired head runs."""
        from test_review_route_renewal import make_codex_stale
        for family in ('session-v4', 'parts-v3'):
            with self.subTest(family=family):
                try:
                    form = forms.build_turn(self, family, FIRST_TURNS[family])
                    forms.run_head(form, forms.respond_with(form.answer()))
                    self.assertEqual(form.plan()['state'], 'continue')
                    make_codex_stale(self)
                    plan = form.plan()
                    self.assertEqual((plan['state'], plan['command'], plan['code']),
                                     ('handoff', 'review-context', 'review_route_runtime_stale'))
                    self.assertEqual(plan['details']['renewal'], dict(admitted=False, route_id=None, lacks='record'))
                    self.assertEqual([step['id'] for step in plan['details']['steps']], [8, 7, 1])
                    handoff = forms.execute_handoff(self, form, plan)
                    self.assertEqual(handoff['commands'], ['review-context', 'review-route', 'review-probe',
                                                           'review-assignment'])
                    repaired = handoff['end']['record']
                    self.assertNotEqual(repaired['route_id'], 'route')
                    self.assertTrue(handoff['end']['preflight'])
                finally:
                    self.doCleanups()

    def test_g1_stop_boundary_releases_to_a_run_of_the_same_head(self):
        def execute(family):
            form = forms.build_turn(self, family, FIRST_TURNS[family])
            forms.matrix.execute(form.case, 'review-stop', dict(id='stop', action='stop', assignment_id=form.head,
                mode='now', reason='The owner stops this chain.'))
            plan = form.plan()
            self.assertEqual((plan['state'], plan['command'], plan['code']),
                             ('handoff', 'review-stop', 'review_chain_stopped'))
            step = plan['details']['step']
            forms.matrix.execute(form.case, step['command'], dict(step['payload'], id='release',
                reason='The owner resumes this chain.'))
            self.assertEqual(form.plan()['state'], 'run')
            forms.run_head(form, forms.respond_with(form.answer()))
            self.assertNotEqual(form.plan()['state'], 'run')
        self.execute_families(execute)


class FormRequiredStopTests(fixtures.FormRequiredStopTests):
    def test_k7_floor_evidence_of_the_v7_page_and_condensing_turn(self):
        self.assertEqual(require_evidence_tests(FLOOR_EVIDENCE), {})

    @record_reachable_errors('plan_next')
    def test_k7_math_v1_projection_stop_ends_in_a_chain_of_the_math_protocol_v2(self):
        """review_chain_projection_over_limit on a final of the math protocol v1 (the exact measure of ruling 24.2):
        every answer is executed, and the answer that starts a new chain starts it under the math protocol v2."""
        import test_openness_reading_math_v2 as math
        from research_harness import openness_reading as reading
        fixture = forms.prepare_unit_fixture(self, math.MathV2CarriedTests,
            'test_a25_stopped_v1_turns_are_carried_without_repeating_units_to_a_recorded_review')
        fixture.seed_stopped_v1()
        form = forms.FormTurn('math-v2', 'v1-final', fixture, fixture, 'math-final')
        self.assertEqual(reading.find_protocol(form.packet()), reading.MATH_PROTOCOL)
        # The input limit under which the exact request of the v1 final stopped; the answers then run on the route
        # capacity of the fixture, as the unit test of the carried turns does.
        fixture.limit_input(1000)
        stop = form.plan()
        fixture.limit_input(1300000)
        self.assertEqual(stop['state'], 'stop', stop)
        self.assertIn(stop['code'], stop_classes.STOP_REGISTRY)
        journeys = forms.execute_stop_answers(self, form, stop)
        chains = [row['end'] for row in journeys if row['end']['kind'] == 'assignment'
                  and row['end']['record'].get('reading_chain', {}).get('turn') == 1]
        self.assertTrue(chains, stop)
        self.assertEqual({end['protocol'] for end in chains}, {math.MATH_V2})

    def test_k7_math_v2_cap_answer_names_a_native_predecessor_only_where_the_store_takes_it(self):
        """Move to another route: at the floor of a capped page of a math-v2 chain, step 5 names no native predecessor
        and the store takes the assignment that the executor builds from it; at a capped request final, step 5 names
        the head as its native predecessor. The walk of the page down its levels is what needs the time of this
        test."""
        def find_route_answer(stop):
            answer = next(row for row in stop['details']['decision']['then'] if row['answer'] == 'Move to another route')
            return answer, next(step for step in answer['steps'] if step.get('id') == 5)

        page = forms.build_turn(self, 'math-v2', 'page')
        with forms.fork_store(page):
            _, stop, journeys = forms.walk_to_floor(self, page)
            answer, step = find_route_answer(stop)
            self.assertIn('inputs', step['chooses'])
            for child in step['then']:
                self.assertNotIn('native_review_predecessor', child['payload'].get('context', {}))
            journey = next(row for row in journeys if row['answer'] == answer['answer'])
            self.assertEqual(journey['end']['kind'], 'assignment')
        final = forms.build_turn(self, 'math-v2', 'final')
        with forms.fork_store(final):
            plan, _, _ = forms.drive_failures(self, final, forms.fail_size_request('output_over_cap', None),
                                              'output_over_cap', limit=4)
            self.assertEqual(plan['state'], 'stop', plan)
            _, step = find_route_answer(plan)
            self.assertEqual(step['chooses'], [])
            self.assertEqual([child['payload']['context'] for child in step['then']],
                             [dict(native_review_predecessor=final.head)] * 2)

    def test_k7_math_v2_page_closing_and_condensing_floors_execute_every_answer(self):
        """At the floor of a page the room of the final of math v2 is below its minimum on this route, so a new review
        starts as a single math v1 request; at the closing and the combine the new review is a math v2 chain."""
        reading = forms.reading
        executed = self.execute_floors('math-v2')
        for turn, journeys in executed.items():
            records = [journey['end']['record'] for journey in journeys if 'record' in journey['end']]
            self.assertTrue(records, turn)
            for record in records:
                admissions = record['protocol_selection']['admissions']
                with self.subTest(turn=turn, assignment=record['id']):
                    if turn == 'page':
                        self.assertEqual([(row['protocol'], row['state']) for row in admissions],
                                         [(reading.MATH_PROTOCOL_V2, 'stop'), (reading.MATH_PROTOCOL, 'record')])
                        details = admissions[0]['details']
                        self.assertEqual((admissions[0]['code'], details['kind'], details['minimum'], details['room']),
                                         ('review_route_capacity_below_floor', 'final', 105000, 30000))
                    else:
                        self.assertEqual(record['protocol_selection']['protocol'], reading.MATH_PROTOCOL_V2)

    def test_k7_parts_v3_page_and_closing_floors_execute_every_answer(self):
        self.execute_floors('parts-v3')

    def test_k7_parts_v3_page_floor_route_answer_names_another_output_class(self):
        """Repairs A16. At the page floor of a parts-v3 chain the floor comes from the measured output profile of the
        class of the route (adapter, model, effort): the answer "Move to another route" says that the new route has
        another class, and the store takes the answer on a route of another model. The walk of the page down its
        levels is what needs the time of this test."""
        form = forms.build_turn(self, 'parts-v3', 'page')
        with forms.fork_store(form), patch.object(forms, 'execute_stop_answers', return_value=[]):
            _, stop, _ = forms.walk_to_floor(self, form)
            form.head = stop['head_id']
            index, answer = next((index, row) for index, row in enumerate(stop['details']['decision']['then'])
                                 if row['answer'] == 'Move to another route')
            self.assertEqual(answer['condition'], capacity.OUTPUT_CLASS_ROUTE_CONDITION)
            steps = [dict(step, payload=dict(step['payload'], model='fixture-model-other')) if step.get('id') == 7
                     else step for step in answer['steps']]
            journey = forms.execute_answer(self, form, dict(answer, steps=steps), index)
            self.assertEqual(journey['end']['kind'], 'assignment')

    def test_k7_parts_v3_page_floor_route_of_the_walked_class_refuses_the_repair(self):
        """The answer "Move to another route" at the page floor of a parts-v3 chain, on a route of the model of the
        walked route: the context repair keeps the parts protocol v3 of its recorded head, the output profile of the
        model holds the size failures of the walk, and the store refuses the assignment, which it does not record. The
        walk of the page down its levels is what needs the time of this test."""
        form = forms.build_turn(self, 'parts-v3', 'page')
        with forms.fork_store(form):
            _, stop, _ = forms.walk_to_floor(self, form)
            form.head = stop['head_id']
            index, answer = next((index, row) for index, row in enumerate(stop['details']['decision']['then'])
                                 if row['answer'] == 'Move to another route')
            with patch.dict(forms.OTHER_ROUTE_MODELS, clear=True), self.assertRaises(forms.ResearchError) as refused:
                forms.execute_answer(self, form, answer, index)
            self.assertEqual(refused.exception.code, 'review_route_capacity_below_floor')
            self.assertEqual({key: refused.exception.details[key] for key in ('kind', 'room', 'minimum')},
                             dict(kind='final', room=60000, minimum=105000))
            self.assertNotIn('answer-%d' % index, form.records()['review_assignment'])

    def test_k7_route_below_the_minimum_of_a_final_stops_before_any_call_with_pages_installed(self):
        """Entry A5: a new slot of a session v4 (rule V5, reason session_below_floor) and the first turn of a v7
        chain with final pages, on a route below the minimum of a final."""
        for family in ('session-v4', 'v7-pages'):
            with self.subTest(family=family):
                try:
                    form, payload, refusal = forms.refuse_below_floor(self, family)
                    self.assertEqual(refusal.code, 'review_route_capacity_below_floor')
                    self.assertIn(refusal.code, stop_classes.STOP_REGISTRY)
                    if family == 'session-v4':
                        self.assertEqual(refusal.details['reason'], 'session_below_floor')
                    decision = refusal.details.get('decision') or dict(then=refusal.details['then'])
                    stop = dict(code=refusal.code, head_id=None, details=dict(decision=decision))
                    if family == 'v7-pages':
                        self.assertEqual(refusal.details['largest_one_request_targets'], 0)
                        self.assertEqual([[step['id'] for step in answer['steps']] for answer in decision['then']],
                                         [[7, 4]])
                    journeys = forms.execute_admission_answers(self, form, stop, payload)
                    self.assertTrue(all(row['end']['record']['role'] == payload['role'] for row in journeys))
                finally:
                    self.doCleanups()

    def test_k7_route_class_condition_stands_only_where_the_store_refuses_the_class(self):
        """Review M-F4 and PL-F1: at the eight floors of the plans review, the answer "Move to another route" states
        that the store refuses a route of the same class exactly where the store refuses that route (its route record
        of step 7 taken with the class of the stopped route). The walk of each turn down its levels is what needs the
        time of this test."""
        floors = (('session-v4', 'page'), ('session-v4', 'closing'), ('session-v4', 'combine'), ('parts-v3', 'page'),
                  ('parts-v3', 'closing'), ('v7-pages', 'closing'), ('math-v2', 'page'), ('math-v2', 'closing'))
        outcomes = {}
        for family, turn in floors:
            try:
                form = forms.build_turn(self, family, turn)
                with forms.fork_store(form), patch.object(forms, 'execute_stop_answers', return_value=[]):
                    _, stop, _ = forms.walk_to_floor(self, form)
                    form.head = stop['head_id']
                    index, answer = next((index, row) for index, row in enumerate(stop['details']['decision']['then'])
                                         if row['answer'] == 'Move to another route')
                    refused = None
                    with patch.dict(forms.OTHER_ROUTE_MODELS, clear=True):
                        try:
                            forms.execute_answer(self, form, answer, index)
                        except forms.ResearchError as error:
                            refused = error.code
                    outcomes[family, turn] = ('condition' in answer, refused)
            finally:
                # Each floor builds its own fixture; the next one starts after the cleanups of this one.
                self.doCleanups()
        self.assertEqual(outcomes, {floor: ((True, 'review_route_capacity_below_floor') if floor == ('parts-v3', 'page')
                                            else (False, None)) for floor in floors})

    def test_k7_session_v4_page_closing_and_condensing_floors_execute_every_answer(self):
        self.execute_floors('session-v4')

    def test_k7_v7_closing_floor_executes_every_answer(self):
        self.execute_floors('v7-pages')
