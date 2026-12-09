"""Common carry coordinates, source identity, requests and retained context."""

from __future__ import annotations

import copy
import json
import unittest

if __package__:
    from .test_us2_result_refresh_carry import CarryFixture
else:
    from test_us2_result_refresh_carry import CarryFixture
from research_harness.evidence import digest
from research_harness.errors import ResearchError
from research_harness.problem_openness import serialize_record


class CarryAuthenticationTests(CarryFixture):
    def test_nested_noncanonical_values_refuse_at_carry_and_refresh_boundaries(self):
        prepared = self.prepare()
        assignment = self.bound_assignment()
        for name, value, cause in self.noncanonical_json_cases():
            inventory = copy.deepcopy(self.new)
            inventory['selectors'] = {'sources': value}
            plan = copy.deepcopy(self.plan)
            plan['targets'][0]['key'] = {'nested': [value]}
            state = copy.deepcopy(prepared['initial_state'])
            state['requests'][0]['original_request']['extra'] = {'nested': [value]}
            manifest = copy.deepcopy(prepared['carry'])
            manifest['request_mappings'][0]['original_request']['extra'] = {'nested': [value]}
            snapshot = copy.deepcopy(self.snapshot)
            snapshot['extra'] = {'nested': [value]}
            self.records.sessions['old', 10] = snapshot
            binding = copy.deepcopy(self.plan['carry'])
            binding['currency'] = {'nested': [value]}
            mapping = copy.deepcopy(state['requests'][0]['current_mapping'])
            mapping['stable_key'] = {'nested': [value]}
            request = dict(id='page', kind='inventory_page', page=0, extra={'nested': [value]})
            operations = (
                lambda: self.carry.validate_inventory(inventory),
                lambda: self.carry.validate_targets(plan['targets']),
                lambda: self.carry.validate_plan(plan),
                lambda: self.carry.read_plan_binding(plan),
                lambda: self.carry.validate_state(state),
                lambda: self.carry.validate_mapped_request(state['requests'][0]),
                lambda: self.carry.validate_request_mapping(mapping),
                lambda: self.carry.classify_request(request, self.carry.NATIVE_PROTOCOLS[0]),
                lambda: self.carry.validate_manifest(manifest),
                lambda: self.carry.authenticate_carried_material(
                    self.records, self.artifacts, assignment, manifest),
                lambda: self.carry.read_snapshot(self.records, self.artifacts, 'old', 10),
                lambda: self.refresh.build_refresh_delta(self.artifacts, self.snapshot, self.new, binding),
                lambda: self.refresh.build_refresh_delta(
                    self.artifacts, snapshot, self.new, self.plan['carry']),
                lambda: self.refresh.remaining_delivery(self.new, prepared['carry'], state),
                lambda: self.refresh.require_final_admission(self.new, manifest, prepared['initial_state']),
            )
            for index, operation in enumerate(operations):
                with self.subTest(value=name, entry=index):
                    self.assert_json_refused(operation, cause)

    def test_canonical_json_accepts_shared_containers_finite_numbers_and_unicode(self):
        shared = [None, True, False, 7, -3, 1.25, 'é😀']
        value = {'left': shared, 'right': shared, 'empty': {}}
        self.carry.json_value(value, 'invalid_test_value')
        self.snapshot['plan']['targets'][0]['key'] = value
        self.plan['targets'][0]['key'] = copy.deepcopy(value)
        self.save_snapshot()
        self.assertEqual(self.prepare()['carry']['target_handle_map'][0]['status'], 'active')

    def test_parsed_artifacts_and_structural_frames_reject_noncanonical_json(self):
        for text, cause in (('{"bad":NaN}', 'nonfinite_float'),
                            ('{"bad":Infinity}', 'nonfinite_float'),
                            ('{"bad":"\\ud800"}', 'invalid_unicode')):
            reference = self.artifacts.put(text.encode('utf-8'))
            for operation in (lambda: self.carry.read_json(self.artifacts, reference),
                              lambda: self.carry.locate_structural_span(text, ['bad'])):
                with self.subTest(text=text):
                    self.assert_json_refused(operation, cause)

    def test_released_v4_page_cursor_and_unresolved_source_requests_stay_active(self):
        cases = [
            (dict(id='wanted', kind='inventory_page', page=0), 'inventory_page', 'inventory'),
            (dict(id='wanted', kind='inventory_page', page=0), 'inventory', 'inventory'),
            (dict(id='wanted', kind='list_page', list='allowances', after=None), 'allowances', 'list'),
            (dict(id='wanted', kind='list_page', list='allowances', after='t1'), 'allowances', 'list'),
            (dict(id='wanted', kind='source', version_id='arxiv:2402.14112v1', depth='fulltext'), None, 'source'),
        ]
        for request, selector, classification in cases:
            with self.subTest(request=request):
                if request['kind'] == 'source':
                    self.old['units'][2]['identity']['version_id'] = request['version_id']
                    turn = self.snapshot['state']['turns'][0]
                    turn['inventory_digest'] = turn['assignment']['inventory_digest'] = digest(self.old)
                self.replace_request(request, unit=None, intervals=[], selector_digest='selector-v1')
                self.install('old', 10, self.snapshot, 'c2')
                self.new['selectors'] = {selector: 'selector-v1'} if selector else {}
                prepared = self.prepare()
                row = prepared['remaining']['requests'][0]
                self.assertEqual(row['status'], 'pending')
                self.assertEqual(row['original_request'], request)
                self.assertEqual(row['request_classification'], classification)
                self.assertEqual(row['origin_protocol'], 'exactory-independent-review-sources-v4')
                self.assertEqual(prepared['carry']['request_dispositions'], [])
                self.assertIn('request', [row['kind'] for row in prepared['remaining']['schedule']])
                second = self.second_refresh(copy.deepcopy(prepared['initial_state']), self.new)
                self.assertEqual(second['remaining']['requests'][0]['status'], 'pending')
                self.assertEqual(second['remaining']['requests'][0]['original_request'], request)
                self.assertEqual(second['remaining']['requests'][0]['origin_protocol'],
                                 'exactory-independent-review-sources-v4')

    def test_active_request_mapping_verifies_complete_descriptor_and_source_binding(self):
        prepared = self.prepare()
        for field, value in (('sha256', 'other'), ('representation', 'extraction'),
                             ('media_type', 'application/pdf'), ('bytes', 99), ('characters', 99)):
            with self.subTest(body=field):
                state = copy.deepcopy(prepared['initial_state'])
                state['requests'][0]['current_mapping']['body'][field] = value
                state['deliveries'] = [dict(unit='unread', start=0, end=3)]
                with self.assertRaises(ResearchError) as caught:
                    self.refresh.remaining_delivery(self.new, prepared['carry'], state)
                self.assertEqual(caught.exception.details['reason'], 'request_mapping_body_mismatch')
        for field, value in (('stable_key', 'other'), ('source_identity', {'record_id': 'other'})):
            with self.subTest(binding=field):
                state = copy.deepcopy(prepared['initial_state'])
                state['requests'][0]['current_mapping'][field] = value
                with self.assertRaises(ResearchError) as caught:
                    self.refresh.remaining_delivery(self.new, prepared['carry'], state)
                self.assertEqual(caught.exception.details['reason'], 'request_mapping_identity_mismatch')

    def test_inherited_active_mapping_cannot_rebind_changed_predecessor_body(self):
        first = self.prepare()
        state = copy.deepcopy(first['initial_state'])
        state['requests'][0]['current_mapping']['body']['sha256'] = 'changed'
        with self.assertRaises(ResearchError) as caught:
            self.second_refresh(state, self.new)
        self.assertEqual(caught.exception.details['reason'], 'request_mapping_body_mismatch')

    def test_terminal_outcome_is_not_recomputed_from_later_delivery(self):
        prepared = self.prepare()
        state = copy.deepcopy(prepared['initial_state'])
        state['requests'][0].update(processing_status='terminal', status='terminal',
                                    request_complete=True, request_satisfied=False,
                                    settlement_provenance={'disposition': 'unavailable'})
        state['deliveries'] = [dict(unit='unread', start=0, end=3)]
        remaining = self.refresh.remaining_delivery(self.new, prepared['carry'], state)
        self.assertFalse(remaining['requests'][0]['request_satisfied'])

    def test_native_terminal_outcome_must_be_explicit_and_is_preserved(self):
        raw = self.snapshot['state']['requests'][0]
        raw.update(processing_status='terminal', settlement_provenance={'disposition': 'unavailable'})
        self.save_snapshot()
        with self.assertRaises(ResearchError) as caught:
            self.prepare()
        self.assertEqual(caught.exception.details['reason'], 'terminal_request_outcome_missing')
        raw['request_satisfied'] = False
        self.save_snapshot()
        prepared = self.prepare()
        self.assertFalse(prepared['remaining']['requests'][0]['request_satisfied'])
        self.assertIsNone(prepared['remaining']['requests'][0]['current_mapping'])

    def test_malformed_inventory_receipt_intervals_and_manifest_raise_structured_errors(self):
        prepared = self.prepare()
        missing_units = copy.deepcopy(self.new)
        missing_units.pop('units')
        incomplete_receipt = copy.deepcopy(prepared['carry'])
        incomplete_receipt['turns'][0]['ranges'][0].pop('new_start')
        cases = [
            ('units', lambda: self.carry.plan_carried_material(
                self.records, self.artifacts, 'old', missing_units, self.plan)),
            ('receipt', lambda: self.refresh.remaining_delivery(
                self.new, incomplete_receipt, prepared['initial_state'])),
            ('intervals', lambda: self.carry.normalize_intervals(None)),
            ('manifest', lambda: self.carry.authenticate_carried_material(
                self.records, self.artifacts, self.bound_assignment(), None)),
        ]
        for name, operation in cases:
            with self.subTest(name=name):
                with self.assertRaises(ResearchError) as caught:
                    operation()
                self.assertEqual(caught.exception.code, 'review_carry_unverified')
                self.assertIsInstance(caught.exception.details['reason'], str)

    def test_nested_public_input_shapes_refuse_with_mechanical_reasons(self):
        prepared = self.prepare()
        cases = [
            ('inventory', (), None), ('inventory', ('units',), None),
            ('inventory', ('units', 0), None), ('inventory', ('units', 0, 'handle'), []),
            ('inventory', ('units', 0, 'artifact'), None),
            ('plan', (), None), ('plan', ('targets',), None), ('plan', ('targets', 0), None),
            ('plan', ('carry',), None), ('plan', ('route_class',), None),
            ('plan', ('limits',), None), ('plan', ('allocation',), None),
            ('snapshot', (), None), ('snapshot', ('assignment',), None),
            ('snapshot', ('state',), None), ('snapshot', ('state', 'turns'), None),
            ('snapshot', ('state', 'turns', 0, 'deliveries'), None),
            ('snapshot', ('state', 'requests', 0, 'request'), None),
            ('snapshot', ('state', 'excerpts'), None),
            ('snapshot', ('state', 'excerpts', 0, 'assignment_id'), []),
            ('snapshot', ('state', 'carried_notes'), ()),
            ('snapshot', ('state', 'historical_excerpt_map'), ()),
            ('manifest', (), None), ('manifest', ('turns',), None),
            ('manifest', ('turns', 0, 'ranges'), None),
            ('manifest', ('turns', 0, 'ranges', 0, 'new_body'), None),
            ('manifest', ('turns', 0, 'ranges', 0, 'old_body'), None),
            ('manifest', ('turns', 0, 'ranges', 0, 'old_start'), None),
            ('manifest', ('turns', 0, 'ranges', 0, 'old_path'), None),
            ('state', (), None), ('state', ('deliveries',), None), ('state', ('requests',), None),
            ('state', ('requests', 0, 'current_mapping', 'intervals'), None),
        ]
        for name, path, value in cases:
            with self.subTest(name=name, path=path):
                inputs = dict(inventory=copy.deepcopy(self.new), plan=copy.deepcopy(self.plan),
                              snapshot=copy.deepcopy(self.snapshot), manifest=copy.deepcopy(prepared['carry']),
                              state=copy.deepcopy(prepared['initial_state']))
                if not path:
                    inputs[name] = value
                else:
                    parent = inputs[name]
                    for key in path[:-1]:
                        parent = parent[key]
                    parent[path[-1]] = value
                if isinstance(inputs['snapshot'], dict) and isinstance(inputs['snapshot'].get('state'), dict):
                    inputs['snapshot']['state_digest'] = digest(inputs['snapshot']['state'])
                self.records.sessions['old', 10] = inputs['snapshot']
                with self.assertRaises(ResearchError) as caught:
                    if name in ('manifest', 'state'):
                        self.refresh.remaining_delivery(inputs['inventory'], inputs['manifest'], inputs['state'])
                    else:
                        self.carry.plan_carried_material(
                            self.records, self.artifacts, 'old', inputs['inventory'], inputs['plan'])
                self.assertIsInstance(caught.exception.details['reason'], str)

    def test_unhashable_list_selector_refuses_with_a_mechanical_reason(self):
        request = dict(id='wanted', kind='list', list=[], after=None)
        self.replace_request(request, protocol='exactory-independent-review-sources-v5',
                             unit=None, intervals=[], selector_digest='selector-v1')
        with self.assertRaises(ResearchError) as caught:
            self.prepare()
        self.assertEqual(caught.exception.details['reason'], 'invalid_list_page_request')

    def test_public_descriptors_and_interval_bounds_refuse_invalid_shapes(self):
        prepared = self.prepare()
        missing_key = copy.deepcopy(self.new['units'][2])
        missing_key.pop('key')
        operations = [lambda: self.carry.assignment_binding(None),
                      lambda: self.carry.read_bytes(self.artifacts, None),
                      lambda: self.carry.body_descriptor(self.artifacts, None),
                      lambda: self.carry.locate_structural_span(None, []),
                      lambda: self.carry.verify_request_mapping(
                          prepared['initial_state']['requests'][0]['current_mapping'], missing_key),
                      lambda: self.refresh.authenticate_result_refresh(
                          self.records, self.artifacts, self.bound_assignment(), None)]
        for index, operation in enumerate(operations):
            with self.subTest(index=index):
                with self.assertRaises(ResearchError) as caught:
                    operation()
                self.assertIsInstance(caught.exception.details['reason'], str)

    def test_completed_final_without_notes_retains_latest_accepted_request_notes(self):
        final = self.turn('final', [])
        final['output'] = self.artifacts.put(serialize_record(dict(value={'status': 'unresolved'})))
        final['attempt']['output_digest'] = final['output']['sha256']
        self.snapshot['state']['turns'].append(final)
        self.save_snapshot()
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        self.assertEqual([row['text'] for row in manifest['notes']], ['Earlier notes.'])

    def test_pending_list_request_keeps_its_selector_across_refreshes(self):
        request = dict(id='wanted', kind='list', list='sources', after='cursor')
        turn = self.snapshot['state']['turns'][0]
        turn['output'] = self.artifacts.put(serialize_record(dict(stage='request', requests=[request])))
        turn['attempt']['output_digest'] = turn['output']['sha256']
        self.snapshot['state']['requests'][0].update(request=request, unit=None, intervals=[], selector_digest='s1')
        self.new['selectors'] = {'sources': 's1'}
        self.save_snapshot()
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        self.assertEqual(manifest['request_mappings'][0].get('selector_digest'), 's1')
        self.new['selectors']['sources'] = 's2'
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        self.assertEqual(manifest['request_mappings'][0]['status'], 'needs_disposition')

    def test_changed_representation_or_source_binding_does_not_inherit_equal_bytes(self):
        for field, value in (('representation', 'extraction'),
                             ('identity', {'record_id': 'full', 'version_id': 'v2'})):
            with self.subTest(field=field):
                new = copy.deepcopy(self.new)
                new['units'][0][field] = value
                manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', new, self.plan)
                self.assertEqual([row['new_unit'] for turn in manifest['turns'] for row in turn['ranges']], ['part'])
        self.artifacts.bodies[self.old['units'][0]['sha256']] = b'forged'
        with self.assertRaises(ResearchError):
            self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)

    def test_excerpt_remaps_both_handles_and_charges_each_target_once(self):
        manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        excerpt = manifest['excerpts'][0]
        self.assertEqual((excerpt['unit'], excerpt['start'], excerpt['end'], excerpt['text'], excerpt['targets']),
                         ('full', 1, 3, 'bc', ['t2']))
        self.assertEqual(manifest['charges']['targets']['t2'], len(json.dumps(excerpt, ensure_ascii=False, sort_keys=True)))
        self.assertNotEqual(excerpt['handle'], 'e1')
        manifest2 = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
        self.assertEqual(manifest2['excerpts'][0]['handle'], excerpt['handle'])
        for allowance in ('notes', 'excerpts'):
            with self.subTest(allowance=allowance):
                plan = copy.deepcopy(self.plan)
                if allowance == 'notes':
                    plan['allocation']['notes'] = 1
                else:
                    plan['allocation']['targets'][0]['excerpts'] = 1
                with self.assertRaises(ResearchError):
                    self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, plan)

    def test_subtraction_normalizes_internal_holes_and_current_delivery(self):
        self.assertEqual(self.carry.subtract_intervals([[0, 8]], [[2, 3], [3, 4], [6, 7]]),
                         [[0, 2], [4, 6], [7, 8]])
        prepared = self.prepare()
        state = copy.deepcopy(prepared['initial_state'])
        state['deliveries'] = [dict(unit='part', start=3, end=5)]
        remaining = self.refresh.remaining_delivery(self.new, prepared['carry'], state)
        self.assertEqual(remaining['required'][0]['intervals'], [[2, 3], [5, 6]])

    def test_request_uid_is_stable_changed_whole_maps_removed_passage_disposes(self):
        for kind, unit, expected in (('unit', 'value', 'pending'), ('passage', 'removed', 'needs_disposition')):
            with self.subTest(kind=kind):
                request = dict(id='wanted', kind=kind, unit=unit)
                snapshot = copy.deepcopy(self.snapshot)
                turn = snapshot['state']['turns'][0]
                output = self.artifacts.put(serialize_record(dict(stage='request', requests=[request])))
                turn['output'] = output
                turn['attempt']['output_digest'] = output['sha256']
                snapshot['state']['requests'][0].update(request=request, unit=unit, intervals=[[0, 3]])
                snapshot['state_digest'] = digest(snapshot['state'])
                self.records.sessions['old', 10] = snapshot
                manifest = self.carry.plan_carried_material(self.records, self.artifacts, 'old', self.new, self.plan)
                row = manifest['request_mappings'][0]
                self.assertEqual(row['request_uid'], digest(['old', 'attempt-old', 'wanted']))
                self.assertEqual(row['status'], expected)
                self.assertEqual(row['original_request'], request)
                if kind == 'unit':
                    self.assertEqual(row['remaining_intervals'], [[0, 3]])

    def test_final_recomputes_coverage_requests_display_objections_and_targets(self):
        prepared = self.prepare()
        state = copy.deepcopy(prepared['initial_state'])
        state.update(deliveries=[dict(unit='part', start=2, end=6), dict(unit='unread', start=0, end=3),
                                 dict(unit='value', start=0, end=3)],
                     refresh_delta_delivered=True, objection_accepted=True,
                     required_display_satisfied=True, final_targets_complete=True)
        state['requests'] = self.refresh.remaining_delivery(self.new, prepared['carry'], state)['requests']
        state['requests'][0].update(processing_status='terminal', status='terminal')
        final = self.refresh.require_final_admission(self.new, prepared['carry'], state)
        self.assertTrue(final['requests'][0]['request_satisfied'])
        for flag in ('refresh_delta_delivered', 'objection_accepted', 'required_display_satisfied', 'final_targets_complete'):
            with self.subTest(flag=flag), self.assertRaises(ResearchError):
                self.refresh.require_final_admission(self.new, prepared['carry'], dict(state, **{flag: False}))


if __name__ == '__main__':
    unittest.main()
