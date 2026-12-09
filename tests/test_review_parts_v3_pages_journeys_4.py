"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    ResearchError,
    capacity,
    composite,
    composition,
    copy,
    digest,
    legacy,
    parts,
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_currency_late_required_unit_reads_then_repeats_completed_page(self):
        first = self.reach_page(self.start(0))
        self.invoke(first, self.answer(first))
        frozen = self.freeze_records()
        search = dict(id='late-bound-search', queries=['late unit'], reason='A newly bound required record.')
        self.case.put('literature_search', search['id'], search)
        self.case.expected['openness_searches'].append(dict(search=search, sources=[]))
        reading = self.assign('late-reading', first['id'])
        packet = self.packet(reading)
        self.assertEqual(packet[legacy.KEY]['kind'], 'read')
        self.assertEqual(packet[legacy.KEY]['final_forecast']['repeated_pages'], 1)
        forecast = capacity.describe_assignment_capacity(self.case.read_records(), self.case.artifacts, reading)['capacity_forecast']
        self.assertEqual(forecast['by_kind']['final']['repeated_pages'], 1)
        self.assertTrue(forecast['by_kind']['final']['forecast'])
        following = self.advance(reading)
        following = self.reach_page(following)
        reference = parts._read_value(self.case.artifacts, self.packet(following)[legacy.KEY]['final_page_plan'])
        page_plan = parts._read_value(self.case.artifacts, reference['artifact'])
        self.assertEqual(page_plan['cause']['kind'], 'inventory')
        self.assertTrue(set(self.packet(first)[legacy.KEY]['page']['targets']) <=
                        set(self.packet(following)[legacy.KEY]['page']['targets']))
        final, record = self.finish(following)
        self.assertNotIn(first['id'], [row['assignment_id'] for row in record['pages']])
        self.assert_frozen(frozen)
        mixed = copy.deepcopy(record)
        attempt, output = protocol.read_assignment_output(self.case.read_records(), self.case.artifacts, first['id'])
        mixed['pages'][0].update(assignment_id=first['id'], attempt_id=attempt['id'], output_digest=digest(output))
        with self.assertRaises(ResearchError):
            composite.authenticate_composite(self.case.read_records(), self.case.artifacts, mixed)

    def test_page_handle_and_colliding_objection_keep_both_decisions(self):
        self.pin_final(9)
        assignment = self.reach_page(self.start_request_fixture(objections=1, first_objection_id='t1'))
        expected = {'t1': 'The problem statement was assessed.', 't19': 'The objection was resolved.'}
        seen = {}
        while True:
            header = self.packet(assignment)[legacy.KEY]
            if header.get('final_form') == 'closing':
                break
            if header.get('final_form') != 'page':
                assignment = self.advance_from_plan(assignment)
                continue
            logical = dict(legacy.read_logical_packet(self.case.artifacts, header), review_parts=header)
            rule = composition.find_rule('result', logical)
            by_handle = {row['handle']: row['id'] for row in composition.list_targets(rule, logical)}
            self.assertEqual((by_handle['t1'], by_handle['t19']), ('problem_statement', 't1'))
            handles = header['page']['targets']
            final = self.final_output()
            final['value']['objection_findings'] = [dict(id='t1', status='resolved',
                reason='The supplied record resolves the concern.', evidence=final['value']['evidence'])]
            pages, _ = composition.split_output(rule, logical, final, [[dict(id=by_handle[h]) for h in handles]])
            output = pages[0]['output']
            for row, handle in zip(output['targets'], handles):
                row['target'] = handle
                if handle in expected:
                    seen[handle] = row['sentence'] = expected[handle]
            assignment = self.advance_from_plan(assignment, output)
        self.assertEqual(seen, expected)
        rows = {row[0]: row[2] for row in header['closing']['rows']}
        self.assertEqual({handle: rows[handle] for handle in expected}, expected)
        last, record = self.finish(assignment)
        self.assertIn('t19', [handle for page in record['pages'] for handle in page['targets']])
        saved = next(row for row in self.case.read_records()['value_review'].values() if row['assignment_id'] == last['id'])
        self.assertEqual(saved['payload']['value']['objection_findings'][0]['id'], 't1')

    def test_verify_refuses_changed_plan_foreign_target_and_changed_output(self):
        final, record = self.finish(self.start(0))
        for mutation in ('plan', 'target', 'output'):
            records = self.case.read_records()
            page = records['review_assignment'][record['pages'][0]['assignment_id']]
            packet = self.packet(page)
            if mutation == 'plan':
                reference = parts._read_value(self.case.artifacts, packet[legacy.KEY]['final_page_plan'])
                value = parts._read_value(self.case.artifacts, reference['artifact'])
                value['turns'][0]['targets'] = ['t18']
                reference.update(digest=digest(value), artifact=parts._put_value(self.case.artifacts, value))
                packet[legacy.KEY]['final_page_plan'] = parts._put_value(self.case.artifacts, reference)
                packet[legacy.KEY]['page_plan_digest'] = digest(value)
            elif mutation == 'target':
                packet[legacy.KEY]['page']['targets'] = ['t18']
            else:
                attempt = records['review_attempt'][record['pages'][0]['attempt_id']]
                value = parts._read_value(self.case.artifacts, attempt['output'])
                value['targets'][0]['sentence'] = 'Changed output.'
                attempt['output'] = parts._put_value(self.case.artifacts, value)
            if mutation != 'output':
                packet['digest'] = digest({key: value for key, value in packet.items() if key != 'digest'})
                page.update(packet=parts._put_value(self.case.artifacts, packet), packet_digest=packet['digest'])
            self.assertFalse(parts.verify_series(records, self.case.artifacts, final['id'])['complete'], mutation)
