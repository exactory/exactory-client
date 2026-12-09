"""Focused selections of the original test_review_parts_v3 tests."""
from __future__ import annotations

import test_review_parts_v3 as fixtures
from test_review_parts_v3 import (
    ResearchError,
    capacity,
    copy,
    digest,
    json,
    legacy,
    make_turn_output,
    math,
    parts,
    patch,
    protocol,
)


class RecordedSeriesTests(fixtures.RecordedSeriesTests):
    def test_late_cards_beyond_reserve_keep_contradictions_after_condensing(self):
        from research_harness.review_refusal import evidence_arrays
        import codex_route_fixtures
        original_response = codex_route_fixtures.build_codex_response
        def keep_level(route, request, output):
            response = original_response(route, request, output)
            response['usage']['output_tokens'] = route['configuration']['max_output_tokens'] // 2
            return response
        patcher = patch.object(codex_route_fixtures, 'build_codex_response', side_effect=keep_level)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.oversized(count=1, characters=17000, limit=1300000)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        self.invoke(first)
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, first)
        level = plan['task']['read']['material_allowance']
        late_reserve = plan['allocation']['late_unit_reserve']
        block_room = min(plan['allocation']['rooms']['combine'], plan['task']['combine']['material_allowance'])
        count = math.ceil((late_reserve + block_room + 15000) / plan['allocation']['entry_sizes']['card'])
        sentence = 'No finite case supports the target conclusion.'
        for index in range(count):
            self.append_search('late-evidence-' + str(index), level - 1000, sentence)
        assignment = self.assign('late-overflow', first['id'])
        contradiction, condensing, observed_reads = None, [], []
        for index in range(180):
            packet = self.packet(assignment)
            header = packet[legacy.KEY]
            if header['kind'] == 'final':
                break
            output = make_turn_output(packet)
            inventory = legacy.read_inventory(self.case.artifacts, header['inventory'])
            if header['kind'] == 'read':
                observed_reads.append(dict(cards=packet[parts.GROUPS_KEY]))
                for card in output['cards']:
                    group = card['group']
                    if group['late'] and group['late_reserve_before'] + group['entry_characters'] > late_reserve:
                        for row, start, end in parts._list_interval_units(inventory, group['first'], group['last']):
                            left, right = parts._find_text_offset(row, start), parts._find_text_offset(row, end)
                            if sentence in row['text'][left:right]:
                                target = header['targets'][0]['id']
                                card['bearing'] = [dict(target=target, relation='contradicts', reason='The delivered passage refutes the inference.')]
                                card['statements'] = [dict(unit=row['handle'], text=sentence, why='The conclusion is expressly rejected.')]
                                output['unborne'] = [value for value in output['unborne'] if value['target'] != target]
                                contradiction = dict(card=group['handle'], unit=row['handle'], text=row['text'])
                    card['summary'] = 'x'
                    remaining = group['characters'] - capacity.measure_capacity_value(self.case.read_records()['review_route']['route'], card)
                    self.assertGreaterEqual(remaining, 0)
                    card['summary'] += 'x' * remaining
            elif header.get('mode') == 'condense':
                condensing.extend(parts._read_value(self.case.artifacts, header['block_artifact'])['entries'])
            self.invoke(assignment, output)
            assignment = self.assign('overflow-turn-' + str(index), assignment['id'])
        else:
            self.fail('Late overflow did not finish.')
        self.assertIsNotNone(contradiction)
        state = parts.observe_series(self.case.read_records(), self.case.artifacts, assignment['id'])
        state = parts.build_series_state(state)
        card = next(row for row in state['cards'] if row['id'] == contradiction['card'])
        self.assertEqual(card['output']['bearing'][0]['relation'], 'contradicts')
        self.assertTrue(card['statements'])
        self.assertIn(contradiction['card'], condensing)
        self.assertNotIn(contradiction['card'], state['entries'])
        paid = sum(parts.compute_card_allowance(plan, turn['cards'])['late_unit_reserve'] for turn in observed_reads)
        beyond = sum(parts.compute_card_allowance(plan, turn['cards'])['late_characters_beyond_reserve'] for turn in observed_reads)
        self.assertEqual(state['late_unit_reserve'], paid)
        self.assertEqual(state['late_characters_beyond_reserve'], beyond)
        self.assertLessEqual(paid, late_reserve)
        self.assertGreater(beyond, block_room)
        block = next(row for row in state['combinations'] if row.get('mode') == 'condense' and contradiction['card'] in row['block']['entries'])
        start = contradiction['text'].index(sentence)
        self.invoke(assignment, dict(kind='requests', source_requests=[], unit_requests=[
            dict(unit=block['id'], entries=True), dict(unit=contradiction['card']), dict(unit=contradiction['unit'], start=start, end=start + len(sentence))]))
        answering = self.assign('archived-answer', assignment['id'])
        deliveries = self.packet(answering)['review_parts_requests']
        block_delivery, card_delivery = deliveries[:2]
        self.assertEqual(json.loads(card_delivery['text']), card['output'])
        self.assertEqual(json.loads(block_delivery['text'])['entries'], block['block']['entries'])
        output = self.final_output()
        for array in evidence_arrays(output):
            array[:] = [dict(ref=contradiction['unit'], start=start, end=start + len(sentence)), dict(ref=card_delivery['unit'])]
        self.invoke(answering, output)
        attempt, expanded = protocol.read_assignment_output(self.case.read_records(), self.case.artifacts, answering['id'])
        self.case.mutate(__import__('research_harness.research_decisions', fromlist=['record_value_review']).record_value_review,
            dict(expanded, id='late-reviewed', dossier_id=None, assignment_id=answering['id']))
        self.assertTrue(legacy.verify_series(self.case.read_records(), self.case.artifacts, answering['id'])['complete'])

    def test_middle_unit_text_mutation_fails_series_verification(self):
        self.oversized(count=10, characters=2000, limit=1300000)
        # Task admission is explicit here so this regression exercises a recorded
        # read even on classes whose single request starts above this small input.
        from test_review_output_profile import build_row
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        packet = self.packet(first)
        self.assertEqual(packet[legacy.KEY]['protocol'], parts.PROTOCOL)
        changed = copy.deepcopy(packet)
        texts = [index for index, value in enumerate(changed[parts.MATERIAL_KEY]) if isinstance(value, str)]
        self.assertGreater(len(texts), 2)
        index = texts[len(texts) // 2]
        changed[parts.MATERIAL_KEY][index] = changed[parts.MATERIAL_KEY][index].replace('x', 'z', 1)
        changed['digest'] = digest({key: value for key, value in changed.items() if key != 'digest'})
        with self.assertRaises(ResearchError):
            parts.validate_turn_output(self.case.read_records(), self.case.artifacts, first,
                                       changed, make_turn_output(changed))
        _, final = self.finish_series(first)
        self.record_final(final)
        records = self.case.read_records()
        changed_assignment = records['review_assignment'][first['id']]
        changed_assignment['packet'] = parts._put_value(self.case.artifacts, changed)
        changed_assignment['packet_digest'] = changed['digest']
        self.assertFalse(legacy.verify_series(records, self.case.artifacts, final['id'])['complete'])

    def test_multipart_material_resumes_pending_final_and_authenticates(self):
        self.oversized(count=1, characters=50000, limit=1300000)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        _, final = self.finish_series(first)
        self.invoke(final, dict(stage='material', title='A finite argument', part=1,
                                text='The first part establishes the finite case.', more=True))
        second = self.assign('material-second', final['id'])
        before = self.packet(second)[legacy.KEY]['capacity']
        self.cap_attempt(second, 'material-at-cap')
        recovery = capacity.plan_capacity_recovery(self.case.read_records(), self.case.artifacts, second, 'output_over_cap')
        self.assertEqual(recovery['kind'], 'replace', recovery)
        second = self.case.mutate(protocol.record_assignment, recovery['payload'])['result']
        after = self.packet(second)[legacy.KEY]['capacity']
        self.assertEqual(after['material_allowance'], before['material_allowance'])
        self.assertEqual(after['answer_bound'], before['answer_bound'] // 2)
        self.assertEqual(self.packet(second)['review_parts_material_request']['part'], 2)
        self.invoke(second, dict(stage='material', title='A finite argument', part=2,
                                 text='The second part closes the argument.', more=False))
        answered = self.assign('material-final', second['id'])
        from research_harness.review_handles import expand_handles
        expanded = expand_handles(self.packet(answered), dict(evidence=[dict(ref='m1')]),
                                  artifacts=self.case.artifacts, assignment=answered)
        self.assertEqual(self.case.artifacts.read(expanded['evidence'][0]),
            b'The first part establishes the finite case.The second part closes the argument.')
        from research_harness.review_refusal import evidence_arrays
        output = self.final_output()
        for array in evidence_arrays(output):
            array.append(dict(ref='m1'))
        self.record_final(answered, output)
        self.assertTrue(legacy.verify_series(self.case.read_records(), self.case.artifacts, answered['id'])['complete'])

    def test_read_capacity_recovery_reaches_each_level_and_the_floor_decision(self):
        assignment = self.start_grouped_series()
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, assignment)
        levels = [row['material_allowance'] for row in plan['task']['read']['levels']]
        seen = []
        for index in range(len(levels) + 1):
            current = self.packet(assignment)[legacy.KEY]['capacity']['material_allowance']
            seen.append(current)
            self.cap_attempt(assignment, 'cap-level-' + str(index))
            recovery = capacity.plan_capacity_recovery(self.case.read_records(), self.case.artifacts, assignment, 'output_over_cap')
            if current == levels[-1]:
                self.assertEqual(recovery['kind'], 'decision', recovery)
                self.assertEqual(recovery['details']['handler'], 'parts_v3')
                self.assertTrue(recovery['then'])
                break
            self.assertEqual(recovery['kind'], 'replace', recovery)
            replacement = self.case.mutate(protocol.record_assignment, recovery['payload'])['result']
            self.assertEqual(replacement['route_id'], assignment['route_id'])
            assignment = replacement
        self.assertEqual(seen, levels[levels.index(seen[0]):])

    def test_real_shape_7500000_cited_search_characters_have_bounded_frames(self):
        from ci.capacity_packet_inventory import read_packet_registry, validate_packet
        self.oversized(count=10, characters=750000, limit=1300000)
        first = self.assign()
        turns, final = self.finish_series(first)
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, first)
        route = self.case.read_records()['review_route']['route']
        for assignment in turns + [final]:
            packet = self.packet(assignment)
            kind = packet[legacy.KEY]['kind']
            frame = {key: value for key, value in packet.items() if key not in (
                legacy.KEY, legacy.STATE_KEY, parts.MATERIAL_KEY, parts.GROUPS_KEY, parts.CONTEXT_KEY,
                parts.SERIES_MARKER, 'review_parts_requests', 'review_parts_material_request', 'digest')}
            self.assertLessEqual(capacity.measure_capacity_value(route, frame), plan['frame'][kind]['bound'])
            self.assertEqual(validate_packet('result', packet, read_packet_registry(),
                request_limit_characters=packet[legacy.KEY]['capacity']['request_bound']['text_characters']), [])
        self.record_final(final)

    def test_recorded_v2_continuation_is_identical_under_either_admission_order(self):
        from review_parts_fixtures import make_output
        self.oversized(count=8, characters=200000, limit=1300000)
        with patch.object(legacy, 'NEW_SERIES_PROTOCOLS', (legacy.PROTOCOL,)):
            first = self.assign()
        self.assertEqual(self.packet(first)[legacy.KEY]['protocol'], legacy.PROTOCOL)
        self.invoke(first, make_output(self.packet(first)))
        logical = legacy.read_logical_packet(self.case.artifacts, self.packet(first)[legacy.KEY])
        value = dict(first, id='same-next-id', context=dict(prior_assignment_id=first['id']))
        base = protocol.canonical_prompt('result', orchestration='problem_creation', excerpts=True)
        outputs = []
        for order in ((legacy.PROTOCOL,), (parts.PROTOCOL, legacy.PROTOCOL)):
            with patch.object(legacy, 'NEW_SERIES_PROTOCOLS', order):
                outputs.append(legacy.prepare_packet(self.case.read_records(), self.case.artifacts, value,
                    self.case.read_records()['review_route']['route'], logical, base, []))
        self.assertEqual(legacy.render_json(outputs[0]), legacy.render_json(outputs[1]))
        self.assertEqual(outputs[1][legacy.KEY]['protocol'], legacy.PROTOCOL)

    def test_refused_read_delivers_less_and_refused_final_keeps_its_level(self):
        first = self.start_grouped_series()
        bad = self.output(first)
        bad['cards'].pop()
        result = self.invoke(first, bad)
        self.assertEqual(result['output_refusal']['code'], 'invalid_value_review')
        payload = dict(id='read-refusal', role=first['role'], route_id=first['route_id'],
            dossier_id=None, reviewer_id=first['reviewer_id'], author_id=first['author_id'],
            context=dict(output_refusal=dict(assignment_id=first['id'])))
        replacement = self.case.mutate(protocol.record_assignment, payload)['result']
        self.assertLess(self.packet(replacement)[legacy.KEY]['unit_characters'], self.packet(first)[legacy.KEY]['unit_characters'])
        turns, final = self.finish_series(replacement)
        result = self.invoke(final, dict(stage='result'))
        self.assertIn('output_refusal', result)
        payload.update(id='final-refusal', context=dict(final['context'], output_refusal=dict(assignment_id=final['id'])))
        answered = self.case.mutate(protocol.record_assignment, payload)['result']
        self.assertEqual(self.packet(answered)[legacy.KEY]['capacity']['material_allowance'],
                         self.packet(final)[legacy.KEY]['capacity']['material_allowance'])
        self.assertEqual(self.packet(answered)[legacy.STATE_KEY], self.packet(final)[legacy.STATE_KEY])
        self.record_final(answered)
