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
    def test_probe_does_not_make_an_invalid_source_continuation_runnable(self):
        case, head, fixture = forms.matrix.prepare_assignment(self, 'source')
        form = forms.FormTurn('ordinary', 'source', fixture, case, head['id'])
        plan, _, _ = forms.drive_failures(self, form, stage3.fail_outcome_request(case, 'runtime_unavailable'),
                                          'runtime_unavailable')
        forms.matrix.execute(case, 'review-context', dict(id='later-exposure',
            assignment_id=head['history_assignment_id'], kind='contamination', source='author_history',
            reason='Exposure after the earlier review.', evidence=[case.supporting]))
        forms.execute_route_step(form, plan['details']['step'], 'verified-after-exposure')
        due = forms.build_due_clock(failures.datetime.fromisoformat(plan['not_before']))
        revision = case.store.revision
        with patch.object(failures, 'datetime', due), patch.object(forms.protocol.transport, 'send_request') as send:
            first, second = form.plan(), form.plan()
            # Present-context precedence already catches this event. The failure planner must also reject the
            # run independently, using the same source readiness as dispatch.
            recovery = failures.plan_after_failure(form.records(), case.artifacts, head['id'])
        self.assertEqual(first, second)
        self.assertEqual((first['state'], first['command']), ('handoff', 'review-assignment'))
        self.assertEqual(first['details']['step']['id'], 1)
        binding = first['details']['step']['payload']['context']['context_repair']
        self.assertIn('later-exposure', binding['event_ids'])
        self.assertEqual((recovery['state'], recovery['code']), ('handoff', 'review_context_contaminated'))
        self.assertEqual(case.store.revision, revision)
        send.assert_not_called()

    def test_recorded_parts_closing_is_delivered_with_its_pages_in_the_repair(self):
        """Admission needs genuinely answered pages and a recorded, authenticated parts closing."""
        from test_review_parts_repair_journey import ResultRepairJourneyTests

        form = forms.build_turn(self, 'parts-v3', 'closing')
        closing = form.assignment()
        form.fixture.finish(closing)
        records, artifacts = form.records(), form.case.artifacts
        saved = next(row['payload'] for row in records['value_review'].values()
                     if row['assignment_id'] == form.head)
        parts = forms.protocol.review_parts
        answered_pages = {
            assignment['id']: forms.protocol.read_assignment_output(records, artifacts, assignment['id'])[1]
            for assignment in form.fixture.turns
            if 'page' in forms.protocol._read_json(artifacts, assignment['packet'])[parts.KEY]
        }
        binding = ResultRepairJourneyTests.contaminate(form.fixture, closing)
        repair = ResultRepairJourneyTests.repair_assignment(form.fixture, closing, binding)
        history = parts.read_logical_packet(artifacts, form.packet(repair['id'])[parts.KEY])['scientific_history']
        retained = {}
        closing_outputs = []
        for turn in history:
            frames = [forms.protocol._read_json(artifacts, row['artifact']) for row in turn['packet']['frames']]
            outputs = [forms.protocol._read_json(artifacts, row['artifact']) for row in turn['outputs']]
            if any('page' in frame.get(parts.KEY, {}) for frame in frames):
                retained[turn['assignment_id']] = outputs
            if turn['assignment_id'] == form.head:
                closing_outputs = outputs
        self.assertIn({key: value for key, value in saved.items()
                       if key not in ('id', 'dossier_id', 'assignment_id')}, closing_outputs)
        self.assertEqual(set(retained), set(answered_pages))
        self.assertTrue(any(answer.get('targets') for answer in answered_pages.values()))
        for identifier, answer in answered_pages.items():
            self.assertIn(answer, retained[identifier])

    def test_resumed_closing_keeps_its_failure_across_condensation(self):
        """A real closing, failed at its cap, must advance through condensing work in each paged family."""
        for family in ('session-v4', 'parts-v3'):
            with self.subTest(family=family):
                try:
                    form = forms.build_turn(self, family, 'closing')
                    before = form.assignment()
                    plan, _, _ = forms.drive_failures(self, form, forms.fail_size_request('output_over_cap', None),
                                                      'output_over_cap', limit=4)
                    form.head = forms.check_replacement(self, form, plan)['id']
                    for _ in range(12):
                        binding = (forms.protocol.review_session_v4.read_session_binding(form.packet())
                                   if family == 'session-v4' else form.packet()[forms.protocol.review_parts.KEY])
                        if 'closing' in binding:
                            break
                        form.head = form.fixture.advance(form.assignment())['id']
                    self.assertIn('closing', binding)
                    self.assertNotEqual(before['id'], form.head)
                    artifacts, records = form.case.artifacts, form.records()
                    self.assertEqual(failures.read_paged_position(artifacts, before),
                                     failures.read_paged_position(artifacts, form.assignment()))
                    self.assertEqual(failures.count_position(records, artifacts, form.assignment())['failed_attempts'], 1)
                    if family == 'session-v4':
                        self.assert_closing_plan_keeps_derived_objects_in_memory(form)
                finally:
                    self.doCleanups()

    def test_runtime_removed_after_probe_keeps_the_install_handoff(self):
        from research_harness.errors import ResearchError

        form = forms.build_turn(self, 'session-v4', 'request')
        plan, _, _ = forms.drive_failures(self, form, stage3.fail_outcome_request(form.case, 'runtime_unavailable'),
                                          'runtime_unavailable')
        forms.execute_route_step(form, plan['details']['step'], 'verified-before-removal')
        due = forms.build_due_clock(failures.datetime.fromisoformat(plan['not_before']))
        missing = ResearchError('review_runtime_missing', 'The fixture runtime was removed after verification.')
        revision = form.case.store.revision
        with patch.object(failures, 'datetime', due), patch.object(forms.protocol.transport, 'runtime',
                side_effect=missing), patch.object(forms.protocol.transport, 'send_request') as send:
            first, second = form.plan(), form.plan()
        self.assertEqual(first, second)
        self.assertEqual((first['state'], first['command'], first['code']),
                         ('handoff', 'review-probe', 'review_runtime_missing'))
        self.assertEqual(first['not_before'], plan['not_before'])
        self.assertEqual(first['details']['step']['payload']['route_id'], form.assignment()['route_id'])
        self.assertEqual(form.case.store.revision, revision)
        send.assert_not_called()

    def test_split_child_admits_its_first_refusal_replacement(self):
        from research_harness import review_refusal_notice as notices, review_refusal_replacement as replacements
        from research_harness.errors import ResearchError

        form = forms.build_turn(self, 'session-v4', 'page')
        parent_targets = forms.list_page_targets(form)
        legacy_parent = None
        for _ in range(2):
            answer = form.answer()
            answer['targets'][0]['sentence'] = 'x' * 301
            forms.run_head(form, forms.respond_with(answer))
            plan = form.plan()
            self.assertEqual(plan['state'], 'replace', plan)
            # Write the historical packet shape in the real admission path.
            with patch.object(notices, 'PAGED_POSITION_BINDING', None, create=True):
                form.head = forms.matrix.execute(form.case, plan['command'], plan['payload'])['id']
            legacy_parent = form.assignment()
        plan, _, _ = forms.drive_failures(self, form, forms.fail_size_request('output_over_cap', None), 'output_over_cap')
        form.head = forms.check_replacement(self, form, plan)['id']
        self.assertLess(len(forms.list_page_targets(form)), len(parent_targets))
        local = failures.count_position(form.records(), form.case.artifacts, form.assignment())
        self.assertEqual(local['replacements'], {'output_refused': 0, 'capacity': 0})
        answer = form.answer()
        answer['targets'][0]['sentence'] = 'x' * 301
        forms.run_head(form, forms.respond_with(answer))
        child = form.head
        plan = form.plan()
        self.assertEqual(plan['state'], 'replace', plan)
        replacement = forms.matrix.execute(form.case, plan['command'], plan['payload'])
        self.assertEqual(replacement['context']['output_refusal']['assignment_id'], child)
        form.head = replacement['id']
        records, artifacts = form.records(), form.case.artifacts
        legacy_entries = form.packet(legacy_parent['id'])['output_refusal']['refused']
        replacements.validate_replacement_origin(records, artifacts, legacy_parent)
        replacements.validate_replacement_origin(records, artifacts, replacement)
        packet = form.packet()
        notice = packet['output_refusal']
        with self.subTest(derivation='legacy must reject a position-only list'):
            unmarked = {key: value for key, value in notice.items() if key != 'position_binding'}
            with self.assertRaises(ResearchError) as raised:
                replacements.validate_replacement_origin(records, artifacts, replacement,
                                                         dict(packet, output_refusal=unmarked))
            self.assertEqual(raised.exception.code, 'review_refusal_replacement_origin_invalid')
        with self.subTest(derivation='position must reject a legacy-only list'):
            self.assertEqual(notice['position_binding'], 'exactory-review-paged-refusal-position-v1')
            with self.assertRaises(ResearchError) as raised:
                replacements.validate_replacement_origin(records, artifacts, replacement, dict(packet,
                    output_refusal=dict(notice, refused=legacy_entries + notice['refused'])))
            self.assertEqual(raised.exception.code, 'review_refusal_replacement_origin_invalid')
        self.assertEqual(form.plan()['state'], 'run')
        receipt = forms.run_head(form, forms.respond_with(form.answer()))
        self.assertEqual((receipt['assignment_id'], receipt['status']), (form.head, 'completed'))
        self.assertNotIn('output_refusal', receipt)
