"""Plans admit the exact proposed assignment before naming its recording step."""

import copy
import hashlib
import unittest
from unittest.mock import patch

from codex_route_fixtures import invoke_codex, limit_codex_input, record_codex_route
from research_harness import bar_sources, review_continuation as continuation
from research_harness import review_parts as parts, review_parts_v3, review_protocol as protocol
from research_harness import review_transport as transport
from research_harness.errors import ResearchError
import test_problem_objection_carry as carry_fixtures
import test_review_capacity_steps as capacity_fixtures
import test_review_parts_repair_journey as repair_fixtures
import test_review_session_v4_refresh as session_fixtures
import test_slate_refresh_chain as refresh_fixtures
import review_parts_fixtures as parts_fixtures


class AssignmentAdmissionTests(capacity_fixtures.CapacityAnswers, unittest.TestCase):
    def setUp(self):
        selected = patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        selected.start()
        self.addCleanup(selected.stop)
        previous_problem = patch.object(protocol, 'NEW_PROBLEM_CONTRACTS', ())
        previous_problem.start()
        self.addCleanup(previous_problem.stop)

    def fixture(self, fixture_type):
        fixture = fixture_type()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        return fixture

    def snapshot(self, case):
        objects = case.root / 'research' / 'sources'
        return (case.store.revision, {
            str(path.relative_to(objects)): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in objects.rglob('*') if path.is_file()})

    def plan_and_refuse(self, case, head, payload, code, *, state='stop'):
        before = self.snapshot(case)
        with patch.object(transport, 'send_request', side_effect=AssertionError('Admission must not invoke a reviewer')):
            plan = continuation.plan_next(case.store.snapshot()['records'], case.artifacts, head['id'])
            self.assertEqual(self.snapshot(case), before)
            with self.assertRaises(ResearchError) as caught:
                case.mutate(protocol.record_assignment, payload)
        self.assertEqual(caught.exception.code, code)
        self.assertEqual(case.store.revision, before[0])
        self.assertEqual(plan.get('code'), code, plan)
        self.assertEqual(plan['state'], state, plan)
        actual_details = {key: value for key, value in (caught.exception.details or {}).items()
                          if key != 'operation_context'}
        self.assertEqual({key: plan['details'][key] for key in actual_details}, actual_details)
        return plan, caught.exception

    def ordinary_repair(self, reason_characters):
        fixture = self.fixture(repair_fixtures.OrdinaryRepairSuccessorTests)
        self.case = fixture
        head = fixture.assign_repair()
        self.assertNotIn(parts.KEY, head)
        answer = fixture.review_response('bar', status='unresolved')
        answer['source_requests'] = [dict(id='page', kind='inventory_page', page=0)]
        answer['value']['reason'] = 'x' * reason_characters
        invoke_codex(fixture, head['id'], answer)
        payload = dict(fixture.repair_payload(), id='assignment-bar-a-t3',
                       context=dict(prior_assignment_id=head['id']))
        return fixture, head, payload

    def test_d1_ordinary_repair_stops_before_a_token_refused_continuation(self):
        fixture, head, payload = self.ordinary_repair(160000)
        plan, error = self.plan_and_refuse(fixture, head, payload, 'review_route_capacity_below_floor',
                                          state='handoff')
        measure = error.details['measure']
        self.assertLessEqual(measure['characters'], measure['character_limit'])
        self.assertGreater(measure['tokens_upper'], measure['token_limit'])
        self.assertEqual(error.details['reason'], 'no_parts_delivery')
        self.assertEqual(plan.get('command'), 'review-route')
        self.assertEqual(plan['details']['then'], error.details['then'])
        self.take_answers(plan['details'], reviewer='replacement', observed=1000000)

    def test_d1_a_fitting_ordinary_continuation_is_recorded(self):
        fixture, head, _ = self.ordinary_repair(10)
        before = self.snapshot(fixture)
        with patch.object(transport, 'send_request', side_effect=AssertionError('Admission must not invoke a reviewer')):
            plan = continuation.plan_next(fixture.store.snapshot()['records'], fixture.artifacts, head['id'])
        self.assertEqual(self.snapshot(fixture), before)
        self.assertEqual((plan['state'], plan.get('command')), ('continue', 'review-assignment'), plan)
        saved = fixture.mutate(protocol.record_assignment, plan['payload'])['result']
        self.assertEqual(saved['context'], {'prior_assignment_id': head['id']})
        self.assertNotIn(parts.KEY, saved)

    def test_d1_v2_series_stops_before_a_token_refused_continuation(self):
        def record_small_route(case, *args, **kwargs):
            case.capacity_probe_tokens = 166000
            return record_codex_route(case, *args, **kwargs)

        with patch.object(parts, 'NEW_SERIES_PROTOCOLS', (parts.PROTOCOL,)), \
                patch('problem_parts_fixtures.record_codex_route', side_effect=record_small_route):
            fixture = self.fixture(parts_fixtures.PartsResultCase)
        self.case = fixture.case
        fixture.case.expected['openness_searches'] = []
        for number, character in enumerate(('x', 'x', '\u754c', '\u754c')):
            search = dict(id='source-' + str(number), queries=['bounded sequence'], reason=character * 45000)
            fixture.case.put('literature_search', search['id'], search)
            fixture.case.expected['openness_searches'].append(dict(search=search, sources=[]))
        limit_codex_input(fixture, 100000)
        head = fixture.assign('v2-first')
        self.assertEqual(head[parts.KEY]['protocol'], parts.PROTOCOL)
        fixture.invoke(head, parts_fixtures.make_output(fixture.packet(head)))
        payload = dict(id='v2-first-t2', route_id='route', dossier_id=None, role='result',
                       reviewer_id='first', author_id=head['author_id'], context=dict(prior_assignment_id=head['id']))
        plan, error = self.plan_and_refuse(fixture.case, head, payload, 'review_route_capacity_below_floor',
                                          state='handoff')
        measure = error.details['measure']
        self.assertLessEqual(measure['characters'], measure['character_limit'])
        self.assertGreater(measure['tokens_upper'], measure['token_limit'])
        self.assertEqual(plan.get('command'), 'review-route')
        self.assertEqual(plan['details']['then'], error.details['then'])
        self.take_answers(plan['details'], reviewer='replacement', observed=1000000)

    def test_d3_pinned_v3_first_read_refusal_keeps_the_structured_capacity_stop(self):
        with patch.object(parts, 'NEW_SERIES_PROTOCOLS', (review_parts_v3.PROTOCOL, parts.PROTOCOL)):
            fixture = self.fixture(repair_fixtures.AdjudicatorRepairJourneyTests)
            self.case, head, value = fixture.prepare_adjudicator_repair(staged=False)
            self.assertEqual(head[parts.KEY]['protocol'], review_parts_v3.PROTOCOL)
            self.record_route('wide', 3000000, model='fixture-wide')
            binding = dict(assignment_id=head['id'], event_ids=['exposure'], probe_id='probe-wide',
                           reason='Reassess the retained objection.', evidence=[self.case.supporting])
            payload = dict(value, id='repair', route_id='wide', reviewer_id='replacement',
                           context=dict(context_repair=binding))
            limit_codex_input(fixture, 20000)
            before = self.snapshot(self.case)
            with patch.object(transport, 'send_request', side_effect=AssertionError('Admission must not invoke a reviewer')):
                stop = self.capture_stop(payload)
            self.assertEqual(self.case.store.revision, before[0])
            self.assertIn('planner_floor', stop)
            self.assertEqual(stop['planner_floor']['kind'], 'read')
            self.assertEqual(stop['planner_floor']['local_input_limit'], 20000)
            self.assertFalse(stop['planner_floor']['sizes']['characters']['fits'])
            self.assertTrue(stop['planner_floor']['sizes']['tokens_upper']['fits'])
            self.assertIn('measure', stop)
            self.assertIn('serving_routes', stop)
            self.assertTrue(stop.get('then') or stop.get('coverage'), stop)
            self.assertEqual(self.case.store.snapshot()['records']['review_assignment'][head['id']][parts.KEY]['protocol'],
                             review_parts_v3.PROTOCOL)

    def ordinary_refresh(self):
        case = self.fixture(refresh_fixtures.SlateRefreshCase)
        case.record_first_slate()
        return case, case.store.snapshot()['records']['review_assignment']['slate-first']

    def v4_refresh(self):
        fixture = self.fixture(session_fixtures.SessionRefreshTests)
        fixture.record_legacy_bars()
        fixture.add_sources([2000])
        first = fixture.case.assign('slate', 'first', identifier='slate')
        final = fixture.drive(first)
        fixture.finish(final)
        fixture.case.put('problem_candidate', 'candidate-extra', dict(id='candidate-extra', previous=None,
            statement='A further candidate statement.', source=dict(kind='native', reference='notes', evidence=[]),
            observation='An observation.', neighbours=[], potential='A potential.', notes='', evidence=[]))
        return fixture.case, final

    def refresh_payload(self, case, head):
        return dict(id='refresh', route_id=head['route_id'], dossier_id=None, role='slate',
                    reviewer_id=head['reviewer_id'], author_id=head['author_id'],
                    context=dict(session_refresh=dict(assignment_id=head['id'])))

    def assert_author_refusal(self, case, head):
        workspace = copy.deepcopy(case.store.snapshot()['records']['workspace']['problem'])
        workspace['authors'].append(head['reviewer_id'])
        case.put('workspace', 'problem', workspace)
        _, error = self.plan_and_refuse(case, head, self.refresh_payload(case, head), 'review_not_independent')
        self.assertEqual(error.message, 'A problem author cannot provide an independent assessment')

    def test_d4_ordinary_refresh_preserves_the_independence_refusal(self):
        self.assert_author_refusal(*self.ordinary_refresh())

    def test_d4_v4_refresh_preserves_the_independence_refusal(self):
        self.assert_author_refusal(*self.v4_refresh())

    def carried_refresh(self):
        fixture = self.fixture(carry_fixtures.ProblemObjectionCarryTests)
        source = fixture.fixture()
        source.record_slate()
        destination = fixture.fixture('math.PR', source=source)
        carry_fixtures.legacy_handoff_or_carry_adapter(destination, source)
        destination.assess('slate', 'first')
        destination.record_candidate('candidate-1-revised', previous='candidate-1',
                                     statement='For every odd $n$, does $B(n)\\leq n^2$ hold?')
        return fixture, source, destination, destination.store.snapshot()['records']['review_assignment']['slate-first']

    def test_d4_read_only_preparation_checks_carried_source_freshness(self):
        _, source, destination, head = self.carried_refresh()
        source.assess('slate', 'first', objections=[dict(id='late-objection',
            claim='The same theorem settles the destination statement.', reason='The reduction includes its domain.',
            evidence=[source.supporting], resolution_condition='Check the reduction.', candidate_ids=[])])
        before = self.snapshot(source)
        plan, error = self.plan_and_refuse(destination, head, self.refresh_payload(destination, head),
                                          'problem_objections_refresh_required')
        self.assertEqual(self.snapshot(source), before)
        self.assertEqual(error.details['source_workspace'], str(source.root.resolve()))
        self.assertEqual(plan['details']['decision']['then'][0]['steps'][0]['command'],
                         'problem-objections-carry')
        source.put('problem_area', 'after-admission', dict(id='after-admission', area='math.AG',
                                                         reason='The preparation released its source guard.'))

    def test_d4_a_busy_carried_source_is_replanned_without_admitting_the_refresh(self):
        fixture, source, destination, head = self.carried_refresh()
        before = self.snapshot(destination)
        with fixture.source_guard_in_other_thread(source.store), \
                patch.object(transport, 'send_request', side_effect=AssertionError('Admission must not invoke a reviewer')):
            plan = continuation.plan_next(destination.store.snapshot()['records'], destination.artifacts, head['id'])
        self.assertEqual(self.snapshot(destination), before)
        self.assertEqual((plan['state'], plan.get('code'), plan.get('command')), ('wait', 'store_busy', 'review-run'), plan)
        self.assertNotIn('session_refresh', plan.get('payload', {}).get('context', {}))

    def test_d4_an_admitted_v4_refresh_is_recorded_without_planning_writes(self):
        case, head = self.v4_refresh()
        before = self.snapshot(case)
        with patch.object(transport, 'send_request', side_effect=AssertionError('Admission must not invoke a reviewer')):
            plan = continuation.plan_next(case.store.snapshot()['records'], case.artifacts, head['id'])
        self.assertEqual(self.snapshot(case), before)
        self.assertEqual((plan['state'], plan.get('command')), ('continue', 'review-assignment'), plan)
        self.assertEqual(plan['payload']['context'], {'session_refresh': {'assignment_id': head['id']}})
        saved = case.mutate(protocol.record_assignment, plan['payload'])['result']
        self.assertIn('session_chain', saved)
        self.assertEqual(saved['session_chain']['turn'], 1)
        self.assertEqual(saved['slot_id'], head['slot_id'])
