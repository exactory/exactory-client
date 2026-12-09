"""Small FR-205 regressions using exact local bodies and authenticated views."""

from __future__ import annotations

import copy
import hashlib
import importlib
import importlib.util
import json
import unittest

from research_harness.artifacts import describe_artifact
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness import review_route_capacity as capacity
from test_review_route_capacity import build_route


class MemoryArtifacts:
    def __init__(self):
        self.bodies = {}

    def put(self, body, media_type='application/json'):
        reference = describe_artifact(body, media_type)
        self.bodies[reference['sha256']] = body
        return reference

    def read(self, reference):
        body = self.bodies[reference['sha256']]
        if describe_artifact(body, reference['media_type']) != reference:
            raise ResearchError('test_binding_invalid', 'The stored bytes changed.')
        return body

    def json(self, value):
        return self.put(json.dumps(value, sort_keys=True).encode())


class BarSourceCompletionTests(unittest.TestCase):
    def setUp(self):
        name = 'research_harness.review_bar_delivery_v1'
        self.assertIsNotNone(importlib.util.find_spec(name),
                             'FR-205 has no authenticated source-completion helper on the base commit.')
        self.bar = importlib.import_module(name)
        self.artifacts = MemoryArtifacts()
        self.body = 'ab\u03b3defghij'
        reference = self.artifacts.put(self.body.encode(), 'text/plain')
        self.unit = dict(handle='u1', kind='fulltext', identity=dict(version_id='paper:v1', source_id='capture'),
                         artifact=reference, sha256=reference['sha256'], characters=10,
                         representation='fulltext', required_display=[])
        self.assignment = dict(id='bar', role='bar', reviewer_id='reviewer', author_id='author',
                               dossier_id='subject', slot_id='bar:1', route_id='route')
        self.successor = dict(self.assignment, id='completion')
        self.records = dict(review_assignment={'bar': self.assignment}, sessions={}, captures={},
                            review_route={'route': build_route('codex_cli_framed_v1', 'gpt-6-astra')})
        self.view = dict(assignment_id='bar', inventory=dict(units=[self.unit]), state={}, observations=[],
                         carried_delivery=[], display_coverage=[], material_objections=[],
                         blind_context=dict(field='Finite combinatorics'), standard=None,
                         last_recorded_bar_assignment_id=None, completed=False, settled=True,
                         head_assignment_id='bar', successor_assignment_id=None, revision=7)
        self.request(dict(id='passage', kind='passage', unit='u1', anchor=None, characters=3))
        self.save()

    def request(self, request):
        number = len(self.view['observations']) + 1
        output = dict(requests=[request], settled_requests=[])
        self.view['observations'].append(dict(assignment_id='bar', attempt_id='a%d' % number,
            request_digest=digest(['request', number]), output_digest=digest(output), output=output, deliveries=[]))

    def deliver(self, start=None, end=None, request_id='passage', status=None, complete=True):
        delivery = dict(request_id=request_id, request_complete=complete)
        if start is not None:
            delivery.update(unit='u1', start=start, end=end,
                            sha256=hashlib.sha256(self.body[start:end].encode()).hexdigest())
        if status is not None:
            delivery['status'] = status
        output = dict(requests=[], settled_requests=[])
        self.view['observations'].append(dict(assignment_id='bar', attempt_id='d%d' % len(self.view['observations']),
            request_digest=digest(delivery), output_digest=digest(output), output=output, deliveries=[delivery]))

    def save(self):
        self.records['sessions'][7] = self.artifacts.json(self.view)

    def read_session(self, records, artifacts, assignment, *, at_revision=None):
        if records['review_assignment'].get(assignment['id']) != assignment:
            raise ResearchError('test_binding_invalid', 'The assignment is not recorded.')
        revision = max(records['sessions']) if at_revision is None else at_revision
        view = json.loads(artifacts.read(records['sessions'][revision]))
        if view['assignment_id'] != assignment['id']:
            raise ResearchError('test_binding_invalid', 'The session belongs to another assignment.')
        for observation in view['observations']:
            if observation['output_digest'] != digest(observation['output']):
                raise ResearchError('test_binding_invalid', 'The accepted output changed.')
        return view

    def ledger(self):
        self.save()
        return self.bar.describe_bar_delivery(self.records, self.artifacts, self.assignment, self.view['state'],
                                             read_session=self.read_session)

    def capture(self):
        self.records['captures'][('paper:v1', 'fulltext')] = dict(unit=copy.deepcopy(self.unit), identity_resolutions=[])

    def read_capture(self, records, artifacts, version_id, depth, *, at_revision=None):
        return copy.deepcopy(records['captures'][(version_id, depth)])

    def check_eligibility(self, records, artifacts, prior, successor, *, at_revision=None):
        if successor['route_id'] != 'route':
            raise ResearchError('test_route_invalid', 'The route is ineligible.')

    def completion(self, needs):
        self.save()
        return self.bar.plan_bar_source_completion(self.records, self.artifacts, self.assignment, needs,
            successor=self.successor, read_session=self.read_session, read_capture=self.read_capture,
            check_eligibility=self.check_eligibility)

    def request_need(self, origin='request'):
        ledger = self.ledger()
        request = ledger['requests'][0]
        binding = dict(assignment_id='bar', attempt_id='a1', ledger_digest=digest(ledger))
        if origin == 'request':
            binding['request_uid'] = request['request_uid']
        else:
            binding['entry_id'] = ledger['sources'][0]['entry_id']
        return dict(origin=origin, binding=binding, version_id='paper:v1', depth='fulltext')

    def unavailable(self):
        self.view['inventory']['units'] = []
        self.view['observations'] = []
        self.request(dict(id='need', kind='source_need', citation='Exact paper', version_id='paper:v1',
                          depth='fulltext', reason='Establish the field standard.'))
        self.deliver(request_id='need', status='unavailable')
        self.save()

    def objection(self):
        objection = dict(id='historic', assignment_id='bar', material_version='m1', claim='The claimed standard lacks verification.',
            reason='The comparator proof was not checked.', evidence=['prior-proof'],
            resolution_condition='Supply a check.', source_needs=[dict(version_id='paper:v1', depth='fulltext')])
        self.view['material_objections'] = [objection]
        return objection

    def test_objection_completion_uses_coverage_without_a_request_row(self):
        need = dict(origin='objection', binding=dict(assignment_id='bar', objection_id='historic',
                    material_version='m1'), version_id='paper:v1', depth='fulltext')
        for origin in ('observation', 'carry'):
            for end in (4, 10):
                with self.subTest(origin=origin, end=end):
                    self.view['observations'] = []
                    self.view['carried_delivery'] = []
                    self.objection()
                    if origin == 'observation':
                        self.deliver(0, end, request_id=None)
                    else:
                        self.view['carried_delivery'] = [dict(unit='u1', start=0, end=end,
                            sha256=hashlib.sha256(self.body[:end].encode()).hexdigest())]
                    self.capture()
                    self.assertEqual(self.ledger()['requests'], [])
                    if end == 10:
                        with self.assertRaisesRegex(ResearchError, 'newly deliverable'):
                            self.completion([need])
                    else:
                        self.assertEqual(self.completion([need])['new_evidence'][0]['ranges'], [[4, 10]])

    def test_unresolved_planner_outcome_round_trips_without_delivery_credit(self):
        self.view['inventory']['units'] = []
        self.view['observations'] = []
        request = dict(id='unresolved', kind='source_need', citation='Exact unresolved citation',
                       version_id=None, depth='fulltext', reason='Check the comparator proof.')
        self.save()
        plan = self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, request,
                                               read_session=self.read_session)
        self.assertEqual(plan['status'], 'source_identity_unresolved')
        self.assertTrue(plan['request_complete'])
        self.assertFalse(plan['request_satisfied'])
        self.assertEqual(plan['deliveries'], [])
        self.request(plan['request'])
        self.deliver(request_id='unresolved', status=plan['status'], complete=plan['request_complete'])
        ledger = self.ledger()
        row = ledger['requests'][0]
        self.assertEqual(row['status'], 'source_identity_unresolved')
        self.assertEqual([row[key] for key in ('request_complete', 'request_satisfied', 'whole_source_delivered')],
                         [True, False, False])
        self.assertEqual(ledger['sources'][0]['citation'], 'Exact unresolved citation')
        self.assertEqual(ledger['sources'][0]['delivered_ranges'], [])
        self.capture()
        for origin in ('request', 'delivery_limit'):
            with self.subTest(origin=origin):
                need = self.request_need(origin)
                with self.assertRaises(ResearchError):
                    self.completion([need])
                self.records['captures'][('paper:v1', 'fulltext')]['identity_resolutions'] = [dict(
                    request_uid=row['request_uid'], citation='Exact unresolved citation', version_id='paper:v1')]
                completed = self.completion([need])
                self.assertEqual(completed['new_evidence'][0]['ranges'], [[0, 10]])
                self.assertFalse(completed['bar_delivery']['requests'][0]['request_satisfied'])
                self.records['captures'][('paper:v1', 'fulltext')]['identity_resolutions'] = []

    def test_protocol_only_completion_manifest_raises_structured_error(self):
        with self.assertRaises(ResearchError) as caught:
            self.bar.authenticate_bar_source_completion(self.records, self.artifacts, self.successor,
                dict(protocol=self.bar.COMPLETION_PROTOCOL), read_session=self.read_session,
                read_capture=self.read_capture, check_eligibility=self.check_eligibility)
        self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_list_valued_request_unit_raises_structured_error(self):
        with self.assertRaises(ResearchError) as caught:
            self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment,
                dict(id='malformed', kind='unit', unit=[]), read_session=self.read_session)
        self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_descriptor_without_characters_raises_structured_error(self):
        del self.unit['characters']
        with self.assertRaises(ResearchError) as caught:
            self.ledger()
        self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_nonfinite_completion_need_raises_structured_error_before_hashing(self):
        self.capture()
        for value in (float('nan'), float('inf'), float('-inf')):
            with self.subTest(value=value):
                need = self.request_need()
                need['binding']['attempt_id'] = value
                with self.assertRaises(ResearchError) as caught:
                    self.completion([need])
                self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_source_need_enforces_production_request_id_bounds(self):
        for identifier in ('', [], 'x' * 121):
            with self.subTest(identifier=identifier):
                request = dict(id=identifier, kind='source_need', citation='Exact paper', version_id='paper:v1',
                               depth='fulltext', reason='Check the comparator proof.')
                with self.assertRaises(ResearchError):
                    self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, request,
                                                     read_session=self.read_session)

    def test_source_need_enforces_native_framed_request_row_measurement(self):
        request = dict(id='need', kind='source_need', citation='Exact paper', version_id='paper:v1',
                       depth='fulltext', reason='\\' * 600)
        self.assertLess(len(json.dumps(request, ensure_ascii=False)), 2000)
        self.assertGreater(capacity.measure_capacity_value(self.records['review_route']['route'], request), 2000)
        with self.assertRaises(ResearchError):
            self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, request,
                                             read_session=self.read_session)

    def test_reconstruction_measures_requests_on_their_originating_pinned_route(self):
        original = dict(self.assignment, id='original', route_id='original-route')
        self.records['review_assignment']['original'] = original
        self.records['review_route']['original-route'] = dict(
            build_route('openai_responses_v1', 'gpt-6-astra'), id='original-route')
        request = dict(id='need', kind='source_need', citation='Exact paper', version_id='paper:v1',
                       depth='fulltext', reason='\\' * 600)
        self.assertLess(capacity.measure_capacity_value(self.records['review_route']['original-route'], request), 2000)
        self.view['observations'] = []
        self.request(request)
        self.view['observations'][0]['assignment_id'] = 'original'
        self.assertEqual(self.ledger()['requests'][0]['assignment_id'], 'original')
        with self.assertRaises(ResearchError):
            self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, request,
                                             read_session=self.read_session)

    def test_source_handle_aliases_share_one_limit_entry_and_coverage(self):
        self.view['observations'] = []
        self.view['inventory']['units'].append(dict(copy.deepcopy(self.unit), handle='u2'))
        self.request(dict(id='source', kind='source', version_id='paper:v1', depth='fulltext'))
        self.deliver(0, 3, request_id='source', complete=False)
        self.deliver(5, 7, request_id='source', complete=False)
        self.view['observations'][-1]['deliveries'][0]['unit'] = 'u2'
        ledger = self.ledger()
        self.assertEqual(len(ledger['sources']), 1)
        source = ledger['sources'][0]
        self.assertEqual(source['unit_handles'], ['u1', 'u2'])
        self.assertEqual(source['delivered_ranges'], [[0, 3], [5, 7]])
        self.assertEqual(source['undelivered_ranges'], [[3, 5], [7, 10]])
        self.assertEqual(source['request_ids'], ['source'])
        self.assertEqual(len(source['request_uids']), 1)
        self.assertEqual([row['unit'] for row in ledger['requests'][0]['targets']], ['u1', 'u2'])
        self.capture()
        need = self.request_need('delivery_limit')
        self.assertEqual(self.completion([need])['new_evidence'][0]['ranges'], [[3, 5], [7, 10]])
        request = dict(id='remainder', kind='source', version_id='paper:v1', depth='fulltext')
        plan = self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, request,
                                               read_session=self.read_session)
        self.assertEqual(plan['deliveries'], [dict(unit='u1', ranges=[[3, 5], [7, 10]])])
        self.view['inventory']['units'].reverse()
        self.assertEqual(self.ledger()['sources'][0]['entry_id'], source['entry_id'])

    def test_public_boundaries_reject_malformed_containers_and_missing_fields(self):
        self.unavailable()
        self.capture()
        need = self.request_need()
        plan = self.completion([need])
        hooks = dict(read_session=self.read_session, read_capture=self.read_capture,
                     check_eligibility=self.check_eligibility)
        cases = [
            ('records', lambda: self.bar.describe_bar_delivery([], self.artifacts, self.assignment,
                                                              read_session=self.read_session)),
            ('assignment', lambda: self.bar.describe_bar_delivery(self.records, self.artifacts, [],
                                                                 read_session=self.read_session)),
            ('state', lambda: self.bar.describe_bar_delivery(self.records, self.artifacts, self.assignment, [],
                                                            read_session=self.read_session)),
            ('request', lambda: self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, [],
                                                                read_session=self.read_session)),
            ('needs', lambda: self.completion([[]])),
            ('successor', lambda: self.bar.plan_bar_source_completion(self.records, self.artifacts, self.assignment,
                                                                     [need], successor={}, **hooks)),
            ('manifest', lambda: self.bar.authenticate_bar_source_completion(self.records, self.artifacts,
                                                                            self.successor, [], **hooks)),
            ('completion', lambda: self.bar.build_bar_source_completion_packet(self.records, self.artifacts,
                self.successor, {}, {}, authenticate_carry=lambda *args: True, **hooks)),
            ('carry', lambda: self.bar.build_bar_source_completion_packet(self.records, self.artifacts,
                self.successor, plan, [], authenticate_carry=lambda *args: True, **hooks)),
            ('objections', lambda: self.bar.reassess_bar_objections([[]], {}, validate_evidence=self.validate_evidence)),
            ('findings', lambda: self.bar.reassess_bar_objections([], dict(value=[]),
                                                                validate_evidence=self.validate_evidence)),
            ('bars', lambda: self.bar.project_bar_delivery_limits(self.records, self.artifacts, {},
                                                                 read_session=self.read_session)),
        ]
        for name, call in cases:
            with self.subTest(boundary=name):
                with self.assertRaises(ResearchError) as caught:
                    call()
                self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_authenticated_view_shapes_and_scalars_are_validated(self):
        self.objection()
        cases = [
            (('inventory',), []),
            (('inventory', 'units'), {}),
            (('inventory', 'units', 0, 'artifact'), {}),
            (('inventory', 'units', 0, 'characters'), True),
            (('inventory', 'units', 0, 'identity'), []),
            (('inventory', 'units', 0, 'required_display'), [None]),
            (('observations',), {}),
            (('observations', 0, 'output', 'requests'), {}),
            (('observations', 0, 'deliveries'), [dict(unit=[])]),
            (('carried_delivery',), [dict(unit='u1', start=0)]),
            (('display_coverage',), [dict(unit='u1', obligation=[])]),
            (('material_objections', 0, 'source_needs'), [dict(depth=[])]),
            (('state',), []),
            (('revision',), -1),
            (('settled',), 'yes'),
            (('blind_context',), dict(field=float('inf'))),
        ]
        for path, value in cases:
            with self.subTest(path=path):
                view = copy.deepcopy(self.view)
                parent = view
                for key in path[:-1]:
                    parent = parent[key]
                parent[path[-1]] = value
                with self.assertRaises(ResearchError) as caught:
                    self.bar.describe_bar_delivery(self.records, self.artifacts, self.assignment,
                        read_session=lambda *args, **kwargs: view)
                self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_capture_descriptor_is_validated_before_completion(self):
        self.unavailable()
        self.capture()
        need = self.request_need()
        for capture in ([], {}, dict(unit=[], identity_resolutions=[]),
                        dict(unit=copy.deepcopy(self.unit), identity_resolutions={})):
            with self.subTest(capture=capture):
                with self.assertRaises(ResearchError) as caught:
                    self.bar.plan_bar_source_completion(self.records, self.artifacts, self.assignment, [need],
                        successor=self.successor, read_session=self.read_session,
                        read_capture=lambda *args, **kwargs: capture, check_eligibility=self.check_eligibility)
                self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_passage_completion_preserves_exact_unread_remainder(self):
        self.deliver(0, 3)
        ledger = self.ledger()
        self.assertEqual(ledger['sources'][0]['delivered_ranges'], [[0, 3]])
        self.assertEqual(ledger['sources'][0]['undelivered_ranges'], [[3, 10]])
        self.assertEqual([ledger['requests'][0][key] for key in
                          ('request_complete', 'request_satisfied', 'whole_source_delivered')], [True, True, False])
        request = dict(id='whole', kind='unit', unit='u1')
        planned = self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment, request,
                                                   read_session=self.read_session)
        self.assertEqual(planned['deliveries'], [dict(unit='u1', ranges=[[3, 10]])])

    def test_whole_unit_plans_internal_holes_without_prefix_assumption(self):
        self.deliver(0, 2, complete=False)
        self.deliver(5, 7, complete=False)
        self.save()
        plan = self.bar.plan_bar_source_request(self.records, self.artifacts, self.assignment,
            dict(id='whole', kind='unit', unit='u1'), read_session=self.read_session)
        self.assertEqual(plan['deliveries'], [dict(unit='u1', ranges=[[2, 5], [7, 10]])])

    def test_terminal_satisfaction_and_whole_source_are_independent(self):
        initial = copy.deepcopy(self.view)
        for outcome, expected in [('delivered', [True, True, False]),
                                  ('already_delivered', [True, True, False]),
                                  ('unavailable', [True, False, False]),
                                  ('settled', [True, False, False]),
                                  ('partial', [False, False, False])]:
            with self.subTest(outcome=outcome):
                self.view = copy.deepcopy(initial)
                if outcome in ('delivered', 'already_delivered'):
                    self.deliver(0, 3)
                    if outcome == 'already_delivered':
                        self.request(dict(id='again', kind='passage', unit='u1', anchor=None, characters=3))
                        self.deliver(request_id='again', status='already_delivered')
                elif outcome == 'partial':
                    self.deliver(0, 1, complete=False)
                elif outcome == 'unavailable':
                    self.deliver(status='unavailable')
                else:
                    self.view['observations'].append(dict(assignment_id='bar', attempt_id='settle',
                        request_digest=digest('settle'), output_digest=digest(dict(requests=[], settled_requests=['passage'])),
                        output=dict(requests=[], settled_requests=['passage']), deliveries=[]))
                row = self.ledger()['requests'][-1]
                self.assertEqual([row[key] for key in
                                  ('request_complete', 'request_satisfied', 'whole_source_delivered')], expected)

    def test_already_delivered_refuses_uncovered_passage(self):
        self.deliver(0, 1, complete=False)
        self.deliver(status='already_delivered')
        with self.assertRaisesRegex(ResearchError, 'coverage'):
            self.ledger()

    def test_full_text_and_display_obligations_are_separate(self):
        self.view['inventory']['units'][0]['required_display'] = ['figure-1']
        self.deliver(0, 10)
        ledger = self.ledger()
        self.assertTrue(ledger['requests'][0]['request_satisfied'])
        self.assertFalse(ledger['sources'][0]['whole_source_delivered'])
        self.view['display_coverage'] = [dict(unit='u1', obligation='figure-1')]
        self.assertTrue(self.ledger()['sources'][0]['whole_source_delivered'])

    def test_source_satisfaction_requires_all_its_requested_body_obligations(self):
        self.deliver(0, 3)
        entry_id = self.ledger()['sources'][0]['entry_id']
        self.request(dict(id='whole', kind='unit', unit='u1'))
        ledger = self.ledger()
        self.assertEqual(len(ledger['sources']), 1)
        source = ledger['sources'][0]
        self.assertEqual(source['entry_id'], entry_id)
        self.assertEqual(source['requested_ranges'], [[0, 10]])
        self.assertFalse(source['request_satisfied'])
        self.assertTrue(ledger['requests'][0]['request_satisfied'])
        self.assertFalse(ledger['requests'][1]['request_satisfied'])
        self.deliver(3, 10, request_id='whole')
        self.assertTrue(self.ledger()['sources'][0]['request_satisfied'])
        self.assertTrue(self.ledger()['sources'][0]['whole_source_delivered'])

    def test_settlement_keeps_independent_authenticated_passage_satisfaction(self):
        self.deliver(0, 3, complete=False)
        output = dict(requests=[], settled_requests=['passage'])
        self.view['observations'].append(dict(assignment_id='bar', attempt_id='settle',
            request_digest=digest('settle'), output_digest=digest(output), output=output, deliveries=[]))
        row = self.ledger()['requests'][0]
        self.assertEqual([row[key] for key in ('request_complete', 'request_satisfied', 'whole_source_delivered')],
                         [True, True, False])

    def test_limit_entry_identity_does_not_depend_on_the_display_handle(self):
        original = self.ledger()['sources'][0]['entry_id']
        self.view['inventory']['units'][0]['handle'] = 'u9'
        observation = self.view['observations'][0]
        observation['output']['requests'][0]['unit'] = 'u9'
        observation['output_digest'] = digest(observation['output'])
        self.assertEqual(self.ledger()['sources'][0]['entry_id'], original)

    def test_delivery_only_completion_uses_same_reviewer_and_slot_for_both_heads(self):
        self.unavailable()
        self.capture()
        for completed in (False, True):
            with self.subTest(completed=completed):
                self.view['completed'] = completed
                plan = self.completion([self.request_need()])
                self.assertEqual(plan['new_evidence'][0]['ranges'], [[0, 10]])
                self.assertEqual(plan['bar_delivery']['sources'][0]['delivered_ranges'], [])
                self.assertEqual(plan['material_objections'], [])
                self.assertNotIn('currency', plan)
        for key in ('reviewer_id', 'author_id', 'dossier_id', 'slot_id'):
            with self.subTest(identity=key):
                original = self.successor[key]
                self.successor[key] = 'other'
                with self.assertRaises(ResearchError):
                    self.completion([self.request_need()])
                self.successor[key] = original

    def test_all_three_origins_authenticate_exact_bindings(self):
        self.unavailable()
        self.capture()
        for origin in ('request', 'delivery_limit'):
            need = self.request_need(origin)
            self.assertEqual(self.completion([need])['needs'], [need])
            for key in need['binding']:
                with self.subTest(origin=origin, forged=key):
                    forged = copy.deepcopy(need)
                    forged['binding'][key] = 'forged'
                    with self.assertRaises(ResearchError):
                        self.completion([forged])
        self.objection()
        need = dict(origin='objection', binding=dict(assignment_id='bar', objection_id='historic', material_version='m1'),
                    version_id='paper:v1', depth='fulltext')
        self.assertEqual(self.completion([need])['needs'], [need])
        need['binding']['material_version'] = 'forged'
        with self.assertRaises(ResearchError):
            self.completion([need])

    def test_acquisition_does_not_grant_credit_or_retire_an_objection(self):
        self.unavailable()
        self.objection()
        before = self.ledger()
        self.capture()
        plan = self.completion([self.request_need()])
        self.assertEqual(self.ledger(), before)
        self.assertEqual(plan['material_objections'][0]['material_version'], 'm1')
        self.assertFalse(plan['bar_delivery']['requests'][0]['request_satisfied'])

    def test_completion_does_not_transfer_coverage_to_an_unbound_capture(self):
        self.deliver(0, 3)
        self.capture()
        self.records['captures'][('paper:v1', 'fulltext')]['unit']['identity']['source_id'] = 'different-capture'
        plan = self.completion([self.request_need()])
        self.assertEqual(plan['new_evidence'][0]['ranges'], [[0, 10]])

    def test_objection_origin_requires_the_authenticated_original_assignment(self):
        self.unavailable()
        prior = self.objection()
        prior.pop('assignment_id')
        self.capture()
        need = dict(origin='objection', binding=dict(assignment_id='bar', objection_id='historic', material_version='m1'),
                    version_id='paper:v1', depth='fulltext')
        with self.assertRaises(ResearchError):
            self.completion([need])
        prior['assignment_id'] = 'original-bar'
        with self.assertRaises(ResearchError):
            self.completion([need])
        need['binding']['assignment_id'] = 'original-bar'
        self.assertEqual(self.completion([need])['needs'], [need])

    def test_unresolved_citation_needs_authenticated_exact_identity_resolution(self):
        self.unavailable()
        self.view['observations'][0]['output']['requests'][0]['version_id'] = None
        self.view['observations'][0]['output_digest'] = digest(self.view['observations'][0]['output'])
        self.capture()
        need = self.request_need()
        with self.assertRaises(ResearchError):
            self.completion([need])
        self.records['captures'][('paper:v1', 'fulltext')]['identity_resolutions'] = [dict(
            request_uid=need['binding']['request_uid'], citation='Exact paper', version_id='paper:v1')]
        self.assertEqual(self.completion([need])['new_evidence'][0]['ranges'], [[0, 10]])

    def test_completion_refuses_no_new_material_or_unsettled_or_competing_head(self):
        self.deliver(0, 10)
        self.capture()
        with self.assertRaises(ResearchError):
            self.completion([self.request_need()])
        self.unavailable()
        for key, value in [('settled', False), ('head_assignment_id', 'other'),
                           ('successor_assignment_id', 'competing')]:
            with self.subTest(key=key):
                original = self.view[key]
                self.view[key] = value
                with self.assertRaises(ResearchError):
                    self.completion([self.request_need()])
                self.view[key] = original

    def test_historical_completion_authenticates_at_admission_after_later_successor(self):
        self.unavailable()
        self.capture()
        manifest = self.completion([self.request_need()])
        later = copy.deepcopy(self.view)
        later.update(revision=8, head_assignment_id='later', successor_assignment_id='later')
        self.records['sessions'][8] = self.artifacts.json(later)
        self.assertTrue(self.bar.authenticate_bar_source_completion(self.records, self.artifacts,
            self.successor, manifest, read_session=self.read_session, read_capture=self.read_capture,
            check_eligibility=self.check_eligibility))
        self.view = later
        with self.assertRaises(ResearchError):
            self.completion([manifest['needs'][0]])

    def test_only_evidenced_resolution_retires_the_exact_material_version(self):
        prior = self.objection()
        for status, retired in [('resolved', True), ('continuing', False), ('contested', False)]:
            with self.subTest(status=status):
                finding = dict(id='historic', status=status, reason='The delivered proof establishes this finding.',
                               evidence=['new-proof'])
                response = dict(id='historic', claim='The claimed standard lacks verification.',
                    reason='The supplied proof does not settle the objection.', evidence=['new-proof'],
                    resolution_condition='Supply a check.')
                output = dict(value=dict(objection_findings=[finding]),
                              objections=[] if retired else [response])
                result = self.bar.reassess_bar_objections([prior], output, validate_evidence=self.validate_evidence)
                self.assertEqual(result, [dict(prior, finding=finding, retired=retired)])
                self.assertEqual(result[0]['assignment_id'], 'bar')
                self.assertEqual(result[0]['material_version'], 'm1')
                self.assertEqual(result[0]['source_needs'], [dict(version_id='paper:v1', depth='fulltext')])
                self.assertNotIn('finding', prior)
                self.assertNotIn('material_version', response)
                self.assertNotIn('source_needs', response)
                if not retired:
                    for key in ('claim', 'resolution_condition'):
                        original = response[key]
                        response[key] = 'A different obligation.'
                        with self.assertRaises(ResearchError):
                            self.bar.reassess_bar_objections([prior], output,
                                                            validate_evidence=self.validate_evidence)
                        response[key] = original
                output['value']['objection_findings'][0]['evidence'] = []
                with self.assertRaises(ResearchError):
                    self.bar.reassess_bar_objections([prior], output, validate_evidence=self.validate_evidence)
        with self.assertRaises(ResearchError):
            self.bar.reassess_bar_objections([prior], dict(value=dict(objection_findings=[]), objections=[]),
                                             validate_evidence=self.validate_evidence)
        self.assertEqual(self.bar.reassess_bar_objections([], dict(value=dict(objection_findings=[]), objections=[]),
            validate_evidence=self.validate_evidence), [])

    def test_delivery_only_completion_accepts_a_new_five_field_objection(self):
        self.unavailable()
        self.capture()
        plan = self.completion([self.request_need()])
        self.assertEqual(plan['material_objections'], [])
        response = dict(id='new', claim='The delivered comparator proof has a gap.',
            reason='The last inference lacks a justification.', evidence=['new-proof'],
            resolution_condition='Justify the last inference.')
        output = dict(value=dict(objection_findings=[]), objections=[response])
        original = copy.deepcopy(output)
        self.assertEqual(self.bar.reassess_bar_objections(plan['material_objections'], output,
            validate_evidence=self.validate_evidence), [])
        self.assertEqual(output, original)

    def test_reassessment_rejects_malformed_response_objections_with_structured_errors(self):
        response = dict(id='new', claim='The proof has a gap.', reason='An inference is unjustified.',
                        evidence=['new-proof'], resolution_condition='Justify the inference.')
        cases = [None, {}, [None], [[]], [{}], [response, dict(response)]]
        for key in response:
            cases.append([{field: value for field, value in response.items() if field != key}])
        for key in ('id', 'claim', 'reason', 'resolution_condition'):
            for value in (None, [], '', ' '):
                cases.append([dict(response, **{key: value})])
        for value in (None, {}, 'new-proof'):
            cases.append([dict(response, evidence=value)])
        for key, value in (('material_version', 'forged'), ('source_needs', []), ('extra', True)):
            cases.append([dict(response, **{key: value})])
        for rows in cases:
            with self.subTest(objections=rows):
                output = dict(value=dict(objection_findings=[]), objections=rows)
                with self.assertRaises(ResearchError) as caught:
                    self.bar.reassess_bar_objections([], output, validate_evidence=self.validate_evidence)
                self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def test_reassessment_still_requires_historical_lineage_metadata(self):
        prior = self.objection()
        finding = dict(id='historic', status='resolved', reason='The proof resolves the objection.',
                       evidence=['new-proof'])
        output = dict(value=dict(objection_findings=[finding]), objections=[])
        for key in ('material_version', 'source_needs'):
            with self.subTest(missing=key):
                malformed = {field: value for field, value in prior.items() if field != key}
                with self.assertRaises(ResearchError) as caught:
                    self.bar.reassess_bar_objections([malformed], output, validate_evidence=self.validate_evidence)
                self.assertEqual(caught.exception.code, 'review_bar_delivery_invalid')

    def validate_evidence(self, evidence):
        if evidence != ['new-proof']:
            raise ResearchError('test_evidence_invalid', 'The finding lacks authenticated current evidence.')

    def test_blind_packet_and_result_projection_preserve_recorded_standard(self):
        self.unavailable()
        prior = self.objection()
        self.view['standard'] = dict(field_standard='An independently checked proof is required.')
        self.view['completed'] = True
        self.view['statement'] = 'Do not deliver the statement.'
        self.view['candidate'] = dict(title='Do not deliver candidate evaluation.')
        self.capture()
        plan = self.completion([self.request_need()])
        carry = dict(protocol='review-session-carry-v1', predecessor_assignment_id='bar')

        def authenticate_carry(records, artifacts, assignment, manifest):
            if manifest != carry or assignment != self.successor:
                raise ResearchError('test_carry_invalid', 'The carry binding changed.')

        packet = self.bar.build_bar_source_completion_packet(self.records, self.artifacts, self.successor,
            plan, carry, authenticate_carry=authenticate_carry, read_session=self.read_session,
            read_capture=self.read_capture, check_eligibility=self.check_eligibility)
        self.assertNotIn('statement', json.dumps(packet))
        self.assertNotIn('candidate', json.dumps(packet))
        projected = self.bar.project_bar_delivery_limits(self.records, self.artifacts, [self.assignment],
                                                        read_session=self.read_session)
        self.assertEqual(projected[0]['bar_standard'], self.view['standard'])
        self.assertEqual(projected[0]['material_objections'], [prior])
        self.assertFalse(projected[0]['bar_delivery_limits']['sources'][0]['whole_source_delivered'])
        self.view['standard'] = None
        self.view['last_recorded_bar_assignment_id'] = None
        self.save()
        self.assertEqual(self.bar.project_bar_delivery_limits(self.records, self.artifacts, [self.assignment],
                         read_session=self.read_session), [])

    def test_packet_rejects_a_changed_completion_manifest_and_refused_carry(self):
        self.unavailable()
        self.capture()
        plan = self.completion([self.request_need()])
        carry = dict(protocol='review-session-carry-v1', predecessor_assignment_id='bar')
        forged = copy.deepcopy(plan)
        forged['new_evidence'][0]['ranges'] = [[0, 1]]
        with self.assertRaises(ResearchError):
            self.bar.build_bar_source_completion_packet(self.records, self.artifacts, self.successor,
                forged, carry, authenticate_carry=lambda *args: True, read_session=self.read_session,
                read_capture=self.read_capture, check_eligibility=self.check_eligibility)
        with self.assertRaises(ResearchError):
            self.bar.build_bar_source_completion_packet(self.records, self.artifacts, self.successor,
                plan, carry, authenticate_carry=lambda *args: False, read_session=self.read_session,
                read_capture=self.read_capture, check_eligibility=self.check_eligibility)

    def test_refused_eligibility_or_evidence_hook_never_grants_credit(self):
        self.unavailable()
        self.capture()
        need = self.request_need()
        with self.assertRaises(ResearchError):
            self.bar.plan_bar_source_completion(self.records, self.artifacts, self.assignment, [need],
                successor=self.successor, read_session=self.read_session, read_capture=self.read_capture,
                check_eligibility=lambda *args, **kwargs: False)
        prior = self.objection()
        output = dict(value=dict(objection_findings=[dict(id='historic', status='resolved',
                      reason='A finding with refused evidence.', evidence=['forged'])]), objections=[])
        with self.assertRaises(ResearchError):
            self.bar.reassess_bar_objections([prior], output, validate_evidence=lambda evidence: False)

    def test_unfinished_completion_projects_the_last_recorded_bar(self):
        self.unavailable()
        self.view.update(standard=dict(field_standard='The recorded standard.'), completed=True)
        self.save()
        self.records['review_assignment']['completion'] = self.successor
        unfinished = copy.deepcopy(self.view)
        unfinished.update(assignment_id='completion', completed=False, standard=None,
                          last_recorded_bar_assignment_id='bar')
        reference = self.artifacts.json(unfinished)

        def read_session(records, artifacts, assignment, *, at_revision=None):
            if assignment['id'] == 'completion':
                return json.loads(artifacts.read(reference))
            return self.read_session(records, artifacts, assignment, at_revision=at_revision)

        projected = self.bar.project_bar_delivery_limits(self.records, self.artifacts, [self.successor],
                                                        read_session=read_session)
        self.assertEqual(projected[0]['assignment_id'], 'bar')
        self.assertEqual(projected[0]['bar_standard'], dict(field_standard='The recorded standard.'))
        self.assertFalse(projected[0]['bar_delivery_limits']['requests'][0]['request_satisfied'])
        self.capture()
        unfinished.update(head_assignment_id='completion', revision=8)
        reference = self.artifacts.json(unfinished)
        ledger = self.bar.describe_bar_delivery(self.records, self.artifacts, self.successor, read_session=read_session)
        need = dict(origin='request', binding=dict(assignment_id='bar', attempt_id='a1',
            ledger_digest=digest(ledger), request_uid=ledger['requests'][0]['request_uid']),
            version_id='paper:v1', depth='fulltext')
        plan = self.bar.plan_bar_source_completion(self.records, self.artifacts, self.successor, [need],
            successor=dict(self.successor, id='next-completion'), read_session=read_session,
            read_capture=self.read_capture, check_eligibility=self.check_eligibility)
        self.assertEqual(plan['prior_bar_standard'], dict(field_standard='The recorded standard.'))

    def test_result_projection_refuses_a_standard_from_another_slot(self):
        self.unavailable()
        self.view.update(last_recorded_bar_assignment_id='foreign-bar')
        foreign = dict(self.assignment, id='foreign-bar', slot_id='bar:other')
        self.records['review_assignment']['foreign-bar'] = foreign
        other_view = dict(self.view, assignment_id='foreign-bar', completed=True,
                          standard=dict(field_standard='A different bar standard.'))
        reference = self.artifacts.json(other_view)
        self.save()

        def read_session(records, artifacts, assignment, *, at_revision=None):
            if assignment['id'] == 'foreign-bar':
                return json.loads(artifacts.read(reference))
            return self.read_session(records, artifacts, assignment, at_revision=at_revision)

        with self.assertRaises(ResearchError):
            self.bar.project_bar_delivery_limits(self.records, self.artifacts, [self.assignment],
                                                read_session=read_session)


if __name__ == '__main__':
    unittest.main()
