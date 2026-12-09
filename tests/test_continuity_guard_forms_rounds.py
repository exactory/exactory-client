"""Focused selections of the original test_continuity_guard_forms tests."""
from __future__ import annotations

import test_continuity_guard_forms as fixtures
from test_continuity_guard_forms import (
    capacity,
    failures,
    forms,
    patch,
    stage3,
    unittest,
)


class FourthRoundTests(fixtures.FourthRoundTests):
    def test_failed_fixture_setup_restores_the_request_builder(self):
        import problem_parts_fixtures
        from research_harness import review_request_evaluation
        from test_review_parts_v3_pages import PagedSeriesTests

        original = review_request_evaluation._build_request
        owner = unittest.TestCase()
        fixtures = []

        class Interrupted(PagedSeriesTests):
            def setUp(self):
                fixtures.append(self)
                super().setUp()

        with patch.object(problem_parts_fixtures, 'record_codex_route',
                          side_effect=ValueError('Interrupted route setup')):
            with self.assertRaisesRegex(ValueError, 'Interrupted route setup'):
                forms.prepare_unit_fixture(owner, Interrupted, 'runTest')
            try:
                owner.doCleanups()
                self.assertIs(review_request_evaluation._build_request, original)
            finally:
                fixtures[0].doCleanups()

    def test_failed_inner_session_setup_restores_the_claims_module(self):
        import importlib
        import sys
        import test_research_problem_reviews as problem
        from test_review_session_v4_pages import SessionPagesTests

        original = importlib.import_module('research_harness.problem_claims')
        owner, seen = unittest.TestCase(), []

        def interrupt(case):
            seen.append(case)
            raise RuntimeError('Interrupted at rubric anchors')

        try:
            with patch.object(problem, 'install_rubric_anchors', interrupt):
                with self.assertRaisesRegex(RuntimeError, 'Interrupted at rubric anchors'):
                    forms.prepare_unit_fixture(owner, SessionPagesTests, 'runTest')
            owner.doCleanups()
            self.assertIs(sys.modules['research_harness.problem_claims'], original)
        finally:
            for case in seen:
                case.doCleanups()


class ThirdRoundTests(fixtures.ThirdRoundTests):
    def test_dispatch_and_recovered_planner_walk_the_same_preparation(self):
        """Inject assignment-preparation faults before reader transport and compare the two paths."""
        from contextlib import ExitStack
        from research_harness import problem_delivery, review_preflight, review_refusal
        from research_harness import review_refusal_replacement, review_source_complete, review_visual_sources
        from research_harness import openness_reading_v7
        from research_harness.errors import ResearchError

        protocol = forms.protocol
        scope = forms.build_turn(self, 'session-v4', 'request')
        injected = ResearchError('artifact_corrupt', 'The synthetic preparation check was refused.', dict(turn=1))

        def blocks(form, code, patches):
            payload = dict(id='checked-attempt', assignment_id=form.head)
            with self.subTest(refusal=code), ExitStack() as stack:
                for target, name, options in patches:
                    stack.enter_context(patch.object(target, name, **options))
                send = stack.enter_context(patch.object(protocol.transport, 'send_request'))
                revision = form.case.store.revision
                action = failures.plan_recovered_runtime(form.records(), form.case.artifacts, form.assignment())
                with self.assertRaises(ResearchError) as caught:
                    forms.matrix.execute(form.case, 'review-run', payload)
                self.assertEqual(caught.exception.code, code)
                self.assertNotEqual(action.get('state'), 'run')
                self.assertEqual(action.get('code'), code)
                self.assertEqual(action['details']['message'], caught.exception.message)
                self.assertEqual(form.case.store.revision, revision)
                send.assert_not_called()

        for target, name in (
                (problem_delivery, 'require_unposted_review'),
                (protocol, 'require_verified_assignment'),
                (protocol.context_repair, 'require_current_slot'),
                (review_visual_sources, 'require_installed_renderer'),
                (review_source_complete, 'validate'),
                (protocol.review_session_v4, 'authenticate_session_binding'),
                (protocol, 'validate_assignment_inventories'),
                (protocol.context_repair, 'validate_repair_binding'),
                (review_refusal_replacement, 'validate_replacement_origin'),
                (protocol, 'build_assignment_request'),
                (review_preflight, 'build_assignment_report'),
                (review_preflight, 'check_request'),
                (capacity, 'describe_session_forecast'),
                (capacity, 'describe_session_stop')):
            with self.subTest(check=name):
                blocks(scope, injected.code, [(target, name, dict(side_effect=injected))])

        for name, value, code in (
                ('retired_routes', {scope.assignment()['route_id']}, 'review_route_retired'),
                ('find_replacement', {'id': 'durable-successor'}, 'review_assignment_replaced'),
                ('_prompt_matches', False, 'review_prompt_mismatch')):
            with self.subTest(check=name):
                blocks(scope, code, [(protocol, name, dict(return_value=value))])

        get = protocol._get

        def changed_route(records, kind, identifier):
            found = get(records, kind, identifier)
            return dict(found, model='changed-model') if kind == 'review_route' else found

        blocks(scope, 'review_route_changed', [(protocol, '_get', dict(side_effect=changed_route))])
        route = scope.records()['review_route'][scope.assignment()['route_id']]
        blocks(scope, 'review_route_runtime_stale', [
            (protocol.transport, 'runtime', dict(return_value=dict(route['runtime'], version='changed')))])
        blocks(scope, 'review_runtime_missing', [
            (protocol.transport, 'runtime', dict(side_effect=ResearchError('review_runtime_missing', 'Synthetic missing runtime.'))),
            (protocol.time, 'sleep', {})])

        read_filtered = protocol.read_filtered_records

        def with_pending(records, record_kind, **where):
            if record_kind == 'review_invocation':
                return {'pending': dict(id='pending', assignment_id=scope.head)}
            return read_filtered(records, record_kind, **where)

        blocks(scope, 'review_invocation_pending', [(protocol, 'read_filtered_records', dict(side_effect=with_pending))])
        read_group = protocol._read_review_group
        completed = dict(id='earlier-attempt', status='completed', request_digest='different')
        completions = [completed]

        def with_completed(records, artifacts, kind, field, value, **kwargs):
            if kind == 'review_attempt':
                return completions
            return read_group(records, artifacts, kind, field, value, **kwargs)

        observed = [(protocol, '_read_review_group', dict(side_effect=with_completed)),
                    (protocol, '_context_observed', dict(return_value=True))]
        blocks(scope, 'review_resampling_forbidden', observed + [
            (review_refusal, 'refused_attempts', dict(return_value=[]))])
        blocks(scope, 'review_request_changed', observed + [
            (review_refusal, 'refused_attempts', dict(return_value=[completed]))])
        completions.append(dict(completed, id='second-earlier-attempt'))
        blocks(scope, 'review_slot_exhausted', observed + [
            (review_refusal, 'refused_attempts', dict(return_value=completions))])
        completions.pop()

        self.assertEqual(failures.plan_recovered_runtime(scope.records(), scope.case.artifacts,
                                                        scope.assignment())['state'], 'run')
        result = forms.run_head(scope, forms.respond_with(scope.answer()))
        self.assertEqual(result['status'], 'completed')

        # Each family installs its own request builders and runtime stubs.
        self.doCleanups()
        parts = forms.build_turn(self, 'parts-v3', 'read')
        blocks(parts, injected.code, observed + [
            (failures, 'classify_final_capacity_attempt', dict(side_effect=injected))])

        self.doCleanups()
        # The ordinary chain of the source rules v3 is a released form; the cleanups above removed its selection.
        self.select_session_rules_v3()
        case, head, fixture = forms.matrix.prepare_assignment(self, 'source')
        ordinary = forms.FormTurn('ordinary', 'source', fixture, case, head['id'])
        blocks(ordinary, 'review_source_continuation_unverified', [
            (protocol, 'has_verified_history', dict(return_value=False))])

        self.doCleanups()
        math = forms.build_turn(self, 'math-v2', 'reading')
        blocks(math, injected.code, [(openness_reading_v7, 'describe_ratio_handoff', dict(side_effect=injected))])
        measure_request = capacity.measure_request

        def just_over_limit(route, request, *args, **kwargs):
            measured = measure_request(route, request, *args, **kwargs)
            return dict(measured, character_limit=measured['characters'] - 1)

        blocks(math, injected.code, [
            (capacity, 'measure_request', dict(side_effect=just_over_limit)),
            (forms.reading, 'describe_reading_receipt', dict(side_effect=injected))])

    def test_page_of_changed_parts_inventory_admits_its_first_refusal_replacement(self):
        """Spend both replacements, finish the old page, then deliver a required unit to start a new currency."""
        from test_review_parts_v3_pages import PagedSeriesTests

        fixture = forms.prepare_unit_fixture(self, PagedSeriesTests, 'runTest')
        old = fixture.reach_page(fixture.start(0))
        form = forms.FormTurn('parts-v3', 'page', fixture, fixture.case, old['id'])

        def refuse_and_replace():
            answer = form.answer()
            answer['targets'][0]['sentence'] = 'x' * 301
            self.assertIn('output_refusal', fixture.invoke(form.assignment(), answer))
            plan = form.plan()
            self.assertEqual((plan['state'], plan['command']), ('replace', 'review-assignment'), plan)
            form.head = forms.matrix.execute(form.case, plan['command'], plan['payload'])['id']

        for _ in range(2):
            refuse_and_replace()
        self.assertNotIn('output_refusal', fixture.invoke(form.assignment(), form.answer()))
        search = dict(id='late-bound-search', queries=['late unit'], reason='A newly bound required record.')
        fixture.case.put('literature_search', search['id'], search)
        fixture.case.expected['openness_searches'].append(dict(search=search, sources=[]))
        reading = fixture.assign('late-reading', form.head)
        following = fixture.reach_page(fixture.advance(reading))
        form.head = following['id']
        parts_key = forms.protocol.review_parts.KEY
        before, after = fixture.packet(old)[parts_key], form.packet()[parts_key]
        self.assertEqual(before['final_turn'], after['final_turn'])
        self.assertNotEqual(before['page_plan_digest'], after['page_plan_digest'])
        position = failures.count_position(form.records(), form.case.artifacts, following)
        self.assertEqual(position['replacements']['output_refused'], 0)
        refuse_and_replace()
        self.assertEqual(form.assignment()['context']['output_refusal']['assignment_id'], following['id'])
        self.assertEqual(form.plan()['state'], 'run')

    def test_paged_membership_scans_assignment_rows_once_per_evaluation(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from research_harness import openness_final_pages, review_final_pages
        from research_harness.artifacts import ArtifactStore
        from research_harness.evaluation import Evaluation

        class CountedRows(dict):
            visits = 0

            def items(self):
                for key, row in super().items():
                    self.visits += 1
                    yield key, row

            def values(self):
                for _, row in self.items():
                    yield row

        for count in (1, 8, 32):
            with self.subTest(chains=count), TemporaryDirectory() as root:
                artifacts = ArtifactStore(Path(root))
                assignments = CountedRows()
                for index in range(count):
                    identifier = str(index)
                    page_plan = openness_final_pages.publish_page_plan(artifacts, dict(
                        protocol=review_final_pages.FINAL_PAGE_PLAN_PROTOCOL, chain=identifier,
                        currency={'inventory_digest': identifier}, turns=[dict(number=1)]))
                    packet = forms.protocol._put_json(artifacts, dict(
                        source_rules='exactory-independent-review-sources-v4', session_final=dict(final_turn=1)))
                    assignments[identifier] = dict(id=identifier, role='result', packet=packet,
                        session_chain=dict(first_assignment_id=identifier, final_page_plan=page_plan))
                records = dict(review_assignment=assignments)
                heads = list(dict.values(assignments))
                for name, planned in (('one plan', heads[:1]), ('one status', heads)):
                    assignments.visits = 0
                    evaluation = Evaluation.of(records, artifacts)
                    for row in planned:
                        for _ in range(2):
                            self.assertEqual(failures.list_failure_position_assignments(
                                records, evaluation, row), [row['id']])
                    print(f'{name}, {count} chains: {assignments.visits} role rows')
                    self.assertEqual(assignments.visits, count)

    def test_recovered_visual_repair_refuses_the_changed_renderer_before_any_call(self):
        """Only a real visual repair with a frozen renderer profile can test the installed-profile boundary."""
        from research_harness.errors import ResearchError
        from test_visual_context_repair import VisualContextRepairTests
        from test_visual_manifest_recorded_profile import install_other_renderer

        fixture = forms.prepare_unit_fixture(self, VisualContextRepairTests, 'runTest')
        head = fixture.assign()
        case = fixture.case
        form = forms.FormTurn('visual', 'repair', fixture, case, head['id'])

        def check_renderer(*, repeats):
            healthy = form.plan()
            self.assertEqual(healthy['state'], 'run')
            with install_other_renderer(), patch.object(forms.protocol.transport, 'send_request') as send:
                revision = case.store.revision
                plans = [form.plan() for _ in range(repeats)]
                with self.assertRaises(ResearchError) as refused:
                    forms.matrix.execute(case, 'review-run', healthy['payload'])
                error = refused.exception
                self.assertEqual(error.code, 'review_visual_source_mismatch')
                for planned in plans:
                    self.assertEqual((planned['state'], planned.get('code')), ('stop', error.code))
                    self.assertEqual(planned['details']['message'], error.message)
                    steps = [step['command'] for answer in planned['details']['decision']['then']
                             for step in answer['steps']]
                    self.assertIn('record-check', steps)
                if repeats == 2:
                    self.assertEqual(plans[0], plans[1])
                self.assertEqual(case.store.revision, revision)
                send.assert_not_called()

        with self.subTest(call='fresh'):
            check_renderer(repeats=1)
        plan, _, _ = forms.drive_failures(self, form, stage3.fail_outcome_request(case, 'runtime_unavailable'),
                                          'runtime_unavailable')
        fixture.probe('verified-after-failures')
        due = forms.build_due_clock(failures.datetime.fromisoformat(plan['not_before']))
        with patch.object(failures, 'datetime', due), self.subTest(call='recovered'):
            check_renderer(repeats=2)

    def test_request_form_parts_material_is_intermediate_and_terminal_answer_needs_recording(self):
        """Reach a real unpaged parts final so repair authenticates the material and terminal answers."""
        from research_harness.errors import ResearchError
        from test_review_parts_repair_journey import ResultRepairJourneyTests as Repair
        from test_review_parts_v3 import RecordedSeriesTests

        fixture = forms.prepare_unit_fixture(self, RecordedSeriesTests, 'runTest')
        fixture.oversized(count=1, characters=50000, limit=1300000)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = fixture.assign()
        _, final = fixture.finish_series(first)
        form = forms.FormTurn('parts-v3', 'final', fixture, fixture.case, final['id'])
        parts = forms.protocol.review_parts
        self.assertNotIn('final_form', form.packet()[parts.KEY])
        with forms.fork_store(form):
            self.assertNotIn('output_refusal', fixture.invoke(final, fixture.final_output()))
            binding = Repair.contaminate(fixture, final)
            with self.assertRaises(ResearchError) as refused:
                Repair.repair_assignment(fixture, final, binding)
            self.assertEqual(refused.exception.code, 'review_context_repair_history_unrecorded')
            self.assertEqual(refused.exception.details['assignment_id'], final['id'])
        material = dict(stage='material', title='A finite argument', part=1, more=True,
                        text='The first part establishes the finite case.')
        self.assertNotIn('output_refusal', fixture.invoke(final, material))
        with forms.fork_store(form):
            plan = form.plan()
            self.assertEqual((plan['state'], plan['command']), ('continue', 'review-assignment'))
            following = forms.matrix.execute(form.case, plan['command'], plan['payload'])
            self.assertEqual(form.packet(following['id'])['review_parts_material_request']['part'], 2)
        binding = Repair.contaminate(fixture, final)
        admitted = Repair.repair_assignment(fixture, final, binding)
        artifacts = form.case.artifacts
        delivered_packet = form.packet(admitted['id'])
        uses_parts = parts.KEY in delivered_packet
        if uses_parts:
            delivered_packet = parts.read_logical_packet(artifacts, delivered_packet[parts.KEY])
        history = delivered_packet['scientific_history']
        turn = next(row for row in history if row['assignment_id'] == final['id'])
        if uses_parts:
            delivered = [forms.protocol._read_json(artifacts, row['artifact']) for row in turn['outputs']]
            self.assertIn(material, delivered)
        else:
            self.assertEqual(turn['intermediate_output'], material)
            self.assertIsNone(turn['observed_output'])
