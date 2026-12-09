"""Small FR-203 refresh cases, with an explicit authenticated-state adapter."""

from __future__ import annotations

import copy
import importlib.util
import unittest

from research_harness.artifacts import describe_artifact
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from research_harness.problem_openness import serialize_record


class MemoryArtifacts:
    def __init__(self):
        self.bodies = {}

    def put(self, body, media_type='application/json'):
        reference = describe_artifact(body, media_type)
        self.bodies[reference['sha256']] = body
        return reference

    def read(self, reference):
        return self.bodies[reference['sha256']]


class AuthenticatedRecords:
    """Immutable revision fixtures stand in for T203's protocol authentication."""

    def __init__(self):
        self.sessions = {}
        self.contexts = {}
        self.current = {}

    def authenticate_carry_state(self, artifacts, predecessor, *, revision):
        return copy.deepcopy(self.sessions[predecessor, revision])

    def read_carry_context(self, artifacts, predecessor, *, revision=None):
        return copy.deepcopy(self.current if revision is None else self.contexts[predecessor, revision])


class CarryFixture(unittest.TestCase):
    def setUp(self):
        for name in ('review_session_carry_v1', 'review_result_refresh_v1'):
            self.assertIsNotNone(importlib.util.find_spec('research_harness.' + name),
                                 'FR-203 requires the prospective ' + name + ' helper')
        from research_harness import review_session_carry_v1, review_result_refresh_v1
        self.carry = review_session_carry_v1
        self.refresh = review_result_refresh_v1
        self.artifacts = MemoryArtifacts()
        self.records = AuthenticatedRecords()
        self.old = self.inventory([
            self.unit('full', 'abcd'), self.unit('part', 'abcdef'),
            self.unit('unread', 'xyz', phase='bulk'), self.unit('value', 'old'),
            self.unit('removed', 'bye', phase='bulk')])
        self.new = self.inventory([
            self.unit('full', 'abcd'), self.unit('part', 'abcdef'),
            self.unit('unread', 'xyz', phase='bulk'), self.unit('value', 'new')])
        self.identity = dict(subject={'problem_id': 'p'}, role='result', reviewer_id=' Reviewer A ',
                             author_id='author', slot_id='result-a-1')
        self.successor = dict(self.identity, id='new')
        self.plan = dict(route_class=dict(adapter='openai_responses_v1', model='fixture', effort=None),
                         limits=dict(output_tokens=dict(value=100)),
                         targets=[dict(handle='t2', key='criterion', meaning='meaning-v1')],
                         allocation=dict(notes=1000, targets=[dict(handle='t2', excerpts=2000)]),
                         carry=dict(transition_protocol='result-review-refresh-v1', admission_revision=10,
                                    predecessor_assignment_id='old', successor=self.successor,
                                    previous_currency='c1', currency='c2'))
        request = dict(id='wanted', kind='unit', unit='unread')
        turn = self.turn('old', [('full', 0, 4), ('part', 0, 2)], requests=[request])
        excerpt = dict(handle='e1', unit='full', start=1, end=3, text='bc',
                       targets=['t1'], status='verified', assignment_id='old', attempt_id='attempt-old')
        state = dict(turns=[turn], excerpts=[excerpt],
                     notes=[dict(text='Earlier notes.', currency='c1')],
                     requests=[dict(assignment_id='old', attempt_id='attempt-old', request=request,
                                    unit='unread', intervals=[[0, 3]], processing_status='pending',
                                    settlement_provenance=None)],
                     interim_objections=[dict(id='interim:old:1:o', material_version='mv1')])
        self.snapshot = dict(assignment=dict(self.identity, id='old'), inventory=self.old,
                             plan=dict(targets=[dict(handle='t1', key='criterion', meaning='meaning-v1')]),
                             state=state, state_digest=digest(state), currency='c1', completed=False)
        self.install('old', 10, self.snapshot, 'c2')

    def unit(self, key, text, phase='core', **fields):
        reference = self.artifacts.put(text.encode('utf-8'), 'text/plain')
        return dict(handle=key, key=key, identity={'record_id': key}, artifact=reference,
                    sha256=reference['sha256'], characters=len(text), representation='text',
                    phase=phase, required=True, **fields)

    def inventory(self, units, **fields):
        return dict(units=units, problem_evidence_digest=digest([row['sha256'] for row in units]), **fields)

    def turn(self, identifier, ranges, requests=(), acceptance='accepted'):
        deliveries = [dict(unit=unit, start=start, end=end) for unit, start, end in ranges]
        request = self.artifacts.put(serialize_record(dict(deliveries=deliveries)))
        output = self.artifacts.put(serialize_record(dict(stage='objections', notes='Earlier notes.',
                                                         requests=list(requests))))
        packet = self.artifacts.put(serialize_record(dict(assignment_id=identifier)))
        assignment = dict(self.identity, id=identifier, protocol='exactory-independent-review-sources-v5',
                          packet_digest=packet['sha256'], inventory_digest=digest(self.old),
                          plan_digest='old-plan', state_digest='old-state')
        attempt = dict(id='attempt-' + identifier, assignment_id=identifier,
                       request_digest=request['sha256'], output_digest=output['sha256'])
        return dict(assignment=assignment, attempt=attempt, packet=packet, request=request, output=output,
                    packet_digest=packet['sha256'], inventory_digest=digest(self.old),
                    plan_digest='old-plan', state_digest='old-state', deliveries=deliveries,
                    acceptance=acceptance)

    def install(self, identifier, revision, snapshot, currency):
        self.records.sessions[identifier, revision] = copy.deepcopy(snapshot)
        context = dict(revision=revision, head_assignment_id=identifier, currency=currency,
                       settled=True, route_eligible=True, context_eligible=True, successor_assignment_id=None)
        self.records.contexts[identifier, revision] = context
        self.records.current = copy.deepcopy(context)

    def save_snapshot(self):
        self.snapshot['state_digest'] = digest(self.snapshot['state'])
        self.records.sessions['old', 10] = copy.deepcopy(self.snapshot)

    def bound_assignment(self, inventory=None, plan=None):
        inventory = self.new if inventory is None else inventory
        plan = self.plan if plan is None else plan
        return dict(plan['carry']['successor'], session_chain=dict(
            inventory=self.artifacts.put(serialize_record(inventory))), capacity_plan=dict(
                digest=digest(plan), artifact=self.artifacts.put(serialize_record(plan))))

    def prepare(self):
        return self.refresh.prepare_result_refresh(self.records, self.artifacts, 'old', self.new, self.plan)

    def noncanonical_json_cases(self):
        circular_list = []
        circular_list.append(circular_list)
        circular_dict = {}
        circular_dict['self'] = circular_dict
        return (
            ('set', {'bad', 'set'}, 'unsupported_type'),
            ('tuple', ('bad',), 'unsupported_type'),
            ('object', object(), 'unsupported_type'),
            ('nan', float('nan'), 'nonfinite_float'),
            ('infinity', float('inf'), 'nonfinite_float'),
            ('negative_infinity', -float('inf'), 'nonfinite_float'),
            ('bytes', b'bad', 'unsupported_type'),
            ('integer_key', {1: 'bad'}, 'non_string_key'),
            ('boolean_key', {False: 'bad'}, 'non_string_key'),
            ('surrogate', '\ud800', 'invalid_unicode'),
            ('surrogate_key', {'\udfff': 'bad'}, 'invalid_unicode'),
            ('circular_list', circular_list, 'circular_reference'),
            ('circular_dict', circular_dict, 'circular_reference'),
        )

    def assert_json_refused(self, operation, cause):
        with self.assertRaises(ResearchError) as caught:
            operation()
        self.assertEqual(caught.exception.code, 'review_carry_unverified')
        self.assertIsInstance(caught.exception.details['reason'], str)
        self.assertEqual(caught.exception.details['json_reason'], cause)

    def install_structural_rows(self):
        text = '{"rows":[{"v":"é"},{"v":"é"}]}'
        self.old = self.inventory([self.unit('frame', text)], structural_occurrences=[
            dict(unit='frame', path=['rows', index], stable_key='row%d' % index,
                 source_identity={'record_id': 'row%d' % index, 'version_id': 'v1'})
            for index in range(2)])
        self.new = self.inventory([
            self.unit('row%d' % index, '{"v":"é"}', source_identity={
                'record_id': 'row%d' % index, 'version_id': 'v1'}) for index in range(2)],
            carry_mappings=[dict(old_unit='frame', new_unit='row%d' % index, old_path=['rows', index])
                            for index in range(2)])
        turn = self.turn('old', [('frame', 9, 18), ('frame', 19, 23)])
        turn['assignment']['protocol'] = 'exactory-independent-review-sources-v4'
        self.snapshot.update(inventory=self.old)
        self.snapshot['state'].update(turns=[turn], excerpts=[], requests=[])
        self.save_snapshot()

    def replace_request(self, request, protocol='exactory-independent-review-sources-v4', **fields):
        turn = self.snapshot['state']['turns'][0]
        turn['assignment']['protocol'] = protocol
        turn['output'] = self.artifacts.put(serialize_record(dict(stage='request', requests=[request])))
        turn['attempt']['output_digest'] = turn['output']['sha256']
        self.snapshot['state']['requests'][0].update(request=request, **fields)
        self.save_snapshot()

    def second_refresh(self, state, inventory):
        snapshot = dict(assignment=copy.deepcopy(self.successor), inventory=self.new,
                        plan=copy.deepcopy(self.plan), currency='c2', completed=False,
                        state=state, state_digest=digest(state))
        self.install('new', 20, snapshot, 'c3')
        plan = copy.deepcopy(self.plan)
        plan['carry'].update(admission_revision=20, predecessor_assignment_id='new',
                             successor=dict(self.successor, id='newer'), previous_currency='c2', currency='c3')
        return self.refresh.prepare_result_refresh(self.records, self.artifacts, 'new', inventory, plan)


class ResultRefreshTests(CarryFixture):
    def test_predecessor_target_keys_refuse_noncanonical_json_before_hashing(self):
        for name, value, cause in self.noncanonical_json_cases():
            for nested in (False, True):
                snapshot = copy.deepcopy(self.snapshot)
                snapshot['plan']['targets'][0]['key'] = {'nested': [value]} if nested else value
                self.records.sessions['old', 10] = snapshot
                operations = (
                    self.prepare,
                    lambda: self.carry.plan_carried_material(
                        self.records, self.artifacts, 'old', self.new, self.plan),
                )
                for index, operation in enumerate(operations):
                    with self.subTest(value=name, nested=nested, entry=index):
                        self.assert_json_refused(operation, cause)

    def test_refresh_authentication_refuses_noncanonical_payloads(self):
        prepared = self.prepare()
        assignment = self.bound_assignment()
        for name, value, cause in self.noncanonical_json_cases():
            for field in ('delta', 'remaining', 'initial_state'):
                changed = copy.deepcopy(prepared)
                changed[field]['extra'] = {'nested': [value]}
                for operation in (self.refresh.authenticate_result_refresh, self.refresh.recheck_result_refresh):
                    with self.subTest(value=name, field=field, entry=operation.__name__):
                        self.assert_json_refused(
                            lambda: operation(self.records, self.artifacts, assignment, changed), cause)

    def test_refresh_admission_refuses_noncanonical_context(self):
        context = copy.deepcopy(self.records.current)
        for name, value, cause in self.noncanonical_json_cases():
            self.records.current = dict(context, currency={'nested': [value]})
            with self.subTest(value=name):
                self.assert_json_refused(self.prepare, cause)

    def test_unread_unchanged_material_and_request_remain_after_objection(self):
        prepared = self.prepare()
        remaining = prepared['remaining']
        self.assertEqual(remaining['required'], [
            dict(unit='part', representation='text', intervals=[[2, 6]], phase='core'),
            dict(unit='unread', representation='text', intervals=[[0, 3]], phase='bulk'),
            dict(unit='value', representation='text', intervals=[[0, 3]], phase='core')])
        self.assertEqual([row['kind'] for row in remaining['schedule']],
                         ['refresh_delta', 'required', 'required', 'objection', 'request', 'required', 'final'])
        self.assertEqual(remaining['requests'][0]['remaining_intervals'], [[0, 3]])
        self.assertEqual(prepared['carry']['turns'][0]['scope'], 'whole')
        self.assertEqual(prepared['initial_state']['interim_objections'][0]['material_version'], 'mv1')
        with self.assertRaises(ResearchError):
            self.refresh.require_final_admission(self.new, prepared['carry'], prepared['initial_state'])

    def test_completed_predecessor_is_historical_and_still_needs_new_objection(self):
        self.snapshot['completed'] = True
        self.snapshot['state']['final_assessment'] = {'verdict': 'old verdict'}
        self.save_snapshot()
        prepared = self.prepare()
        self.assertFalse(prepared['initial_state']['objection_accepted'])
        self.assertEqual(prepared['initial_state']['historical_final'], {'verdict': 'old verdict'})

    def test_removed_target_and_changed_passage_need_explicit_dispositions(self):
        self.plan['targets'] = []
        request = dict(id='passage', kind='passage', unit='value', start=0, end=2)
        turn = self.snapshot['state']['turns'][0]
        output = self.artifacts.put(serialize_record(dict(stage='objections', requests=[request])))
        turn['output'] = output
        turn['attempt']['output_digest'] = output['sha256']
        self.snapshot['state']['requests'] = [dict(assignment_id='old', attempt_id='attempt-old',
            request=request, unit='value', intervals=[[0, 2]], processing_status='pending',
            settlement_provenance=None)]
        self.save_snapshot()
        prepared = self.prepare()
        self.assertEqual(prepared['carry']['target_handle_map'][0]['status'], 'historical_only')
        self.assertEqual(prepared['carry']['excerpt_map'][0]['status'], 'historical_only')
        self.assertEqual(prepared['remaining']['requests'][0]['status'], 'needs_disposition')
        self.assertIn('changed', prepared['carry']['request_dispositions'][0]['reason'])
        state = copy.deepcopy(prepared['initial_state'])
        state.update(deliveries=[dict(unit=row['handle'], start=0, end=row['characters'])
                                 for row in self.new['units']],
                     refresh_delta_delivered=True, objection_accepted=True,
                     required_display_satisfied=True, final_targets_complete=True)
        with self.assertRaises(ResearchError) as caught:
            self.refresh.require_final_admission(self.new, prepared['carry'], state)
        self.assertEqual(caught.exception.details['reason'], 'pending_request_or_disposition')

    def test_origin_request_ids_remain_reserved_against_conflicting_reuse(self):
        request = dict(id='wanted', kind='unit', unit='value')
        turn = self.turn('next', [], requests=[request])
        self.snapshot['state']['turns'].append(turn)
        self.snapshot['state']['requests'].append(dict(assignment_id='next', attempt_id='attempt-next',
            request=request, unit='value', intervals=[[0, 3]], processing_status='pending', settlement_provenance=None))
        self.save_snapshot()
        with self.assertRaises(ResearchError):
            self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)

    def test_missing_and_unknown_transition_protocols_refuse_without_inference(self):
        for protocol in (None, 'unknown', 'result-review-restart-v1'):
            with self.subTest(protocol=protocol):
                plan = copy.deepcopy(self.plan)
                if protocol is None:
                    plan['carry'].pop('transition_protocol')
                else:
                    plan['carry']['transition_protocol'] = protocol
                with self.assertRaises(ResearchError):
                    self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, plan)

    def test_commit_rechecks_head_currency_state_and_settled_invocation(self):
        prepared = self.prepare()
        assignment = self.bound_assignment()
        original = copy.deepcopy(self.records.current)
        for key, value in (('head_assignment_id', 'competitor'), ('currency', 'c3'),
                           ('settled', False), ('successor_assignment_id', 'competitor')):
            with self.subTest(key=key):
                self.records.current = dict(original, **{key: value})
                with self.assertRaises(ResearchError):
                    self.refresh.recheck_result_refresh(self.records, self.artifacts, assignment, prepared)
        self.records.current = original
        self.refresh.recheck_result_refresh(self.records, self.artifacts, assignment, prepared)
        changed = copy.deepcopy(self.snapshot)
        changed['state']['interim_objections'].append(dict(id='later', material_version='mv2'))
        changed['state_digest'] = digest(changed['state'])
        self.records.sessions['old', 11] = changed
        self.records.current['revision'] = 11
        with self.assertRaises(ResearchError) as caught:
            self.refresh.recheck_result_refresh(self.records, self.artifacts, assignment, prepared)
        self.assertEqual(caught.exception.details['reason'], 'predecessor_state_changed')

    def test_common_bar_carry_has_no_currency_but_result_refresh_requires_change(self):
        self.plan['carry']['transition_protocol'] = 'bar-source-completion-v1'
        self.plan['carry'].pop('previous_currency')
        self.plan['carry'].pop('currency')
        self.snapshot.pop('currency')
        self.snapshot['assignment']['role'] = 'bar'
        self.plan['carry']['successor']['role'] = 'bar'
        self.snapshot['state']['turns'][0]['assignment']['role'] = 'bar'
        self.save_snapshot()
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        self.carry.authenticate_carried_material(self.records, self.artifacts, self.bound_assignment(), manifest)
        self.records.current.update(head_assignment_id='later', currency='unrelated')
        self.carry.authenticate_carried_material(self.records, self.artifacts, self.bound_assignment(), manifest)
        self.snapshot.update(currency='c2')
        self.snapshot['assignment']['role'] = 'result'
        self.plan['carry']['successor']['role'] = 'result'
        self.snapshot['state']['turns'][0]['assignment']['role'] = 'result'
        self.save_snapshot()
        self.records.current.update(head_assignment_id='old', currency='c2')
        self.plan['carry'].update(transition_protocol='result-review-refresh-v1', previous_currency='c2', currency='c2')
        with self.assertRaises(ResearchError) as caught:
            self.prepare()
        self.assertEqual(caught.exception.details['reason'], 'result_currency_unchanged')

    def test_admission_refuses_identity_head_currency_and_unsettled_mismatches(self):
        for field in ('reviewer_id', 'author_id', 'slot_id', 'subject'):
            with self.subTest(identity=field):
                plan = copy.deepcopy(self.plan)
                plan['carry']['successor'][field] = 'different'
                with self.assertRaises(ResearchError):
                    self.refresh.prepare_result_refresh(self.records, self.artifacts, 'old', self.new, plan)
        original = copy.deepcopy(self.records.current)
        for field, value in (('head_assignment_id', 'different'), ('currency', 'different'), ('settled', False),
                             ('route_eligible', False), ('context_eligible', False),
                             ('successor_assignment_id', 'different')):
            with self.subTest(context=field):
                self.records.current = dict(original, **{field: value})
                with self.assertRaises(ResearchError):
                    self.prepare()
        self.records.current = original
        self.plan['carry']['previous_currency'] = 'forged'
        with self.assertRaises(ResearchError):
            self.prepare()

    def test_historical_authentication_survives_two_refreshes(self):
        first = self.prepare()
        first_assignment = self.bound_assignment()
        snapshot = copy.deepcopy(self.snapshot)
        snapshot.update(assignment=copy.deepcopy(self.successor), inventory=self.new,
                        plan=copy.deepcopy(self.plan), currency='c2', state=copy.deepcopy(first['initial_state']))
        snapshot['state']['turns'] = []
        snapshot['state_digest'] = digest(snapshot['state'])
        self.install('new', 20, snapshot, 'c3')
        second_plan = copy.deepcopy(self.plan)
        second_plan['carry'].update(admission_revision=20, predecessor_assignment_id='new',
                                    successor=dict(self.successor, id='newer'), previous_currency='c2', currency='c3')
        second = self.refresh.prepare_result_refresh(self.records, self.artifacts, 'new', self.new, second_plan)
        self.assertEqual(second['carry']['counts']['physical_characters'], 6)
        second_assignment = self.bound_assignment(plan=second_plan)
        self.records.current.update(head_assignment_id='newer', currency='c4', successor_assignment_id='later')
        self.refresh.authenticate_result_refresh(self.records, self.artifacts, first_assignment, first)
        self.refresh.authenticate_result_refresh(self.records, self.artifacts, second_assignment, second)

    def test_historical_objections_and_excerpts_survive_when_no_body_can_carry(self):
        self.new = self.inventory([self.unit(row['key'], 'changed-' + row['key'], phase=row['phase'])
                                   for row in self.new['units']])
        first = self.prepare()
        self.assertEqual(first['carry']['turns'], [])
        snapshot = dict(assignment=copy.deepcopy(self.successor), inventory=self.new,
                        plan=copy.deepcopy(self.plan), currency='c2', completed=False,
                        state=copy.deepcopy(first['initial_state']))
        snapshot['state_digest'] = digest(snapshot['state'])
        self.install('new', 20, snapshot, 'c3')
        plan = copy.deepcopy(self.plan)
        plan['carry'].update(admission_revision=20, predecessor_assignment_id='new',
                             successor=dict(self.successor, id='newer'), previous_currency='c2', currency='c3')
        second = self.refresh.prepare_result_refresh(self.records, self.artifacts, 'new', self.new, plan)
        self.assertEqual(second['initial_state']['interim_objections'], first['initial_state']['interim_objections'])
        self.assertEqual(second['initial_state']['historical_excerpt_map'], first['initial_state']['historical_excerpt_map'])

    def test_manifest_tampering_refuses_identity_origins_representation_source_and_ranges(self):
        prepared = self.prepare()
        assignment = self.bound_assignment()
        for key in ('reviewer_id', 'author_id', 'slot_id', 'subject'):
            with self.subTest(identity=key):
                changed = copy.deepcopy(assignment)
                changed[key] = 'forged'
                with self.assertRaises(ResearchError):
                    self.carry.authenticate_carried_material(self.records, self.artifacts, changed, prepared['carry'])
        mutations = [
            ('predecessor_assignment_id', 'forged'), ('predecessor_state_digest', 'forged'),
            ('inventory_digest', 'forged'), ('plan_digest', 'forged')]
        for key, value in mutations:
            with self.subTest(binding=key):
                manifest = copy.deepcopy(prepared['carry'])
                manifest[key] = value
                with self.assertRaises(ResearchError):
                    self.carry.authenticate_carried_material(self.records, self.artifacts, assignment, manifest)
        for key in ('assignment_id', 'attempt_id', 'request_digest', 'output_digest'):
            with self.subTest(turn=key):
                manifest = copy.deepcopy(prepared['carry'])
                manifest['turns'][0][key] = 'forged'
                with self.assertRaises(ResearchError):
                    self.carry.authenticate_carried_material(self.records, self.artifacts, assignment, manifest)
        for field, value in (('new_end', 999), ('source_identity', {'version_id': 'other'}),
                             ('new_body', {'representation': 'pdf'}), ('old_path', ['wrong'])):
            with self.subTest(range=field):
                manifest = copy.deepcopy(prepared['carry'])
                manifest['turns'][0]['ranges'][0][field] = value
                with self.assertRaises(ResearchError):
                    self.carry.authenticate_carried_material(self.records, self.artifacts, assignment, manifest)


    def test_v4_structural_occurrences_require_complete_child_coverage(self):
        self.install_structural_rows()
        text = '{"rows":[{"v":"é"},{"v":"é"}]}'
        # Canonical spans are [9, 18) and [19, 28), measured in decoded characters.
        self.assertEqual(text[9:18], '{"v":"é"}')
        self.assertEqual(text[19:28], '{"v":"é"}')
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        ranges = manifest['turns'][0]['ranges']
        self.assertEqual([(row['new_unit'], row['old_start'], row['old_end'], row['new_start'], row['new_end'])
                          for row in ranges], [('row0', 9, 18, 0, 9)])
        self.assertEqual(manifest['turns'][0]['scope'], 'partial')
        self.assertEqual(manifest['counts']['physical_characters'], 9)
        for key, value in (('old_path', ['rows', 1]), ('old_start', 10),
                           ('old_body', {'sha256': 'forged'})):
            with self.subTest(key=key):
                changed = copy.deepcopy(manifest)
                changed['turns'][0]['ranges'][0][key] = value
                with self.assertRaises(ResearchError):
                    self.carry.authenticate_carried_material(self.records, self.artifacts,
                                                            self.bound_assignment(), changed)
        manifest['target_handle_map'][0]['new_handle'] = 'unbound'
        with self.assertRaises(ResearchError):
            self.carry.authenticate_carried_material(self.records, self.artifacts,
                                                    self.bound_assignment(), manifest)

    def test_structural_input_path_cannot_transfer_reading_to_another_source(self):
        self.install_structural_rows()
        self.new['carry_mappings'][1]['old_path'] = ['rows', 0]
        prepared = self.prepare()
        ranges = [row for turn in prepared['carry']['turns'] for row in turn['ranges']]
        self.assertEqual([row['new_unit'] for row in ranges], ['row0'])
        self.assertEqual(prepared['remaining']['required'], [
            dict(unit='row1', representation='text', intervals=[[0, 9]], phase='core')])

    def test_structural_input_source_version_must_match_authenticated_occurrence(self):
        self.install_structural_rows()
        self.new['units'][0]['source_identity']['version_id'] = 'v2'
        prepared = self.prepare()
        self.assertEqual(prepared['carry']['turns'], [])
        self.assertEqual([row['unit'] for row in prepared['remaining']['required']], ['row0', 'row1'])

    def test_structural_identity_transfer_requires_predecessor_authenticated_alias(self):
        self.install_structural_rows()
        alias = dict(old_stable_key='row0', new_stable_key='renamed',
                     old_source_identity={'record_id': 'row0', 'version_id': 'v1'},
                     new_source_identity={'record_id': 'renamed', 'version_id': 'v1'})
        self.new['units'][0].update(key='renamed', source_identity=alias['new_source_identity'])
        self.new['carry_aliases'] = [alias]
        self.assertEqual(self.prepare()['carry']['turns'], [])
        self.old['carry_aliases'] = [alias]
        turn = self.snapshot['state']['turns'][0]
        turn['inventory_digest'] = turn['assignment']['inventory_digest'] = digest(self.old)
        self.save_snapshot()
        self.assertEqual(self.prepare()['carry']['counts']['logical_rows'], 1)

    def test_terminal_request_survives_second_refresh_with_renumbered_handles(self):
        first = self.prepare()
        state = copy.deepcopy(first['initial_state'])
        state['requests'][0].update(processing_status='terminal', status='terminal',
                                    settlement_provenance={'disposition': 'unavailable'}, request_satisfied=False)
        inventory = copy.deepcopy(self.new)
        for unit in inventory['units']:
            unit['handle'] = 'renumbered:' + unit['handle']
        second = self.second_refresh(state, inventory)
        row = second['remaining']['requests'][0]
        self.assertFalse(row['request_satisfied'])
        self.assertIsNone(row['current_mapping'])
        self.assertNotIn('request', [row['kind'] for row in second['remaining']['schedule']])

    def test_terminal_unsatisfied_request_is_not_satisfied_by_reused_handle(self):
        first = self.prepare()
        state = copy.deepcopy(first['initial_state'])
        original = copy.deepcopy(state['requests'][0]['original_request'])
        state['requests'][0].update(processing_status='terminal', status='terminal',
                                    settlement_provenance={'disposition': 'unavailable'}, request_satisfied=False)
        inventory = copy.deepcopy(self.new)
        inventory['units'][2] = self.unit('unread', 'changed')
        second = self.second_refresh(state, inventory)
        successor_state = copy.deepcopy(second['initial_state'])
        successor_state['deliveries'] = [dict(unit='unread', start=0, end=7)]
        remaining = self.refresh.remaining_delivery(inventory, second['carry'], successor_state)
        self.assertFalse(remaining['requests'][0]['request_satisfied'])
        self.assertEqual(remaining['requests'][0]['original_request'], original)


    def test_structural_locator_rejects_invalid_types_indices_and_noncanonical_json(self):
        text = '{"rows":[{"v":"é"},{"v":"é"}]}'
        self.assertEqual(self.carry.locate_structural_span(text, ['rows', 1]), (19, 28))
        for path in (['rows', True], ['rows', -1], ['rows', 2], ['rows', '0'], ['missing']):
            with self.subTest(path=path), self.assertRaises(ResearchError):
                self.carry.locate_structural_span(text, path)
        with self.assertRaises(ResearchError):
            self.carry.locate_structural_span('{ "v": 1}', ['v'])


    def test_unanswered_and_refused_turns_give_no_credit_or_context(self):
        for acceptance in ('unanswered', 'refused'):
            with self.subTest(acceptance=acceptance):
                self.snapshot['state']['turns'][0]['acceptance'] = acceptance
                self.save_snapshot()
                manifest = self.carry.plan_carried_material(self.records, self.artifacts,
                                                            'old', self.new, self.plan)
                self.assertEqual(manifest['turns'], [])
                self.assertEqual(manifest['notes'], [])
                self.assertEqual(manifest['excerpts'], [])
                self.assertEqual(manifest['request_mappings'], [])

    def test_protocol_authenticated_delivery_only_retains_no_refused_answer_context(self):
        self.snapshot['state']['turns'][0]['acceptance'] = 'delivery_only'
        self.save_snapshot()
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        self.assertEqual(manifest['counts']['physical_characters'], 6)
        self.assertEqual(manifest['notes'], [])
        self.assertEqual(manifest['excerpts'], [])
        self.assertEqual(manifest['request_mappings'], [])


    def test_native_turn_bindings_are_checked_before_projection(self):
        for kind, key in (('assignment', 'id'), ('attempt', 'assignment_id'),
                          ('attempt', 'request_digest'), ('attempt', 'output_digest'),
                          ('assignment', 'packet_digest'), ('assignment', 'inventory_digest'),
                          ('assignment', 'plan_digest'), ('assignment', 'state_digest')):
            with self.subTest(kind=kind, key=key):
                snapshot = copy.deepcopy(self.snapshot)
                snapshot['state']['turns'][0][kind][key] = 'forged'
                snapshot['state_digest'] = digest(snapshot['state'])
                self.records.sessions['old', 10] = snapshot
                with self.assertRaises(ResearchError):
                    self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)


if __name__ == '__main__':
    unittest.main()
