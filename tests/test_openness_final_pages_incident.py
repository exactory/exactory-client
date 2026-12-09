"""Focused selections of the original test_openness_final_pages tests."""
from __future__ import annotations

import test_openness_final_pages as fixtures
from test_openness_final_pages import (
    digest,
    json,
    patch,
    protocol,
)


class IncidentFinalPagesTests(fixtures.IncidentFinalPagesTests):
    def test_t4_fifty_seven_carried_turns_reach_a_recorded_paged_finding(self):
        # Synthetic shape: 57 prior readings, retained entries, and unchanged
        # large full texts. No live scientific text or record names are copied.
        from codex_route_fixtures import build_codex_response
        native = self.export_targets()
        from test_research_problem_openness_minimum import ProblemOpennessMinimumTests
        for index in range(20 - len(self.searches)):
            self.searches.append(ProblemOpennessMinimumTests.search(self, self.versions[:10]))
        native = self.export(assignment_id='turn-1', name='incident-export')
        current = 'turn-1'
        self.assign(current, native)
        for number in range(57):
            packet = self.read_packet(current)
            self.assertTrue('reading_turn' in packet, 'Reading ended at turn %d' % number)
            output = self.build_v7_answer(packet)
            binding = packet['reading_turn']
            row = next(row for row in packet['evidence'] if len(row['content']) >= 500)
            for index in range(19 if number < 37 else 18):
                target = 't%d' % ((number + index) % 9 + 1)
                output['excerpts'].append(dict(unit=row['handle'], text=row['content'][:500],
                    purpose='A retained scientific observation.', targets=[target]))
            def respond(route, request, credential):
                response = build_codex_response(route, request, output)
                response['usage']['output_tokens'] = 64000
                return response
            with patch('research_harness.review_transport.send_request', side_effect=respond):
                self.mutate(protocol.invoke_assignment, dict(id='attempt-' + current, assignment_id=current), credential='test-only')
            if number != 56:
                following = 'old-%d' % (number + 2)
                self.assign(following, native, prior=current)
                current = following
        before = self.store.snapshot()['records']
        earlier = {key: digest(row) for key, row in before['review_assignment'].items()}
        successor = self.export(assignment_id='carried', name='carried-export')
        first = self.assign('carried', successor)
        selected = json.loads(self.artifacts.read(first['carried_selection']['artifact']))
        self.assertEqual(len(selected['turns']), 57)
        final, packets = self.finish_pages(successor, first='carried', assign=False)
        composite = self.assert_recorded_composite(final)
        records = self.store.snapshot()['records']
        for key, expected in earlier.items():
            self.assertEqual(digest(records['review_assignment'][key]), expected)
        inventory = json.loads(self.artifacts.read(first['reading_chain']['inventory']))
        carried_units = sum(row['kind'] == 'carried_reading' for row in inventory['units'])
        self.assertGreater(carried_units, 0)
        self.assertGreater(len(composite['pages']), 1)
        from ci.reviewer_program_guard import use_absent_programs
        from research_harness.record_check import check_record
        # The record check lists the path of the Codex program beside each runtime read. The test states that
        # the machine has none.
        use_absent_programs(self)
        checked = check_record(self.root, isolate=False)
        self.assertTrue(checked['ready'], checked)
        print(json.dumps(dict(incident_final_pages=dict(pages=len(composite['pages']),
            condensing_turns=len(composite['closing']['condensing']), carried_reading=carried_units,
            carried_turns=len(selected['turns'])))))
