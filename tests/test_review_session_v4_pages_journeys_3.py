"""Focused selections of the original test_review_session_v4_pages tests."""
from __future__ import annotations

import test_review_session_v4_pages as fixtures
from test_review_session_v4_pages import (
    capacity,
    composite,
    decisions,
    digest,
    invoke_codex,
    json,
    patch,
    protocol,
    session,
)


class SessionPagesTests(fixtures.SessionPagesSupport):
    def test_astra_b9_pending_material_capacity_halves_text_without_splitting_targets(self):
        current = self.start()
        current = self.advance(current, dict(stage='material', title='Argument', part=1, text='First.', more=True))
        binding = self.read_packet(current)['session_final']
        replacement = self.replace_capacity(current)
        after = self.read_packet(replacement)['session_final']
        self.assertEqual(after['page'], binding['page'])
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, current)
        self.assertEqual(after['capacity']['answer_bound'], max(plan['task']['final']['smallest_answer_bound'],
            binding['capacity']['answer_bound'] // 2))
        current = self.advance(replacement, dict(stage='material', title='Argument', part=2, text='Last.', more=False))
        self.finish_pages(current)

    def test_astra_r2_split_seven_then_level_keeps_four_and_three_and_records(self):
        with self.install_final_profile(thinking=100):
            current = self.start(targets=7)
        current = self.replace_capacity(current)
        reference = current['session_chain']['final_page_plan']
        page_plan = protocol._read_json(self.case.artifacts, reference['artifact'])
        self.assertEqual([len(row['targets']) for row in page_plan['turns'] if row['kind'] == 'page'], [4, 3])
        self.assertEqual(page_plan['cause']['kind'], 'level')
        self.finish_pages(current)

    def test_astra_r3_split_seven_four_three_then_one_keeps_pending_requests_arguments_and_digests(self):
        self.add_sources([3000])
        with self.install_final_profile(99000, [(480000, 109000)]):
            current = self.start(targets=14)
        initial = self.read_packet(current)['session_final']['page']['targets']
        self.assertEqual(len(initial), 7)
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        request = dict(schema_version=1, stage='request', notes='Current notes.', excerpts=[], settled_requests=[],
                       requests=[dict(id='pending-source', kind='unit', unit=unit['handle'])])
        self.invoke_usage(current, request)
        current = self.case.assign('bar', 'first', identifier='pending-seven', prior_assignment_id=current['id'])
        self.assertTrue(self.read_packet(current)['evidence'])
        earlier = {key: digest(row) for key, row in self.case.read_records()['review_assignment'].items()}
        current = self.replace_capacity(current)
        reference = current['session_chain']['final_page_plan']
        ancestors = [protocol._read_json(self.case.artifacts, row['artifact']) for row in reference['predecessors']]
        divided = next(row for row in ancestors if row.get('cause', {}).get('kind') == 'split')
        groups = [row['targets'] for row in divided['turns'] if row['kind'] == 'page' and row.get('split_of') is not None]
        self.assertEqual([len(row) for row in groups], [4, 3])
        self.assertLessEqual(len(self.read_packet(current)['session_final']['page']['targets']), 1)
        self.assertTrue(self.read_packet(current)['evidence'])
        self.steady_output_tokens = 64000
        current = self.advance(current, dict(stage='material', title='Split argument', part=1, text='First.', more=True))
        self.assertEqual(self.read_packet(current)['session_final']['material_request']['part'], 2)
        current = self.advance(current, dict(stage='material', title='Split argument', part=2, text='Last.', more=False))
        final, packets, record = self.finish_pages(current)
        for packet in packets:
            page = packet.get('session_final', {}).get('page')
            if page:
                self.assertLessEqual(len(page['targets']), 1)
                if set(page['targets']) <= set(initial):
                    self.assertTrue(any(set(page['targets']) <= set(group) for group in groups))
        self.assertEqual(len([target for row in record['pages'] for target in row['targets']]), 14)
        records = self.case.read_records()
        for key, expected in earlier.items():
            self.assertEqual(digest(records['review_assignment'][key]), expected)

    def test_condensing_capacity_halves_block_then_records(self):
        current = self.start_condensing_session()
        while len(self.read_packet(current)['session_combine']['block']['entries']) < 2:
            current = self.advance(current)
        before = self.read_packet(current)['session_combine']['block']['characters']
        current = self.replace_capacity(current)
        self.assertLess(self.read_packet(current)['session_combine']['block']['characters'], before)
        self.finish_pages(current)

    def test_incident_opus_max_five_sources_records_bar_and_reports_final_turns(self):
        from research_harness import review_claude_transport as claude
        from test_research_claude_transport import clean_stream, completed
        from v7_capacity_fixtures import build_route
        self.add_sources([30000, 45000, 60000, 75000, 83539])
        route = build_route('claude_cli_v1', model='claude-opus-5-5', effort='max')
        route['id'] = 'opus'
        answer = [None]
        def respond(selected, request, credential):
            from research_harness.review_excerpts import read_sent_packet
            packet = read_sent_packet(request)
            output = (dict(allowed_control=packet['allowed_control'], evidence_control=packet['evidence_control'], excluded_controls=[])
                      if 'allowed_control' in packet else answer[0])
            events = clean_stream(request, output=json.dumps(output), model=route['model'])
            events[-1]['usage']['output_tokens'] = 64000 if 'allowed_control' not in packet else 900
            with patch.object(claude, '_run_owned', return_value=completed(events)):
                return claude.send_request(selected, request, credential)
        with patch.object(claude, '_cli', return_value=('/fixture/claude', 'fixture-version')), patch.object(
                protocol.transport, 'send_request', side_effect=respond):
            self.case.mutate(protocol.record_route, route)
            self.case.mutate(protocol.probe_route, dict(id='opus-probe', route_id='opus'), credential='test-only')
            current = self.case.mutate(protocol.record_assignment, dict(id='opus-first', route_id='opus', role='bar',
                dossier_id=None, reviewer_id='first', author_id='author', context=self.case.deliver_supporting('first')))['result']
            final_forms = []
            for number in range(100):
                packet = self.read_packet(current)
                plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
                binding = session.read_session_binding(packet)
                request = protocol.build_assignment_request(self.case.read_records(), self.case.artifacts, current)
                self.assertLessEqual(capacity.measure_request(route, request)['text_characters'], binding['capacity']['request_bound'])
                if 'session_turn' in packet:
                    requests = [dict(id='source-' + row['handle'], kind='unit', unit=row['handle'])
                                for row in inventory['units'] if row['kind'] == 'fulltext' or row['kind'] == 'abstract'
                                and row['artifact']['sha256'] == self.case.supporting['sha256']] if number == 0 else []
                    excerpts = []
                    for row, entry in zip(binding['plan']['now'], packet['evidence']):
                        if row.get('kind') == 'fulltext':
                            excerpts.append(dict(unit=row['unit'], text=entry['content'][:6000], purpose='Compare the field standard.', targets=['t1']))
                    answer[0] = dict(schema_version=1, stage='request', notes='n' * binding['allowances']['notes'],
                        excerpts=excerpts, requests=requests, settled_requests=[])
                else:
                    final_forms.append(session.find_session_form(packet))
                    answer[0] = self.case.build_review_output('bar')
                    if 'page_plan_digest' in binding:
                        answer[0] = self.answer(current)
                self.case.mutate(protocol.invoke_assignment, dict(id='opus-attempt-%d' % number, assignment_id=current['id']), credential='test-only')
                if 'session_final' in packet and 'page_plan_digest' not in binding or 'closing' in binding:
                    output, record = composite.read_final_output(self.case.read_records(), self.case.artifacts, current)
                    self.case.mutate(decisions.record_value_review, dict(output, id='opus-recorded', dossier_id=None, assignment_id=current['id']))
                    from research_harness.openness_final_pages import measure_page_room
                    limits = session.derive_session_task_limits(self.case.read_records(), self.case.artifacts, current, 'final')
                    room = measure_page_room(self.case.read_records(), self.case.artifacts, current, plan, limits)
                    print('Opus max: page_room=%d final_turns=%s allocation_forecast=%s' %
                        (room, final_forms, capacity.count_capacity_final_turns(room, plan['allocation']['targets'],
                         plan['allocation']['notes'], limits['target_allowance'])))
                    break
                current = self.case.mutate(protocol.record_assignment, dict(id='opus-next-%d' % number, route_id='opus', role='bar',
                    dossier_id=None, reviewer_id='first', author_id='author', context=dict(prior_assignment_id=current['id'])))['result']
            else:
                self.fail('The Opus fixture did not reach its bar')
        self.assertEqual(len(self.case.read_records()['value_review']), 1)

    def test_refused_page_replaced_at_same_level_with_notice_then_records(self):
        from research_harness.review_failure_class import plan_after_failure
        current = self.start()
        original = self.read_packet(current)
        output = self.answer(current)
        output['targets'][0]['sentence'] = 'x' * 301
        invoke_codex(self.case, current['id'], output)
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace', step)
        current = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        self.assertEqual(self.read_packet(current)['session_final'], original['session_final'])
        self.assertIn('output_refusal', self.read_packet(current))
        self.finish_pages(current)

    def test_single_request_v4_packet_prompt_and_plan_bytes_match_base(self):
        current = self.case.assign('bar', 'first', identifier='single')
        self.assertEqual(digest(self.read_packet(current)), '529f1ce6c61b64972e327f03033a645a6f59d6d3e05e93ee69693433574bd68a')
        self.assertEqual(digest(current['prompt']), '3affb99c835a3c2df5cc6a607b1a66beecb76051488a57b31b5e10304c3b39ca')
        self.assertEqual(current['capacity_plan']['digest'], 'cf0caa6c49beedcfe34174edb04a27c61afbef2318449e4a178bed2fabd58700')
        self.respond(current)
        final = self.case.assign('bar', 'first', identifier='single-final', prior_assignment_id=current['id'])
        self.assertEqual(digest(self.read_packet(final)), 'e00daff39154c00f0255a932bc020c8ea790e6d30cd9956d25def9817c7ef00b')
        self.assertEqual(digest(final['prompt']), '974a172a844426e617e902091f5f4e5eac4070d2c97e16648323e7ca0bc758d5')

    def test_terminal_page_accounts_for_delivered_source_and_composite_part_citation(self):
        self.add_sources([3000])
        current = self.start()
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        from research_harness.literature import import_bundle
        from research_harness.reading import record_reading
        version = unit['identity']['version_id']
        capture = self.case.read_records()['work'][version]['fulltexts'][0]
        bundle = self.case.bundle(version, capture=capture, bundle_id='terminal-bundle')
        self.case.mutate(import_bundle, bundle)
        self.case.mutate(record_reading, self.case.full_note(bundle, note_id='terminal-reading'))
        request = dict(schema_version=1, stage='request', notes='Page notes.', excerpts=[], settled_requests=[],
                       requests=[dict(id='terminal-source', kind='unit', unit=unit['handle'])])
        current = self.advance(current, request)
        delivered = self.read_packet(current)['session_final']['plan']['now'][0]
        output = self.answer(current)
        for path in list(output['targets'][0]['fields']):
            if path.endswith('/evidence'):
                output['targets'][0]['fields'][path] = [dict(ref=unit['handle'], part=delivered['part'], start=0, end=20)]
        current = self.advance(current, output)
        _, _, state = session.read_bound_session(self.case.artifacts, current)
        self.assertEqual(state['pending_requests'], [])
        self.assertTrue(any(row['unit'] == unit['handle'] and row['part'] == delivered['part'] for row in state['deliveries']))
        self.finish_pages(current)
