"""Focused selections of the original test_review_session_v4_turns tests."""
from __future__ import annotations

import test_review_session_v4_turns as fixtures
from test_review_session_v4_turns import (
    bar_sources,
    invoke_codex,
    patch,
    protocol,
    session,
)


class SessionTurnsTests(fixtures.SessionTurnsTests):
    def test_c1_request_rows_control_max_instead_of_reading_rows(self):
        from test_review_session_v4_record import build_store
        from v7_capacity_fixtures import build_route
        route = build_route(effort='max')
        records = build_store(self.case.artifacts)
        packet = protocol.build_packet(self.case.read_records(), self.case.artifacts, None, 'bar', 'first')
        admission = session.check_v4_admission(records, self.case.artifacts, route, 'bar', packet)
        self.assertIn(admission['state'], ('record', 'stop'))
        if admission['state'] == 'record':
            task = admission['capacity_plan']['task']['request']
            self.assertEqual(task['state'], 'over_limit_expected')
            self.assertIsNone(task['borrowed_kind'])
        else:
            self.assertEqual(admission['reason'], 'below_floor')

    def test_capacity_at_every_request_level_lowers_then_retries_floor_and_stops(self):
        from codex_route_fixtures import build_codex_response
        from research_harness import review_failure_class as failures
        self.install_measured_profile()
        self.add_sources([180000])
        current = self.case.assign('bar', 'first', identifier='request')
        levels = []
        for number in range(10):
            packet = self.read_packet(current)
            levels.append(packet['session_turn']['capacity']['level_material_allowance'])
            def over_limit(route, request, credential):
                response = build_codex_response(route, request, dict())
                response['usage']['output_tokens'] = 138371
                return response
            with patch.object(protocol.transport, 'send_request', side_effect=over_limit):
                self.case.mutate(protocol.invoke_assignment, dict(id='cap-%d' % number, assignment_id=current['id']), credential='test-only')
            step = failures.plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
            if step['state'] == 'run':
                continue
            if step['state'] == 'stop':
                self.assertEqual(step['code'], 'review_output_over_cap')
                break
            self.assertEqual(step['state'], 'replace', step)
            payload = step['details']['recovery']['payload']
            current = self.case.mutate(protocol.record_assignment, payload)['result']
            self.assertEqual(current['route_id'], 'route')
        else:
            self.fail('The floor never stopped')
        self.assertEqual(levels, [120000, 60000, 30000, 15000, 15000])

    def test_default_remains_v3_and_new_v3_bytes_match_fallback(self):
        with patch.object(session, 'check_v4_admission', return_value=dict(state='stop', reason='final_needs_pages')):
            first = self.case.assign('bar', 'first', identifier='legacy')
        self.assertNotIn('session_chain', first)
        self.assertEqual(self.read_packet(first)['source_rules'], bar_sources.PROTOCOL_V3)

    def test_delivered_span_authenticates_and_undelivered_source_is_refused(self):
        versions = self.add_sources([2000, 2000])
        current = self.case.assign('bar', 'first', identifier='request')
        self.respond(current, [dict(id='one', kind='source', version_id=versions[0], depth='fulltext')])
        current = self.case.assign('bar', 'first', identifier='delivery', prior_assignment_id=current['id'])
        self.respond(current)
        final = self.case.assign('bar', 'first', identifier='final', prior_assignment_id=current['id'])
        plan, inventory, state = session.read_bound_session(self.case.artifacts, final)
        first, second = [row for row in inventory['units'] if row['kind'] == 'fulltext']
        output = self.case.build_review_output('bar')
        output['value']['evidence'] = [dict(ref=second['handle'], start=0, end=20)]
        invoke_codex(self.case, final['id'], output, 'undelivered')
        refusal = self.case.read_records()['review_output_refusal']['undelivered']
        self.assertEqual(refusal['code'], 'review_evidence_undelivered')
        self.finish(final, [dict(ref=first['handle'], start=0, end=20)])
        records = self.case.read_records()
        self.assertTrue(protocol.authenticate_attempt(records, self.case.artifacts, final,
                                                       records['review_attempt']['attempt-final']))

    def test_forty_source_turns_are_bounded_and_turn_three_handle_records_bar(self):
        versions = self.add_sources([1000] * 40)
        current = self.case.assign('bar', 'first', identifier='turn-1')
        retained = None
        for number, version in enumerate(versions, 1):
            packet = self.read_packet(current)
            self.assertIn('session_turn', packet)
            rows = packet['session_turn']['plan']['now']
            if number == 3:
                retained = next(row['unit'] for row in rows if row.get('request_id') == 'text-2')
            self.respond(current, [dict(id='text-%d' % number, kind='source', version_id=version, depth='fulltext')])
            current = self.case.assign('bar', 'first', identifier='turn-%d' % (number + 1),
                                       prior_assignment_id=current['id'])
        self.respond(current)
        final = self.case.assign('bar', 'first', identifier='final', prior_assignment_id=current['id'])
        self.assertIn('session_final', self.read_packet(final))
        self.finish(final, [dict(ref=retained)])
        self.assertEqual(len(self.case.read_records()['value_review']), 1)
        self.assertLess(max(self.sizes), 300000)

    def test_multipart_argument_resumes_final_and_authenticates_completed_handle(self):
        final, unit = self.build_final()
        for part in (1, 2):
            invoke_codex(self.case, final['id'], dict(stage='material', title='An argument', part=part,
                                                     text='Argument part %d.' % part, more=part == 1))
            state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, final['id'])
            self.assertTrue(state['ready'], state['obligations'])
            final = self.case.assign('bar', 'first', identifier='argument-%d' % part, prior_assignment_id=final['id'])
            self.assertIn('session_final', self.read_packet(final))
        saved = self.finish(final, [dict(ref='m1')])
        reference = saved['payload']['value']['evidence'][0]
        self.assertEqual(self.case.artifacts.read(reference), b'Argument part 1.Argument part 2.')
        from research_harness.evaluation import Evaluation
        records = self.case.read_records()
        self.assertTrue(protocol.authenticate_attempt(records, Evaluation.of(records, self.case.artifacts), final,
                                                       records['review_attempt']['attempt-' + final['id']]))

    def test_n3_six_large_texts_deliver_bounded_parts_and_assessment_once(self):
        versions = self.add_sources([30000, 60000, 90000, 120000, 150000, 180000])
        current = self.case.assign('bar', 'first', identifier='request')
        self.respond(current, [dict(id='text-%d' % number, kind='source', version_id=version, depth='fulltext')
                               for number, version in enumerate(versions)])
        delivery_sizes = []
        for number in range(100):
            current = self.case.assign('bar', 'first', identifier='delivery-%d' % number,
                                       prior_assignment_id=current['id'])
            packet = self.read_packet(current)
            if 'session_final' in packet:
                break
            output = self.respond(current)
            self.assertEqual(set(output), {'schema_version', 'stage', 'notes', 'excerpts', 'requests', 'settled_requests'})
            delivery_sizes.append(self.sizes[-1])
        else:
            self.fail('The requested texts never completed')
        self.finish(current)
        self.assertTrue(delivery_sizes)
        self.assertEqual(len(self.case.read_records()['value_review']), 1)
        print('N3 delivery turns=%d input_characters=%s' % (len(delivery_sizes), delivery_sizes))

    def test_refused_final_keeps_level_and_material_with_notice_then_records(self):
        from research_harness.review_failure_class import plan_after_failure
        final, unit = self.build_final()
        packet = self.read_packet(final)
        output = self.case.build_review_output('bar')
        output['unexpected'] = 'refused'
        invoke_codex(self.case, final['id'], output)
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, final['id'])
        self.assertEqual(step['state'], 'replace', step)
        replacement = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        replaced = self.read_packet(replacement)
        self.assertIn('output_refusal', replaced)
        for member in ('notes', 'entries', 'sources', 'fill', 'capacity'):
            self.assertEqual(replaced['session_final'][member], packet['session_final'][member])
        self.finish(replacement, [dict(ref=unit['handle'])])

    def test_request_output_rejects_assessment(self):
        current = self.case.assign('bar', 'first', identifier='request')
        invoke_codex(self.case, current['id'], self.case.build_review_output('bar'))
        state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertFalse(state['ready'])
        self.assertTrue(state['refused_attempts'])
