"""Focused selections of the original test_review_session_v4_pages tests."""
from __future__ import annotations

import test_review_session_v4_pages as fixtures
from test_review_session_v4_pages import (
    capacity,
    composition,
    json,
    patch,
    protocol,
    session,
)


class SessionPagesTests(fixtures.SessionPagesSupport):
    def test_capacity_replacement_bounds_a_maximum_length_assignment_id(self):
        current = self.start(continuation_prefix='s' * 119)
        self.assertEqual(len(current['id']), 120)
        replacement = self.replace_capacity(current)
        self.assertLessEqual(len(replacement['id']), 120)
        self.finish_pages(replacement)

    def test_closing_request_survives_ratio_repacking_and_records(self):
        current = self.start()
        while 'closing' not in self.read_packet(current).get('session_final', {}):
            current = self.advance(current)
        currency = current['session_chain']['inventory'], current['session_chain']['logical']
        previous = current['session_chain']['final_page_plan']['digest']
        request = dict(schema_version=1, stage='request', notes='Closing evidence check.', excerpts=[],
            settled_requests=[], requests=[dict(id='closing-inventory', kind='inventory_page', page=0)])
        self.invoke_usage(current, request, output_tokens=64000, room=30000)
        current = self.case.assign('bar', 'first', identifier='closing-request', prior_assignment_id=current['id'])
        successor = protocol._read_json(self.case.artifacts, current['session_chain']['final_page_plan']['artifact'])
        self.assertEqual(successor['replaces'], previous)
        self.assertEqual(successor.get('cause', {}).get('kind'), 'ratio', successor['turns'][-1]['context'])
        self.assertEqual(successor['cause']['attempt_id'], 'attempt-' + current['history_assignment_id'])
        packet = self.read_packet(current)
        self.assertIn('closing', packet['session_final'])
        self.assertEqual(packet['session_final']['plan']['now'][0]['request_id'], 'closing-inventory')
        self.assertEqual((current['session_chain']['inventory'], current['session_chain']['logical']), currency)
        self.finish_pages(current)

    def test_condensed_block_lists_and_delivers_original_entry_without_changing_currency(self):
        self.limit_observed_input(3435400)
        self.fill_combinations = True
        with patch.object(capacity, 'TARGET_MAXIMUM_CHARACTERS', 120000), self.install_final_profile(thinking=100):
            # A block of blocks needs the page room of 13,875 characters that this fixture had before the frame
            # reserved the base prompt; at the ratio 0.02 of 3,435,400 input tokens that room is one step.
            current = self.start_condensing_session(characters=1200000, room=13875)
        def resume_page(current):
            while 'session_combine' in self.read_packet(current):
                current = self.advance(current)
            return current
        current = resume_page(current)
        _, _, state = session.read_bound_session(self.case.artifacts, current)
        self.assertTrue(any(any(row['handle'] in state['final_blocks'] for row in
            protocol._read_json(self.case.artifacts, reference)['entries']) for reference in state['final_blocks'].values()))
        block = next(handle for handle, reference in state['final_blocks'].items()
            if any(row['handle'].startswith('e') for row in protocol._read_json(self.case.artifacts, reference)['entries']))
        currency = current['session_chain']['inventory'], current['session_chain']['logical']
        targets = self.read_packet(current)['session_final']['page']['targets']
        current = resume_page(self.advance(current, dict(schema_version=1, stage='request', notes='n', excerpts=[], settled_requests=[],
            requests=[dict(id='block-list', kind='list_page', list=block, after=None)])))
        packet = self.read_packet(current)
        self.assertTrue(packet['evidence'])
        listed = json.loads(packet['evidence'][0]['content'])
        entry = next(row['handle'] for row in listed['rows'] if row['handle'].startswith('e'))
        current = resume_page(self.advance(current, dict(schema_version=1, stage='request', notes='n', excerpts=[], settled_requests=[],
            requests=[dict(id='original-entry', kind='unit', unit=entry)])))
        chunks = []
        for number in range(30):
            packet = self.read_packet(current)
            rows = packet['session_final'].get('plan', {}).get('now', [])
            pieces = [(row, evidence) for row, evidence in zip(rows, packet['evidence']) if row.get('unit') == entry]
            self.assertTrue(pieces)
            chunks.extend(evidence['content'] for row, evidence in pieces)
            if any(row.get('request_complete') for row, evidence in pieces):
                break
            current = resume_page(self.advance(current, dict(schema_version=1, stage='request', notes='n', excerpts=[], requests=[], settled_requests=[])))
        else:
            self.fail('The archived entry did not complete')
        value = json.loads(''.join(chunks))
        self.assertEqual(value['handle'], entry)
        self.assertTrue(value['text'])
        self.assertEqual((current['session_chain']['inventory'], current['session_chain']['logical']), currency)
        self.assertEqual(packet['session_final']['page']['targets'], targets)
        self.finish_pages(current)

    def test_high_level_page_delivers_more_than_request_floor_and_records_with_closed_schema(self):
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        self.add_sources([200000])
        with self.install_final_profile(thinking=100):
            current = self.start(targets=200)
        self.assertIn('page', self.read_packet(current)['session_final'])
        _, inventory, _ = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        current = self.advance(current, dict(schema_version=1, stage='request', notes='Read the original text.',
            excerpts=[], settled_requests=[], requests=[dict(id='large-page-source', kind='unit', unit=unit['handle'])]))
        packet = self.read_packet(current)
        self.assertGreater(sum(row['characters'] for row in packet['session_final']['plan']['now']), 120000)
        self.assertEqual(validate_packet('bar', packet, read_packet_registry()), [])
        self.finish_pages(current)

    def test_page_request_keeps_latest_notes_after_short_initial_notes(self):
        def answer(number, current, packet):
            self.respond(current, notes='n')
        current = self.start(request_answer=answer)
        notes = 'Updated notes for this pending page.'
        current = self.advance(current, dict(schema_version=1, stage='request', notes=notes, excerpts=[], settled_requests=[],
            requests=[dict(id='inventory-notes', kind='inventory_page', page=0)]))
        self.assertEqual(self.read_packet(current)['session_final']['notes'], notes)
        self.finish_pages(current)

    def test_page_request_refreshes_notes_and_pool_after_notes_condensation(self):
        self.limit_observed_input(1000000)
        current = self.start_condensing_session(notes_characters=20000)
        while 'session_combine' in self.read_packet(current):
            current = self.advance(current)
        self.assertIsNone(self.read_packet(current)['session_final']['notes'])
        notes = 'Fresh notes replace the earlier condensed notes.'
        current = self.advance(current, dict(schema_version=1, stage='request', notes=notes, excerpts=[], settled_requests=[],
            requests=[dict(id='condensed-notes', kind='inventory_page', page=0)]))
        self.assertEqual(self.read_packet(current)['session_final']['notes'], notes)
        self.assertFalse(any(row.get('handle', '').startswith('notes') for row in self.read_packet(current)['session_final']['entries']))
        self.finish_pages(current)

    def test_session_target_handles_are_unambiguous_when_a_scientific_id_is_t1(self):
        packet = dict(dossier=dict(work_items=['t1']))
        rule = composition.find_rule('result', packet)
        targets = composition.list_targets(rule, packet)
        packet['session_targets'] = [dict(row, handle='t%d' % number) for number, row in enumerate(targets, 1)]
        targets = composition.list_targets(rule, packet)
        self.assertNotEqual(targets[0]['id'], 't1')
        self.assertEqual(composition._resolve_target_id(targets, 't1'), targets[0]['id'])
        self.assertEqual(composition._resolve_target_id(targets, dict(id='t1')), 't1')
