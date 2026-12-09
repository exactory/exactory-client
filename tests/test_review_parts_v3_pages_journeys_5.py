"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    capacity,
    continuation,
    decisions,
    legacy,
    make_turn_output,
    parts,
    patch,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_late_unit_replans_split_final_as_one_role_answer(self):
        """The stored page plan becomes one request after a late read."""
        from test_review_output_profile import build_row
        self.pin_final(18)
        self.case.capture(self.case.metadata(93), pdf_text='A captured source.')
        measured = patch.object(capacity, 'read_profile_priors', return_value=[
            dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
            for kind in ('read', 'combine', 'check', 'final', 'single')])
        measured.start()
        self.addCleanup(measured.stop)
        assignment = self.start_request_fixture()
        while self.packet(assignment)[legacy.KEY]['kind'] != 'final':
            assignment = self.advance(assignment)
        self.assertNotIn('final_page_plan', self.packet(assignment)[legacy.KEY])
        self.invoke_usage(assignment, tokens=128000)
        page = self.replace_capacity(assignment)
        self.assertEqual(self.packet(page)[legacy.KEY]['final_form'], 'page')

        request = dict(kind='requests', unit_requests=[dict(unit='u1', start=0, end=20)], source_requests=[])
        receipt = self.invoke(page, request)
        self.assertNotIn('output_refusal', receipt)
        search = dict(id='late-original', queries=['late original'], reason='New required evidence.')
        self.case.put('literature_search', search['id'], search)
        self.case.expected['openness_searches'].append(dict(search=search, sources=[]))
        following = self.assign('late-original-turn', page['id'])
        self.assertEqual(self.packet(following)[legacy.KEY]['kind'], 'read')
        while self.packet(following)[legacy.KEY]['kind'] != 'final':
            following = self.advance(following)
        packet = self.packet(following)
        header = packet[legacy.KEY]
        reference = parts._read_value(self.case.artifacts, header['final_page_plan'])
        page_plan = parts._read_value(self.case.artifacts, reference['artifact'])
        self.assertEqual([row['kind'] for row in page_plan['turns']], ['final'])
        self.assertFalse({'page_plan_digest', 'final_turn', 'final_form', 'page'} & header.keys())
        self.assertEqual([(row['unit'], row['start'], row['end']) for row in packet['review_parts_requests']],
                         [('u1', 0, 20)])
        following = self.advance_from_plan(following, dict(kind='requests',
            unit_requests=[dict(unit='u1', start=20, end=40)], source_requests=[]))
        with self.copy_store():
            self.refuse_legacy_source_fields(following)
        following = self.advance_from_plan(following, dict(stage='material', title='Singleton proof',
            part=1, text='The singleton argument.', more=False))
        self.assertEqual(self.packet(following)[legacy.KEY]['arguments']['rows'][0]['handle'], 'm1')
        self.assertNotIn('page', self.packet(following)[legacy.KEY])
        output = self.answer(following)
        receipt = self.invoke(following, output)
        self.assertNotIn('output_refusal', receipt, receipt)
        records = self.case.read_records()
        verified = parts.verify_series(records, self.case.artifacts, following['id'])
        self.assertTrue(verified['complete'], verified['issues'])
        saved = self.case.mutate(decisions.record_value_review, dict(output,
            id='late-single-reviewed', dossier_id=None, assignment_id=following['id']))['result']
        self.assertEqual(saved['payload']['value'], output['value'])

    def test_ordinary_final_plans_store_accepted_request_and_material_steps(self):
        self.pin_final(18)
        self.oversized(count=1, characters=50000, limit=1300000)
        self.objections = []
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            assignment = self.assign()
        while self.packet(assignment)[legacy.KEY]['kind'] != 'final':
            assignment = self.advance_from_plan(assignment)
        self.assertNotIn('final_page_plan', self.packet(assignment)[legacy.KEY])
        assignment = self.advance_from_plan(assignment, dict(kind='requests',
            unit_requests=[dict(unit='u1', start=0, end=20)], source_requests=[]))
        material = dict(stage='material', title='Proof', part=1, text='The argument.', more=True)
        receipt = self.invoke(assignment, material)
        self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))
        search = dict(id='late-multipart', queries=['evidence'], reason='New required evidence.')
        self.case.put('literature_search', search['id'], search)
        self.case.expected['openness_searches'].append(dict(search=search, sources=[]))
        assignment = self.assign_planned_successor(assignment)
        self.assertEqual(self.packet(assignment)[legacy.KEY]['kind'], 'read')
        while self.packet(assignment)[legacy.KEY]['kind'] != 'final':
            packet = self.packet(assignment)
            receipt = self.invoke(assignment, make_turn_output(packet))
            self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))
            self.assertNotIn('review_parts_material_request', packet)
            assignment = self.assign_planned_successor(assignment)
        request = self.packet(assignment)['review_parts_material_request']
        assignment = self.advance_from_plan(assignment,
            dict(material, part=request['part'], title=request['title'], more=False))
        self.assertNotIn('final_page_plan', self.packet(assignment)[legacy.KEY])
        self.assertEqual(self.packet(assignment)[legacy.KEY]['arguments']['rows'][0]['handle'], 'm1')
        self.assertNotIn('output_refusal', self.invoke(assignment, self.answer(assignment)))
        records = self.case.read_records()
        self.assertTrue(parts.verify_series(records, self.case.artifacts, assignment['id'])['complete'])
        action = continuation.plan_next(records, self.case.artifacts, assignment['id'])
        self.assertEqual(action['command'], 'value-review')
        self.case.mutate(decisions.record_value_review, action['payload'])
        self.assertEqual(continuation.plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])['state'],
                         'done')

    def test_ordinary_final_refuses_legacy_source_request(self):
        self.pin_final(18)
        self.oversized(count=1, characters=50000, limit=1300000)
        self.objections = []
        self.case.capture(self.case.metadata(93), pdf_text='A captured source.')
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            assignment = self.assign()
        while self.packet(assignment)[legacy.KEY]['kind'] != 'final':
            assignment = self.advance_from_plan(assignment)
        self.refuse_legacy_source_fields(assignment)

    def test_unknown_positional_page_target_is_a_recorded_refusal(self):
        self.pin_final(9)
        page = self.reach_page(self.start_request_fixture())
        output = self.answer(page)
        output['targets'][0]['target'] = 't' + '9' * 5000
        receipt = self.invoke(page, output)
        self.assertEqual(receipt.get('output_refusal', {}).get('code'), 'review_composition_conflict')
        action = continuation.plan_next(self.case.read_records(), self.case.artifacts, page['id'])
        self.assertEqual(action['command'], 'review-assignment')
        self.assertIn('output_refusal', action['payload']['context'])
