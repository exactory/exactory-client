"""Focused selections of the original test_review_session_v4_turns tests."""
from __future__ import annotations

import test_review_session_v4_turns as fixtures
from test_review_session_v4_turns import (
    capacity,
    invoke_codex,
    patch,
    protocol,
    session,
)


class SessionTurnsTests(fixtures.SessionTurnsTests):
    def test_actual_request_and_final_have_closed_packet_declarations(self):
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        final, unit = self.build_final()
        records = self.case.read_records()
        registry = read_packet_registry()
        for assignment in records['review_assignment'].values():
            packet = self.read_packet(assignment)
            self.assertEqual(validate_packet('bar', packet, registry), [])
            self.assertNotIn('handle_table', packet)

    def test_malformed_passage_and_unhashable_excerpt_unit_are_output_refusals(self):
        self.add_sources([2000])
        current = self.case.assign('bar', 'first', identifier='malformed')
        _, inventory, _ = session.read_bound_session(self.case.artifacts, current)
        unit = next(row['handle'] for row in inventory['units'] if row['kind'] == 'fulltext')
        for number, changes in enumerate((dict(requests=[dict(id='bad', kind='passage', unit=unit, anchor=None, characters='20')]),
                dict(excerpts=[dict(unit={}, text='x', purpose='Use it.', targets=['t1'])]))):
            output = dict(schema_version=1, stage='request', notes='Notes.', excerpts=[], requests=[], settled_requests=[])
            output.update(changes)
            attempt = 'malformed-%d' % number
            invoke_codex(self.case, current['id'], output, attempt)
            self.assertEqual(self.case.read_records()['review_output_refusal'][attempt]['code'], 'invalid_review_session_turn')

    def test_notice_request_capacity_replacement_spends_notice_inside_material_level(self):
        from research_harness import review_failure_class as failures
        from codex_route_fixtures import build_codex_response
        self.install_measured_profile()
        self.case.put('problem_area', 'aux', dict(id='aux', area='math.AG', reason='x' * 100000))
        current = self.case.assign('bar', 'first', identifier='notice-request')
        invoke_codex(self.case, current['id'], dict(wrong=True))
        step = failures.plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace')
        current = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        def over_limit(route, request, credential):
            response = build_codex_response(route, request, dict())
            response['usage']['output_tokens'] = 138371
            return response
        with patch.object(protocol.transport, 'send_request', side_effect=over_limit):
            self.case.mutate(protocol.invoke_assignment, dict(id='notice-cap', assignment_id=current['id']), credential='fixture')
        step = failures.plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace', step)
        current = self.case.mutate(protocol.record_assignment, step['details']['recovery']['payload'])['result']
        packet = self.read_packet(current)
        cap = packet['session_turn']['capacity']
        charge = capacity.measure_capacity_value(self.case.read_records()['review_route']['route'], packet['output_refusal'])
        self.assertEqual(cap['level_material_allowance'], 60000)
        self.assertEqual(cap['material_allowance'], max(15000, 60000 - charge))
        self.respond(current)
