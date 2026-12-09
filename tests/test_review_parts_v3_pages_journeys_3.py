"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    capacity,
    copy,
    digest,
    legacy,
    parts,
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_answer_abandons_pending_original_and_next_page_records(self):
        """Use an original larger than a page to leave a range the answer can end."""
        fragment = self.prepare_partial_original()
        following = self.advance(fragment)
        self.assertNotIn('review_parts_requests', self.packet(following))
        self.assertNotIn('pending_ranges', self.packet(following)[legacy.KEY])
        self.finish(following)

    def test_closing_lists_binding_pointers_and_original_page_citations(self):
        """Complete three short pages, then inspect their authenticated closing rows."""
        self.pin_final(10)
        assignment = self.reach_page(self.start_request_fixture(objections=9))
        expected, cited_pages = {}, 0
        while self.packet(assignment)[legacy.KEY].get('final_form') != 'closing':
            header = self.packet(assignment)[legacy.KEY]
            output = self.answer(assignment)
            if header.get('final_form') == 'page':
                before = len(expected)
                for item in output['targets']:
                    paths = [path for path in item['fields'] if path.endswith('/evidence')]
                    if paths:
                        path = paths[0]
                        item['fields'][path] = [dict(ref='u2'), dict(ref='u1', start=0, end=5),
                                               dict(ref='u2', start=5, end=15)]
                        item['sentence'] = 'The originals support this assessment.'
                        expected[item['target']] = path
                cited_pages += len(expected) > before
            assignment = self.advance_from_plan(assignment, output)
        self.assertEqual(cited_pages, 3)
        header = self.packet(assignment)[legacy.KEY]
        output = self.answer(assignment)
        with self.subTest(rule='B10'):
            bindings = header['closing'].get('bindings')
            self.assertEqual(bindings, ['/stage', '/value/bar_ids'])
            self.assertLessEqual(set(output['bindings']), set(bindings))
        rows = {row[0]: row for row in header['closing']['rows']}
        for handle in expected:
            with self.subTest(rule='B11', handle=handle):
                self.assertEqual(rows[handle][3], ['u2', 'u1'])
        assignment = self.advance_from_plan(assignment, dict(kind='requests',
            unit_requests=[dict(unit='u1', start=0, end=20)], source_requests=[]))
        self.assertEqual(self.packet(assignment)[legacy.KEY]['final_form'], 'closing')
        assignment = self.advance_from_plan(assignment, dict(stage='material', title='Closing argument',
            part=1, text='The closing argument.', more=False))
        self.assertEqual(self.packet(assignment)[legacy.KEY]['final_form'], 'closing')
        self.assertEqual(self.packet(assignment)[legacy.KEY]['arguments']['rows'][0]['handle'], 'm1')
        final, record = self.finish(assignment)
        self.assertEqual(len(record['pages']), 3)
        records = self.case.read_records()
        attempt = next(row for row in records['review_attempt'].values() if row['assignment_id'] == final['id'])
        self.assertTrue(attempt['preflight']['plan_comparison']['fits'])
        final_header = self.packet(final)[legacy.KEY]
        self.assertEqual(final_header['closing']['rows'], list(rows.values()))
        self.assertLessEqual(capacity.measure_capacity_value(records['review_route']['route'], final_header['closing'])
                             + parts.FINAL_REFERENCE_CHARACTERS, final_header['capacity']['material_allowance'])
        records.setdefault('review_output_refusal', {})[attempt['id']] = dict(details=dict(composed_output=True))
        handle = next(iter(expected))
        finding = parts.describe_composed_refusal(records, self.case.artifacts, attempt, 'review.value', expected[handle])
        self.assertEqual(finding['decision_row'], rows[handle])

    def test_currency_source_request_keeps_page_one_and_optional_source_unrequested(self):
        first_source, second_source, unrequested = [self.case.metadata(i) for i in (91, 92, 93)]
        sentence = 'A captured theorem bounds every finite graph.'
        second_sentence = 'The captured source supplies a comparison.'
        self.case.capture(first_source, pdf_text=sentence)
        self.case.capture(second_source, pdf_text=second_sentence)
        self.case.capture(unrequested, pdf_text='This source stays optional.')
        first = self.reach_page(self.start(0))
        second = self.advance(first)
        currency = self.packet(first)[legacy.KEY]['inventory_digest']
        requests = [
            dict(id='requested-source', kind='source', version_id=first_source, depth='fulltext',
                 why='Compare the bounds.'),
            dict(id='requested-source', kind='source', version_id=second_source, depth='fulltext')]
        receipt = self.invoke(second, dict(kind='requests', unit_requests=[], source_requests=requests))
        self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))
        status = protocol.assignment_state(self.case.read_records(), self.case.artifacts, second['id'])
        second = self.assign_planned_successor(second)
        self.assertEqual(status['source_request_status'], 'pending')
        self.assertEqual(status['source_requests'], requests)
        packet = self.packet(second)
        answering = second
        self.assertEqual(packet[legacy.KEY]['inventory_digest'], currency)
        delivered = packet['review_parts_requests']
        self.assertEqual([row['text'] for row in delivered], [sentence, second_sentence])
        inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
        optional = next(row for row in inventory['units'] if not row['required'] and
            row['source']['identity'].get('version_id') == unrequested)
        output = self.answer(second)
        for item in output['targets']:
            for path in item['fields']:
                if path.endswith('/evidence'):
                    item['fields'][path].append(dict(ref=delivered[0]['unit'], part=1, start=0, end=len(sentence)))
        second = self.advance(second, output)
        final, record = self.finish(second)
        self.assertEqual(record['pages'][0]['assignment_id'], first['id'])
        verified = parts.verify_series(self.case.read_records(), self.case.artifacts, final['id'])
        self.assertNotIn(optional['handle'], verified['state']['delivered_parts'])
        records = self.case.read_records()
        required = next(row for row in self.turns if self.packet(row)[legacy.KEY]['kind'] == 'read')
        records['review_attempt'].pop('attempt-' + required['id'])
        self.assertFalse(parts.verify_series(records, self.case.artifacts, final['id'])['complete'])
        records = self.case.read_records()
        missing = copy.deepcopy(self.packet(answering))
        missing['review_parts_requests'] = []
        missing['digest'] = digest({key: value for key, value in missing.items() if key != 'digest'})
        records['review_assignment'][answering['id']].update(
            packet=parts._put_value(self.case.artifacts, missing), packet_digest=missing['digest'])
        self.assertFalse(parts.verify_series(records, self.case.artifacts, final['id'])['complete'])

    def test_empty_request_continues_pending_original_twice(self):
        """Use an original spanning three pages of delivery to test empty requests twice."""
        fragment = self.prepare_partial_original()
        empty = dict(kind='requests', unit_requests=[], source_requests=[])
        for _ in range(2):
            previous = self.packet(fragment)['review_parts_requests'][-1]['end']
            fragment = self.advance_partial_request(fragment, empty)
            delivered, = self.packet(fragment)['review_parts_requests']
            self.assertEqual(delivered['start'], previous)
            self.assertGreater(delivered['end'], previous)
        self.finish(fragment)
