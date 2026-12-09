"""Focused selections of the original test_review_session_v4_turns tests."""
from __future__ import annotations

import test_review_session_v4_turns as fixtures
from test_review_session_v4_turns import (
    bar_sources,
    capacity,
    decisions,
    digest,
    invoke_codex,
    json,
    patch,
    protocol,
    session,
)


class SessionTurnsTests(fixtures.SessionTurnsTests):
    def test_actual_final_needs_pages_is_admitted_and_check_reports_allocation(self):
        from research_harness import review_composition
        from research_harness.check_mode import check_mutation
        payload = dict(id='check', role='bar', route_id='route', dossier_id=None, reviewer_id='first',
                       author_id='author', context={})
        with patch.object(review_composition, 'list_targets', return_value=[dict(id='target-%d' % n, label='Target') for n in range(10)]):
            checked = check_mutation(self.case.store, protocol.record_assignment, payload,
                expected_revision=self.case.store.revision, request_id='admission-check', bounded_payload=payload)
            actual = self.case.assign('bar', 'first', identifier='check')
        self.assertEqual(checked['session_admission']['state'], 'record')
        forecast = checked['session_admission']['forecast']['by_kind']['final']
        self.assertGreater(forecast['pages'], 1)
        self.assertEqual(forecast['closing_pages'], 1)
        self.assertIn('session_chain', actual)
        self.assertIn('session_turn', self.read_packet(actual))

    def test_final_rejects_legacy_requests_instead_of_bypassing_assessment(self):
        final, unit = self.build_final()
        output = self.case.build_review_output('bar')
        output['value'] = {}
        output['source_requests'] = [dict(id='inventory', kind='inventory_page', page=0)]
        invoke_codex(self.case, final['id'], output)
        state = protocol.assignment_state(self.case.read_records(), self.case.artifacts, final['id'])
        self.assertFalse(state['ready'])
        self.assertEqual(self.case.read_records()['review_output_refusal']['attempt-' + final['id']]['code'],
                         'invalid_review_session_turn')
        result = invoke_codex(self.case, final['id'], 12, 'scalar-final')
        self.assertEqual(result['result']['status'], 'failed')
        self.assertFalse(protocol.assignment_state(self.case.read_records(), self.case.artifacts, final['id'])['ready'])

    def test_inventory_list_and_passage_requests_are_delivered_and_settled(self):
        final, unit = self.build_final()
        # Build a fresh reviewer whose request asks for independent inventory, list and passage material.
        current = self.case.assign('bar', 'second', identifier='lists')
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        requests = [dict(id='inventory', kind='inventory_page', page=0),
                    dict(id='allowances', kind='list_page', list='allowances', after=None),
                    dict(id='passage', kind='passage', unit=unit['handle'], anchor=None, characters=20)]
        self.respond(current, requests)
        current = self.case.assign('bar', 'second', identifier='list-delivery', prior_assignment_id=current['id'])
        packet = self.read_packet(current)
        self.assertEqual({row['request_id'] for row in packet['session_turn']['plan']['now']},
                         {'inventory', 'allowances', 'passage'})
        self.respond(current)
        current = self.case.assign('bar', 'second', identifier='lists-final', prior_assignment_id=current['id'])
        self.finish(current, [dict(ref=unit['handle'], start=0, end=20)])

    def test_opus_max_138371_replaces_request_on_same_route_then_records_bar(self):
        from research_harness import review_claude_transport as claude
        from test_research_claude_transport import clean_stream, completed
        from v7_capacity_fixtures import build_route
        self.install_measured_profile()
        route = build_route('claude_cli_v1', model='claude-opus-5-5', effort='max')
        route['id'] = 'opus'
        phase = ['cap']
        def respond(selected, request, credential):
            from research_harness.review_excerpts import read_sent_packet
            packet = read_sent_packet(request)
            if 'allowed_control' in packet:
                output = dict(allowed_control=packet['allowed_control'], evidence_control=packet['evidence_control'], excluded_controls=[])
            elif 'session_turn' in packet:
                output = dict(schema_version=1, stage='request', notes='Current notes.', excerpts=[], requests=[], settled_requests=[])
            elif phase[0] == 'material':
                output = dict(stage='material', title='Field comparison', part=1, text='A recorded field argument.', more=False)
            else:
                output = self.case.build_review_output('bar')
                output['value']['evidence'] = [dict(ref='m1')]
            events = clean_stream(request, output=json.dumps(output), model=route['model'])
            events[-1]['usage']['output_tokens'] = 900 if 'allowed_control' in packet or phase[0] != 'cap' else 138371
            with patch.object(claude, '_run_owned', return_value=completed(events)):
                return claude.send_request(selected, request, credential)
        with patch.object(claude, '_cli', return_value=('/fixture/claude', 'fixture-version')), patch.object(
                protocol.transport, 'send_request', side_effect=respond):
            self.case.mutate(protocol.record_route, route)
            self.case.mutate(protocol.probe_route, dict(id='opus-probe', route_id='opus'), credential='fixture')
            value = dict(id='opus-turn', route_id='opus', role='bar', dossier_id=None,
                         reviewer_id='first', author_id='author', context={})
            first = self.case.mutate(protocol.record_assignment, value)['result']
            self.case.mutate(protocol.invoke_assignment, dict(id='opus-cap', assignment_id=first['id']), credential='fixture')
            recovery = capacity.plan_capacity_recovery(self.case.read_records(), self.case.artifacts, first, 'output_over_cap')
            self.assertEqual(recovery['kind'], 'replace')
            replacement = self.case.mutate(protocol.record_assignment, recovery['payload'])['result']
            self.assertEqual(replacement['route_id'], 'opus')
            self.assertEqual(self.read_packet(replacement)['session_turn']['capacity']['material_allowance'], 60000)
            phase[0] = 'request'
            self.case.mutate(protocol.invoke_assignment, dict(id='opus-request', assignment_id=replacement['id']), credential='fixture')
            value.update(id='opus-final', context=dict(prior_assignment_id=replacement['id']))
            final = self.case.mutate(protocol.record_assignment, value)['result']
            phase[0] = 'material'
            self.case.mutate(protocol.invoke_assignment, dict(id='opus-material', assignment_id=final['id']), credential='fixture')
            value.update(id='opus-assessment', context=dict(prior_assignment_id=final['id']))
            final = self.case.mutate(protocol.record_assignment, value)['result']
            phase[0] = 'assessment'
            self.case.mutate(protocol.invoke_assignment, dict(id='opus-assessment', assignment_id=final['id']), credential='fixture')
            from research_harness.review_composite import read_final_output
            output, _ = read_final_output(self.case.read_records(), self.case.artifacts, final)
            saved = self.case.mutate(decisions.record_value_review,
                dict(output, id='recorded-opus-bar', assignment_id=final['id'], dossier_id=None))['result']
        self.assertEqual(saved['assignment_id'], final['id'])

    def test_rejected_final_after_material_keeps_argument_credit_on_replacement(self):
        from research_harness.review_failure_class import plan_after_failure
        final, unit = self.build_final()
        invoke_codex(self.case, final['id'], dict(stage='material', title='Argument', part=1, text='Recorded argument.', more=False))
        final = self.case.assign('bar', 'first', identifier='arg-final', prior_assignment_id=final['id'])
        output = self.case.build_review_output('bar')
        output['wrong'] = True
        invoke_codex(self.case, final['id'], output)
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, final['id'])
        self.assertEqual(step['state'], 'replace')
        replacement = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        self.finish(replacement, [dict(ref='m1')])

    def test_request_rows_at_480000_control_c1_with_qualifying_reading_rows(self):
        route = self.case.read_records()['review_route']['route']
        rows = []
        for kind, level, over in (('reading', 120000, 0), ('request', 480000, 1), ('final', None, 0)):
            row = capacity._create_profile_row(kind, level)
            row.update(attempts=4, completed_attempts=4, measurement_attempts=4,
                       at_or_over_limit=over, largest_thinking_tokens=100, largest_output_tokens=138371 if over else 1000)
            rows.append(row)
        profile = capacity.read_output_profile({}, route)
        profile.update(rows=rows, digest=digest(rows))
        logical = protocol.build_packet(self.case.read_records(), self.case.artifacts, None, 'bar', 'first')
        with patch.object(capacity, 'read_output_profile', return_value=profile):
            admission = session.check_v4_admission(self.case.read_records(), self.case.artifacts, route, 'bar', logical)
        self.assertEqual(admission['state'], 'record', {key: value for key, value in admission.items() if key not in ('inventory', 'bodies')})
        task = admission['capacity_plan']['task']['request']
        self.assertEqual(task['state'], 'over_limit_expected')
        self.assertEqual(task['sample_size'], 4)
        self.assertEqual(task['at_or_over_limit_share'], .25)
        self.assertIsNone(task['borrowed_kind'])
        self.assertTrue(task['count_carried_state'] if 'count_carried_state' in task else admission['capacity_plan']['measure']['count_carried_state'])

    def test_running_v2_and_v3_continuations_keep_exact_check_bytes(self):
        from research_harness.check_mode import check_mutation
        version = self.add_sources([2000])[0]
        for number, rules in enumerate((bar_sources.PROTOCOL, bar_sources.PROTOCOL_V3)):
            reviewer = 'first' if number == 0 else 'second'
            with patch.object(protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,)), patch.object(bar_sources, 'SESSION_PROTOCOL', rules):
                assignment = self.case.assign('bar', reviewer, identifier='legacy-%d' % number)
                output = self.case.build_review_output('bar')
                output['value'].update(status='unresolved', evidence=[])
                output['source_requests'] = [dict(id='text', kind='source', version_id=version, depth='fulltext')]
                invoke_codex(self.case, assignment['id'], output)
                payload = dict(id='continued-%d' % number, role='bar', dossier_id=None, route_id='route',
                    reviewer_id=reviewer, author_id='author', context=dict(prior_assignment_id=assignment['id']))
                responses = []
                for preference in ((bar_sources.PROTOCOL_V3,), (session.PROTOCOL, bar_sources.PROTOCOL_V3)):
                    with patch.object(protocol, 'NEW_SESSION_RULES', preference):
                        responses.append(check_mutation(self.case.store, protocol.record_assignment, payload,
                            expected_revision=self.case.store.revision, request_id='check-%d' % number, bounded_payload=payload))
                self.assertEqual(responses[0], responses[1])

    def test_thousand_sources_are_one_count_without_delivered_rows_in_request(self):
        from test_review_session_v4_record import build_store, build_turn
        records = dict(self.case.read_records(), **build_store(self.case.artifacts, 1000, 50))
        route = self.case.read_records()['review_route']['route']
        logical = protocol.build_packet(self.case.read_records(), self.case.artifacts, None, 'bar', 'first')
        admission = session.check_v4_admission(records, self.case.artifacts, route, 'bar', logical)
        self.assertEqual(admission['state'], 'record', {key: value for key, value in admission.items() if key not in ('inventory', 'bodies')})
        inventory = admission['inventory']['inventory']
        for row in inventory['units']:
            self.case.artifacts.put(admission['inventory']['bodies'][row['sha256']], row['artifact']['media_type'])
        plan = admission['capacity_plan']
        units = [row for row in inventory['units'] if row['kind'] == 'fulltext']
        observations = [build_turn(unit, self.case.artifacts.read(unit['artifact']).decode(), number)
                        for number, unit in enumerate(units, 1)]
        state = session.build_session_state(inventory, observations, route, plan)['state']
        packet = session.build_session_packet(self.case.artifacts, route, logical, 'chain', 1001,
            inventory, state, plan, capacity.derive_plan_task_limits(plan, 'request'), 'request')
        self.assertEqual(packet['session_turn']['plan']['delivered']['sources'], 1000)
        self.assertEqual(packet['session_turn']['plan']['now'], [])
        self.assertNotIn('deliveries', packet['session_turn'])
        self.assertLess(len(json.dumps(packet)), 10000)
