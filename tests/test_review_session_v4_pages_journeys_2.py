"""Focused selections of the original test_review_session_v4_pages tests."""
from __future__ import annotations

import test_review_session_v4_pages as fixtures
from test_review_session_v4_pages import (
    capacity,
    composite,
    copy,
    digest,
    invoke_codex,
    patch,
    protocol,
    session,
)


class SessionPagesTests(fixtures.SessionPagesSupport):
    def test_astra_b10_spare_page_room_does_not_extend_exhausted_target_grants(self):
        from research_harness.errors import ResearchError

        self.add_sources([600000])
        def answer(number, current, packet):
            _, inventory, state = session.read_bound_session(self.case.artifacts, current)
            unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
            requests = [dict(id='initial-source', kind='unit', unit=unit['handle'])] if number == 0 else []
            remaining = state['allowances']['targets'][0]['characters'] - state['allowances']['targets'][0]['used']
            excerpts = [dict(unit=row['unit'], text=entry['content'][:6000], purpose='A retained comparison.', targets=['t1'])
                for row, entry in zip(packet['session_turn']['plan']['now'], packet['evidence'])
                if row.get('kind') == 'fulltext' and remaining >= 7000]
            self.respond(current, requests, excerpts)
        current = self.start(targets=9, request_answer=answer)
        _, inventory, state = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['kind'] == 'fulltext')
        for index, targets in enumerate((['t1'], ['t1', 't2'])):
            request = dict(schema_version=1, stage='request', notes='Page notes.', excerpts=[], settled_requests=[],
                requests=[dict(id='extra-%d' % index, kind='passage', unit=unit['handle'], anchor=None, characters=10000)])
            current = self.advance(current, request)
            packet = self.read_packet(current)
            self.assertTrue(packet['evidence'])
            _, _, before = session.read_bound_session(self.case.artifacts, current)
            output = dict(schema_version=1, stage='request', notes='Page notes.', settled_requests=[], requests=[],
                excerpts=[dict(unit=unit['handle'], text=packet['evidence'][0]['content'][:6000], purpose='The page comparison.', targets=targets)])
            with self.assertRaises(ResearchError) as caught:
                session.validate_final_turn_output(self.case.read_records(), self.case.artifacts, current, packet, output)
            self.assertEqual(caught.exception.details, dict(path='/excerpts', items=1, bound=0))
            current = self.advance(current, dict(output, excerpts=[]))
            _, _, after = session.read_bound_session(self.case.artifacts, current)
            self.assertEqual(after['excerpts'], before['excerpts'])
            self.assertEqual(after['allowances']['targets'], before['allowances']['targets'])
        self.finish_pages(current)

    def test_astra_b3_completed_high_low_and_ratio_successors_replay(self):
        with self.install_final_profile():
            current = self.start(targets=9)
        earlier = {}
        for index, tokens in enumerate((100000, 10000, 64000)):
            earlier[current['id']] = digest(self.case.read_records()['review_assignment'][current['id']])
            previous = current['session_chain']['final_page_plan']['digest']
            self.invoke_usage(current, self.answer(current), tokens, room=30000 if index == 2 else None)
            current = self.case.assign('bar', 'first', identifier='adapt-%d' % index, prior_assignment_id=current['id'])
            reference = current['session_chain']['final_page_plan']
            successor = protocol._read_json(self.case.artifacts, reference['artifact'])
            self.assertEqual(successor['replaces'], previous)
            self.assertEqual(successor['cause']['kind'], 'ratio' if index == 2 else 'level')
            self.assertTrue(successor['cause']['completed'])
        self.finish_pages(current)
        records = self.case.read_records()
        for key, expected in earlier.items():
            self.assertEqual(digest(records['review_assignment'][key]), expected)

    def test_astra_b9_multipart_argument_resumes_pending_page_and_cites_handle(self):
        current = self.start()
        targets = self.read_packet(current)['session_final']['page']['targets']
        current = self.advance(current, dict(stage='material', title='Argument', part=1, text='First.', more=True))
        self.assertEqual(self.read_packet(current)['session_final']['page']['targets'], targets)
        current = self.advance(current, dict(stage='material', title='Argument', part=2, text='Last.', more=False))
        output = self.answer(current, [dict(ref='m1')])
        # The closing answer owns overall evidence; per-target findings can cite it too.
        first = output['targets'][0]['fields']
        for path in list(first):
            if path.endswith('/evidence'):
                first[path] = [dict(ref='m1')]
        current = self.advance(current, output)
        _, _, record = self.finish_pages(current)
        result = composite.authenticate_composite(self.case.read_records(), self.case.artifacts, record)
        self.assertTrue(any(self.case.artifacts.read(row['evidence'][0]) == b'First.Last.'
            for row in result['value']['objection_findings'] if row['evidence'][0].get('sha256')))

    def test_changed_plan_targets_and_output_fail_composite_authentication(self):
        from research_harness.errors import ResearchError
        final, _, record = self.finish_pages(self.start())
        records = self.case.read_records()
        page_id = record['pages'][0]['assignment_id']
        for mutation in ('plan', 'target', 'output'):
            changed = copy.deepcopy(records)
            page = changed['review_assignment'][page_id]
            if mutation == 'plan':
                reference = page['session_chain']['final_page_plan']
                value = protocol._read_json(self.case.artifacts, reference['artifact'])
                value['turns'][0]['targets'].reverse()
                reference.update(artifact=protocol._put_json(self.case.artifacts, value), digest=digest(value))
            elif mutation == 'target':
                packet = self.read_packet(page)
                packet['session_final']['page']['targets'] = record['pages'][1]['targets']
                page['packet'] = protocol._put_json(self.case.artifacts, packet)
            else:
                attempt = changed['review_attempt'][record['pages'][0]['attempt_id']]
                output = protocol._read_json(self.case.artifacts, attempt['output'])
                output['targets'][0]['sentence'] = 'Changed after recording.'
                attempt['output'] = protocol._put_json(self.case.artifacts, output)
            with self.subTest(mutation=mutation), self.assertRaises(ResearchError):
                composite.authenticate_composite(changed, self.case.artifacts, record)

    def test_page_cites_text_delivered_on_turn_three_and_composite_audit_credits_it(self):
        self.add_sources([4000, 4000])
        delivered = []
        def answer(number, current, packet):
            plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
            units = [row for row in inventory['units'] if row['kind'] == 'fulltext']
            requests = [dict(id='source-%d' % number, kind='unit', unit=units[number]['handle'])] if number < 2 else []
            if packet['session_turn']['turn'] == 3:
                delivered.extend(row['unit'] for row in packet['session_turn']['plan']['now'] if row.get('kind') == 'fulltext')
            self.respond(current, requests)
        current = self.start(request_answer=answer)
        self.assertEqual(len(delivered), 1)
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        unit = next(row for row in inventory['units'] if row['handle'] == delivered[0])
        from research_harness.literature import import_bundle
        from research_harness.reading import record_reading
        version = unit['identity']['version_id']
        capture = self.case.read_records()['work'][version]['fulltexts'][0]
        bundle = self.case.bundle(version, capture=capture, bundle_id='citation-bundle')
        self.case.mutate(import_bundle, bundle)
        self.case.mutate(record_reading, self.case.full_note(bundle, note_id='citation-reading'))
        output = self.answer(current)
        for path in list(output['targets'][0]['fields']):
            if path.endswith('/evidence'):
                output['targets'][0]['fields'][path] = [dict(ref=unit['handle'], start=0, end=20)]
        current = self.advance(current, output)
        self.finish_pages(current)

    def test_page_floor_retries_then_decision_stop(self):
        from research_harness import review_failure_class as failures
        current = self.start()
        levels = []
        for number in range(20):
            binding = session.read_session_binding(self.read_packet(current))
            levels.append(len(binding.get('page', {}).get('targets', [])))
            step = self.fail_capacity(current)
            if step['state'] == 'replace':
                current = self.case.mutate(protocol.record_assignment, step['details']['recovery']['payload'])['result']
            elif step['state'] == 'stop':
                self.assertEqual(step['code'], 'review_output_over_cap')
                self.assertEqual(step['details']['recovery']['kind'], 'decision')
                break
            else:
                self.assertEqual(step['state'], 'run', step)
        else:
            self.fail('The floor never stopped')
        self.assertEqual(levels[-2:], [1, 1])

    def test_refused_closing_replacement_keeps_page_plan_and_notice(self):
        from research_harness.review_failure_class import plan_after_failure
        current = self.start()
        while 'closing' not in self.read_packet(current).get('session_final', {}):
            current = self.advance(current)
        frozen = self.read_packet(current)
        output = self.answer(current)
        output['unexpected'] = True
        invoke_codex(self.case, current['id'], output)
        step = plan_after_failure(self.case.read_records(), self.case.artifacts, current['id'])
        self.assertEqual(step['state'], 'replace', step)
        replacement = self.case.mutate(protocol.record_assignment, step['payload'])['result']
        self.assertIn('output_refusal', self.read_packet(replacement))
        self.assertEqual(frozen['session_final'], self.read_packet(replacement)['session_final'])
        self.finish_pages(replacement)

    def test_single_target_at_allowance_condenses_under_frozen_final_limits_then_records(self):
        current = self.start_condensing_session()
        self.assertIn('session_combine', self.read_packet(current))
        plan, inventory, state = session.read_bound_session(self.case.artifacts, current)
        self.assertLessEqual(state['allowances']['targets'][0]['characters'] - state['allowances']['targets'][0]['used'], 1)
        bound = self.read_packet(current)['session_combine']['capacity']
        self.assertNotIn('combine', plan['task'])
        self.assertEqual(bound['request_bound'], plan['task']['final']['request_bound']['text_characters'])
        self.assertLessEqual(bound['answer_bound'], self.read_packet(current)['session_combine']['block']['characters'] // 4)
        with patch.object(capacity, 'read_output_profile', side_effect=AssertionError('Live prior during authentication')):
            self.assertTrue(protocol.authenticate_attempt(self.case.read_records(), self.case.artifacts,
                self.case.read_records()['review_assignment'][current['history_assignment_id']],
                self.case.read_records()['review_attempt']['attempt-' + current['history_assignment_id']]))
        _, packets, record = self.finish_pages(current)
        self.assertTrue(record['closing']['condensing'])
        self.assertTrue(any('page' in row.get('session_final', {}) for row in packets))
