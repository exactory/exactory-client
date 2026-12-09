"""Focused selections of the original test_continuity_guard_forms tests."""
from __future__ import annotations

import test_continuity_guard_forms as fixtures
from test_continuity_guard_forms import (
    G4_EVIDENCE,
    MATH_CARRY_EVIDENCE,
    failures,
    forms,
    guard,
    patch,
    record_reachable_errors,
    require_evidence_tests,
    stage3,
    stop_classes,
    unittest,
)


class FormFindingTests(fixtures.FormFindingTests):
    def test_direct_module_entry_point_sees_the_incident_class(self):
        import runpy
        import sys

        def load_incidents():
            module = sys.modules['__main__']
            self.assertTrue(hasattr(module, 'FormFindingTests'))
            self.assertTrue(hasattr(module, 'SixthRoundTests'))

        with patch.object(unittest, 'main', side_effect=load_incidents) as main:
            runpy.run_path(fixtures.__file__, run_name='__main__')
        main.assert_called_once_with()

    def test_f2_compacted_series_read_counts_as_input_over_limit(self):
        form = forms.build_turn(self, 'parts-v3', 'read')
        attempt = forms.run_head(form, forms.fail_size_request('input_over_limit', 'compacted'))
        records = form.records()
        classified = failures.classify_attempt(records, form.case.artifacts, records['review_attempt'][attempt['id']])
        self.assertEqual((classified['outcome'], classified['signal'].get('detail')),
                         ('input_over_limit', 'compacted'))

    def test_f3_stop_on_a_closing_page_of_a_series_moves_to_a_repair_that_the_store_accepts(self):
        """The repair needs a real closing head with at least one authenticated, answered target page in its history."""
        form = forms.build_turn(self, 'parts-v3', 'closing')
        stop, _, _ = forms.drive_failures(self, form, stage3.fail_outcome_request(form.case, 'answer_malformed'),
                                          'answer_malformed')
        answer = next(row for row in stop['details']['decision']['then'] if row['answer'] == 'Move to another route')
        end = forms.execute_answer(self, form, answer, 0)['end']
        self.assertEqual(end['kind'], 'assignment')
        packet = form.packet(end['id'])
        parts = forms.protocol.review_parts
        header = packet[parts.KEY]
        self.assertEqual((header['adapter'], header['kind'], header['series_assignment_id']),
                         ('context_repair', 'read', end['id']))
        artifacts = form.case.artifacts
        logical = parts.read_logical_packet(artifacts, header)
        self.assertEqual(logical['context_repair']['assignment_id'], form.head)
        page_outputs = []
        for turn in logical['scientific_history']:
            frames = [forms.protocol._read_json(artifacts, frame['artifact']) for frame in turn['packet']['frames']]
            if any('page' in frame.get(parts.KEY, {}) for frame in frames):
                page_outputs.extend(forms.protocol._read_json(artifacts, output['artifact']) for output in turn['outputs'])
        self.assertTrue(any(isinstance(output, dict) and 'targets' in output for output in page_outputs))

    def test_f4_runtime_handoff_ends_once_the_probe_verifies_the_route(self):
        from research_harness.review_series import run_series

        form = forms.build_turn(self, 'session-v4', 'request')
        with patch.object(form, 'plan', wraps=form.plan) as planned:
            plan, counts, waits = forms.drive_failures(self, form,
                stage3.fail_outcome_request(form.case, 'runtime_unavailable'), 'runtime_unavailable')
        self.assertEqual(planned.call_count, sum(counts.values()) + len(waits) + 1)
        deadline = failures.datetime.fromisoformat(plan['not_before'])
        due = forms.build_due_clock(deadline)
        with patch.object(failures, 'datetime', due):
            self.assertEqual(form.plan()['state'], 'handoff')
        forms.execute_route_step(form, plan['details']['step'], 'probe-after')
        early = forms.build_due_clock(deadline - failures.timedelta(seconds=1))
        with patch.object(failures, 'datetime', early):
            self.assertEqual(form.plan()['state'], 'handoff')

        with forms.fork_store(form):
            self.assert_recovered_call_boundaries(form, due)

        def stop_after_run(row):
            if row['state'] == 'run':
                forms.matrix.execute(form.case, 'review-stop', dict(id='stop-after-run', action='stop',
                    assignment_id=form.head, mode='now', reason='The owner keeps the resumed run.'))

        with patch.object(failures, 'datetime', due), patch.object(forms.protocol.transport, 'send_request',
                side_effect=forms.respond_with(form.answer())) as send:
            following = form.plan()
            self.assertEqual((following['state'], following['command'], following['head_id']),
                             ('run', 'review-run', form.head))
            run_series(form.case.store, form.head, emit=stop_after_run)
        self.assertEqual(send.call_count, 1)
        latest = max(form.records()['review_attempt'].values(), key=lambda row: row['recorded_revision'])
        self.assertEqual((latest['assignment_id'], latest['status']), (form.head, 'completed'))

    def test_f5_page_of_a_split_of_a_session_v4_is_a_new_position(self):
        form = forms.build_turn(self, 'session-v4', 'page')
        plan, _, _ = forms.drive_failures(self, form, forms.fail_size_request('output_over_cap', None),
                                          'output_over_cap', limit=4)
        following = forms.check_replacement(self, form, plan)['record']
        records = form.records()
        position = failures.count_position(records, form.case.artifacts, records['review_assignment'][following['id']])
        self.assertEqual(position['failed_attempts'], 0)

    def test_f6_below_floor_stop_offers_no_smaller_statement_when_none_fits(self):
        form, payload, refusal = forms.refuse_below_floor(self, 'v7-pages')
        self.assertEqual(refusal.details['largest_one_request_targets'], 0)
        self.assertEqual(refusal.details['decision']['owner_decides'], 'Whether this review runs on another route.')
        self.assertNotIn('Record a statement with fewer neighbours',
                         [answer['answer'] for answer in refusal.details['decision']['then']])
