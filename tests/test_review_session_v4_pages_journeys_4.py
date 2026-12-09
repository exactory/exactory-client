"""Focused selections of the original test_review_session_v4_pages tests."""
from __future__ import annotations

import test_review_session_v4_pages as fixtures
from test_review_session_v4_pages import (
    build_codex_response,
    capacity,
    invoke_codex,
    patch,
    protocol,
    session,
)


class SessionPagesTests(fixtures.SessionPagesSupport):
    def test_astra_b8_single_block_above_material_floor_condenses_then_records(self):
        from research_harness import review_condensing
        # A pinned grant can outlive the policy that created it. Restore the
        # current policy before capacity replacement and fresh authentication.
        with patch.object(capacity, 'TARGET_MAXIMUM_CHARACTERS', 120000), self.install_final_profile(thinking=100):
            current = self.start_condensing_session(characters=1200000, room=None)
        packet = self.read_packet(current)
        self.assertNotIn('page', packet['session_final'])
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        route = self.case.read_records()['review_route']['route']
        limits = session.derive_session_task_limits(self.case.read_records(), self.case.artifacts, current, 'final')
        logical = protocol._read_json(self.case.artifacts, current['session_chain']['logical'])
        inputs, _, _ = session.build_final_inputs(self.case.artifacts, route, logical, 'start', 1,
            inventory, state, plan, limits, limits['material_allowance'])
        entries = inputs['targets'][0]['entries'] + inputs['targets'][0]['rows']
        self.assertEqual(len(review_condensing.cut_condensing_blocks(entries, limits['material_allowance'])), 1)
        self.assertGreater(sum(row['characters'] for row in entries), plan['task']['final']['levels'][-1]['material_allowance'])
        current = self.replace_capacity(current)
        self.assertIn('session_combine', self.read_packet(current))
        self.finish_pages(current)

    def test_closing_after_a_capped_one_request_final_counts_only_its_own_cap(self):
        """Seven targets: a final in one request that splits into pages whose closing condenses after its cap."""
        from research_harness import review_failure_class as failures
        current = self.start(targets=7)
        self.assertNotIn('page', self.read_packet(current)['session_final'])
        current = self.replace_capacity(current)
        while 'closing' not in self.read_packet(current).get('session_final', {}):
            current = self.advance(current)
        closing = current
        records = self.case.read_records()
        self.assertEqual(failures.count_position(records, self.case.artifacts, closing)['failed_attempts'], 0)
        current = self.replace_capacity(current)
        while 'session_combine' in self.read_packet(current):
            current = self.advance(current)
        self.assertIn('closing', self.read_packet(current)['session_final'])
        records = self.case.read_records()
        self.assertEqual(failures.read_paged_position(self.case.artifacts, closing),
                         failures.read_paged_position(self.case.artifacts, current))
        self.assertEqual(failures.count_position(records, self.case.artifacts, current)['failed_attempts'], 1)

    def test_closing_capacity_condenses_decision_rows_then_records(self):
        current = self.start()
        while 'closing' not in self.read_packet(current).get('session_final', {}):
            current = self.advance(current)
        current = self.replace_capacity(current)
        self.assertIn('session_combine', self.read_packet(current))
        self.finish_pages(current)

    def test_composed_refusal_belongs_to_closing_and_correction_records(self):
        from research_harness.review_failure_class import plan_after_failure
        current = self.start()
        while 'closing' not in self.read_packet(current).get('session_final', {}):
            current = self.advance(current)
        output = self.answer(current)
        # The closing shape permits a subset of harness bindings; composing
        # without the role binding fails the complete assessment's contract.
        output['bindings'].remove('/stage')
        invoke_codex(self.case, current['id'], output)
        refusal = self.case.read_records()['review_output_refusal']['attempt-' + current['id']]
        self.assertEqual(refusal['assignment_id'], current['id'])
        self.assertTrue(refusal['details']['composed_review'])
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace', step)
        current = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        self.assertIn('output_refusal', self.read_packet(current))
        self.finish_pages(current)

    def test_page_allowances_remain_explicit_when_session_summary_omits_unused_targets(self):
        current = self.start(targets=200)
        packet = self.read_packet(current)
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        # A compressed global summary must not erase the page's actual grants.
        original = session.describe_session_allowances
        def summarized(*args, **kwargs):
            return dict(original(*args, **kwargs), targets=[], omitted=200, target_count=200)
        logical = protocol._read_json(self.case.artifacts, current['session_chain']['logical'])
        route = self.case.read_records()['review_route']['route']
        limits = session.derive_session_task_limits(self.case.read_records(), self.case.artifacts, current, 'final')
        page_plan = protocol._read_json(self.case.artifacts, current['session_chain']['final_page_plan']['artifact'])
        turn = page_plan['turns'][0]
        _, catalog, full = session.build_final_inputs(self.case.artifacts, route, logical, 'start', 2,
                                                     inventory, state, plan, limits, turn['context']['page_room'])
        with patch.object(session, 'describe_session_allowances', side_effect=summarized):
            rebuilt = session.build_paged_packet(self.case.artifacts, route, logical, 'start', 2,
                inventory, state, plan, limits, page_plan, turn, catalog, full)
        rows = rebuilt['session_final']['request_allowances']['targets']
        self.assertEqual([row['handle'] for row in rows], packet['session_final']['page']['targets'])
        self.assertTrue(all(row['remaining'] == row['characters'] for row in rows))

    def test_partial_requested_source_keeps_page_pending_until_delivery_completes(self):
        self.add_sources([150000])
        current = self.start()
        _, inventory, _ = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        request = dict(schema_version=1, stage='request', notes='Page notes.', excerpts=[], settled_requests=[],
                       requests=[dict(id='long-source', kind='unit', unit=unit['handle'])])
        current = self.advance(current, request)
        from research_harness.errors import ResearchError
        with self.assertRaises(ResearchError):
            session.validate_final_turn_output(self.case.read_records(), self.case.artifacts, current,
                                               self.read_packet(current), self.answer(current))
        for number in range(20):
            _, _, state = session.read_bound_session(self.case.artifacts, current)
            delivered = self.read_packet(current)['session_final']['plan']['now']
            if all(any(row.get('request_id') == request['id'] and row.get('request_complete') for row in delivered)
                   for request in state['pending_requests']):
                break
            current = self.advance(current, dict(schema_version=1, stage='request', notes='Page notes.', excerpts=[], requests=[], settled_requests=[]))
        else:
            self.fail('The source request did not complete on its page')
        self.finish_pages(current)

    def test_refused_condensing_replaced_at_same_level_with_notice_then_records(self):
        from research_harness.review_failure_class import plan_after_failure
        current = self.start_condensing_session()
        original = self.read_packet(current)
        output = self.answer(current)
        output['summary'] = 'x' * 20000
        invoke_codex(self.case, current['id'], output)
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace', step)
        current = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        self.assertEqual(self.read_packet(current)['session_combine'], original['session_combine'])
        self.assertIn('output_refusal', self.read_packet(current))
        self.finish_pages(current)

    def test_valid_page_answer_at_output_limit_is_capacity_event_and_cannot_advance(self):
        current = self.start()
        output = self.answer(current)
        def respond(route, request, credential):
            response = build_codex_response(route, request, output)
            response['usage']['output_tokens'] = route['configuration']['max_output_tokens']
            return response
        with patch.object(protocol.transport, 'send_request', side_effect=respond):
            self.case.mutate(protocol.invoke_assignment, dict(id='valid-at-limit', assignment_id=current['id']), credential='test-only')
        state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertFalse(state['ready'])
        self.assertIn('review_output_over_cap', [row['code'] for row in state['obligations']])
        from research_harness.review_failure_class import plan_after_failure
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace', step)
        current = self.case.mutate(protocol.record_assignment, step['details']['recovery']['payload'])['result']
        self.finish_pages(current)
