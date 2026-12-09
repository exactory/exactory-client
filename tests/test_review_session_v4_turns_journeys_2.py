"""Focused selections of the original test_review_session_v4_turns tests."""
from __future__ import annotations

import test_review_session_v4_turns as fixtures
from test_review_session_v4_turns import (
    ResearchError,
    capacity,
    invoke_codex,
    patch,
    protocol,
    review_handles,
    session,
)


class SessionTurnsTests(fixtures.SessionTurnsTests):
    def test_bar_longest_excerpts_maximum_notes_and_ten_requests_record(self):
        self.run_allowance_case('bar', 6000)

    def test_bar_shortest_excerpts_maximum_notes_and_ten_requests_record(self):
        self.run_allowance_case('bar', 1)

    def test_changed_logical_contract_and_material_title_are_refused(self):
        final, unit = self.build_final()
        self.finish(final, [dict(ref=unit['handle'])])
        records = self.case.read_records()
        assignment = records['review_assignment'][final['id']]
        logical = protocol._read_json(self.case.artifacts, assignment['session_chain']['logical'])
        logical['field'] = 'A changed scientific contract.'
        assignment['session_chain']['logical'] = protocol._put_json(self.case.artifacts, logical)
        self.assertFalse(protocol.authenticate_attempt(records, self.case.artifacts, assignment,
            records['review_attempt']['attempt-' + final['id']]))
        with self.assertRaises(ResearchError) as caught:
            review_handles.validate_material(self.read_packet(final), dict(stage='material', title='x' * 121,
                part=1, text='An argument.', more=False), artifacts=self.case.artifacts, assignment=final)
        self.assertEqual(caught.exception.code, 'invalid_review_material')

    def test_frozen_state_mutation_fails_fresh_authentication_without_new_priors(self):
        final, unit = self.build_final()
        self.finish(final, [dict(ref=unit['handle'])])
        records = self.case.read_records()
        assignment = records['review_assignment'][final['id']]
        attempt = records['review_attempt']['attempt-' + final['id']]
        with patch.object(capacity, 'read_output_profile', side_effect=AssertionError('verification read live profile')):
            self.assertTrue(protocol.authenticate_attempt(records, self.case.artifacts, assignment, attempt))
        plan, inventory, state = session.read_bound_session(self.case.artifacts, assignment)
        state['delivered_sources'] += 1
        assignment['session_chain']['state'] = protocol._put_json(self.case.artifacts, state)
        self.assertFalse(protocol.authenticate_attempt(records, self.case.artifacts, assignment, attempt))

    def test_pending_argument_capacity_reduces_answer_bound_and_keeps_final_material(self):
        from codex_route_fixtures import build_codex_response
        from research_harness import review_failure_class as failures
        self.install_measured_profile()
        final, unit = self.build_final()
        invoke_codex(self.case, final['id'], dict(stage='material', title='Argument', part=1, text='First.', more=True))
        pending = self.case.assign('bar', 'first', identifier='pending', prior_assignment_id=final['id'])
        frozen = self.read_packet(pending)['session_final']
        def over_limit(route, request, credential):
            response = build_codex_response(route, request, dict())
            response['usage']['output_tokens'] = 138371
            return response
        with patch.object(protocol.transport, 'send_request', side_effect=over_limit):
            self.case.mutate(protocol.invoke_assignment, dict(id='over-cap', assignment_id=pending['id']), credential='test-only')
        step = failures.plan_after_failure(self.case.read_records(), self.case.artifacts, pending['id'])
        self.assertEqual(step['state'], 'replace', step)
        replacement = self.case.mutate(protocol.record_assignment, step['details']['recovery']['payload'])['result']
        after = self.read_packet(replacement)['session_final']
        self.assertEqual(after['capacity']['answer_bound'], frozen['capacity']['answer_bound'] // 2)
        for member in ('notes', 'entries', 'sources', 'fill', 'material_request'):
            self.assertEqual(after[member], frozen[member])
        invoke_codex(self.case, replacement['id'], dict(stage='material', title='Argument', part=2, text='Last.', more=False))
        final = self.case.assign('bar', 'first', identifier='corrected', prior_assignment_id=replacement['id'])
        self.finish(final, [dict(ref='m1')])

    def test_result_longest_excerpts_maximum_notes_and_ten_requests_record(self):
        self.run_allowance_case('result', 6000)

    def test_result_shortest_excerpts_maximum_notes_and_ten_requests_record(self):
        self.run_allowance_case('result', 1)

    def test_slate_longest_excerpts_maximum_notes_and_ten_requests_record(self):
        self.run_allowance_case('slate', 6000)

    def test_slate_shortest_excerpts_maximum_notes_and_ten_requests_record(self):
        self.run_allowance_case('slate', 1)
