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
    def test_result_final_names_bindings_places_sources_and_arguments(self):
        """Exercise the four reference members through a single recorded final."""
        self.oversized(count=1, characters=50000, limit=1300000)
        sources = [self.case.metadata(number) for number in (91, 92)]
        for source, text in zip(sources, ('First optional capture.', 'Second optional capture.')):
            self.case.capture(source, pdf_text=text)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        turns, final = self.finish_series(first)
        header = self.packet(final)[legacy.KEY]
        logical = legacy.read_logical_packet(self.case.artifacts, header)
        inventory = legacy.read_inventory(self.case.artifacts, header['inventory'])

        with self.subTest(rule='B6'):
            self.assertEqual(header.get('binding_values'),
                             {'/stage': 'result', '/value/bar_ids': logical['bar_ids']})
        places = {row['path']: row for row in header.get('places', {}).get('rows', [])}
        with self.subTest(rule='B7'):
            self.assertEqual(places['/bars']['entries'], 2)
            own = places['/own_bars']['units'][0]
            self.assertIn(own, places['/bars']['units'])
            self.assertNotIn('/material_objections', places)
        with self.subTest(rule='B8'):
            optional = [row for row in inventory['units'] if not row['required']
                        and row['source']['kind'] in ('fulltext', 'abstract')]
            expected = [dict(unit=row['handle'], version_id=row['source']['identity']['version_id'],
                             depth=row['source']['kind'], characters=len(row['text'])) for row in optional]
            self.assertTrue(set(sources) <= {row['version_id'] for row in expected})
            self.assertEqual(header.get('sources'), dict(total=len(expected), rows=expected))

        own = (places['/own_bars']['units'][0] if '/own_bars' in places else
               next(row['handle'] for row in inventory['units'] if row['digest'] == digest(logical['own_bars'][0])))
        self.invoke(final, dict(kind='requests', unit_requests=[dict(unit=own)], source_requests=[]))
        delivery = self.assign('own-bar', final['id'])
        self.assertEqual(self.packet(delivery)['review_parts_requests'][0]['unit'], own)
        argument = dict(stage='material', title='Finite argument', part=1, text='A short justification.', more=False)
        self.invoke(delivery, argument)
        resumed = self.assign('argument-complete', delivery['id'])
        final_header = self.packet(resumed)[legacy.KEY]
        with self.subTest(rule='B9'):
            self.assertEqual(final_header.get('arguments'),
                             dict(total=1, rows=[dict(handle='m1', title=argument['title'], parts=1)]))

        output = self.final_output()
        for pointer, value in final_header.get('binding_values', {}).items():
            if pointer == '/stage':
                output['stage'] = value
            else:
                output['value']['bar_ids'] = value
        self.record_final(resumed, output)
        members = {row['id'] for row in turns + [final, delivery, resumed]}
        for attempt in self.case.read_records()['review_attempt'].values():
            if attempt['assignment_id'] in members:
                self.assertTrue(attempt['preflight']['plan_comparison']['fits'])

    def test_scientific_check_verifies_quotes_and_final_receives_contradiction(self):
        first = self.start_grouped_series()
        assignment, condensed, enlarged = first, False, False
        for number in range(20):
            packet = self.packet(assignment)
            header = packet[legacy.KEY]
            if header['kind'] == 'combine' and header.get('mode') == 'scientific':
                break
            output = make_turn_output(packet)
            if header['kind'] == 'read' and not enlarged:
                card = output['cards'][0]
                card['summary'] = 'x' * 12000
                card['depends_on'] = 'x' * 400
                card['questions'] = 'x' * 400
                card['statements'] = [dict(unit=card['group']['first']['unit'], text='x' * 3000, why='x' * 400) for _ in range(8)]
                card['bearing'] = [dict(target=target['id'], relation='context', reason='x' * 400) for target in header['targets'][:10]]
                borne = {row['target'] for row in card['bearing']}
                output['unborne'] = [row for row in output['unborne'] if row['target'] not in borne]
                self.assertGreater(capacity.measure_capacity_value(self.case.read_records()['review_route']['route'], card), card['group']['characters'])
                enlarged = True
            if header.get('mode') == 'condense':
                condensed = True
            self.invoke(assignment, output)
            assignment = self.assign('science-read-' + str(number), assignment['id'])
        self.assertTrue(condensed)
        self.assertEqual(packet[legacy.KEY]['kind'], 'combine')
        combination = dict(units=['u1'], question='Does this justify the claim?', view='It supports the claim.',
                           read=[dict(unit='u1', start=0, end=1000)])
        self.invoke(assignment, dict(kind='combine', turn=packet[legacy.KEY]['turn'],
                                     combinations=[combination], rest='No other interactions.'))
        checked = self.assign('science-check', assignment['id'])
        packet = self.packet(checked)
        identifier = packet[legacy.KEY]['check_combinations'][0]
        output = dict(kind='check', turn=packet[legacy.KEY]['turn'], findings=[dict(
            combination=identifier, finding='The inspected evidence contradicts the initial view.',
            effect='contradicts', statements=[dict(unit='u1', text='x' * 30, why='An inspected quotation.')])])
        malformed = copy.deepcopy(output)
        malformed['findings'][0]['statements'] = 'unverified text'
        with self.assertRaises(ResearchError):
            parts.validate_turn_output(self.case.read_records(), self.case.artifacts, checked, packet, malformed)
        delta = parts.validate_turn_output(self.case.read_records(), self.case.artifacts, checked, packet, output)
        self.assertEqual(len(delta['findings'][0]['statements']), 1)
        self.invoke(checked, output)
        final = self.assign('science-final', checked['id'])
        self.assertEqual(self.packet(final)[legacy.STATE_KEY]['findings'][0]['effect'], 'contradicts')
        self.record_final(final)

    def test_single_attempt_at_output_limit_enters_v3_and_records_its_final(self):
        self.oversized(count=1, characters=2000, limit=1300000)
        first = self.assign()
        self.assertNotIn(legacy.KEY, self.packet(first))
        self.cap_attempt(first, 'single-at-cap')
        recovery = capacity.plan_capacity_recovery(self.case.read_records(), self.case.artifacts, first, 'output_over_cap')
        self.assertEqual(recovery['kind'], 'replace', recovery)
        replacement = self.case.mutate(protocol.record_assignment, recovery['payload'])['result']
        self.assertEqual(self.packet(replacement)[legacy.KEY]['protocol'], parts.PROTOCOL)
        self.assertEqual(self.packet(replacement)[legacy.KEY]['replaces_assignment_id'], first['id'])
        _, final = self.finish_series(replacement)
        self.record_final(final)

    def test_statement_of_another_group_has_no_verified_credit(self):
        first = self.start_grouped_series()
        packet = self.packet(first)
        inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
        output = make_turn_output(packet)
        other = packet[parts.GROUPS_KEY][-1]['last']['unit']
        output['cards'][0]['statements'] = [dict(unit=other, text='x' * 30, why='A quotation from another group.')]
        delta = parts.validate_turn_output(self.case.read_records(), self.case.artifacts, first, packet, output)
        self.assertEqual(delta['cards'][0]['statements'], [])
        self.assertEqual(delta['cards'][0]['unverified_statements'], 1)
        self.invoke(first, output)
        _, final = self.finish_series(self.assign('after-group-test', first['id']))
        self.record_final(final)

    def test_two_late_additions_share_groups_and_keep_the_stored_plan(self):
        self.oversized(count=1, characters=45000, limit=1300000)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        plan_bytes = self.case.artifacts.read(first['capacity_plan']['artifact'])
        plan = capacity.read_chain_capacity_plan(self.case.artifacts, first)
        inventory0 = legacy.read_inventory(self.case.artifacts, self.packet(first)[legacy.KEY]['inventory'])
        self.invoke(first)
        self.append_search('addition-a', 42000)
        assignment = self.assign('with-addition-a', first['id'])
        inventory_a = legacy.read_inventory(self.case.artifacts, self.packet(assignment)[legacy.KEY]['inventory'])
        added_a = inventory_a['characters'] - inventory0['characters']
        added_b, b_added, reads, chunks = None, False, 1, {}
        for fragment in parts._list_packet_fragments(self.packet(first), inventory0):
            chunks.setdefault(fragment['unit'], []).append(fragment['text'])
        for index in range(70):
            packet = self.packet(assignment)
            inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
            self.assertEqual(self.case.artifacts.read(assignment['capacity_plan']['artifact']), plan_bytes)
            request = self.request(assignment)
            self.assertLessEqual(capacity.measure_request(self.case.read_records()['review_route']['route'], request)['text_characters'],
                                 packet[legacy.KEY]['capacity']['request_bound']['text_characters'])
            if packet[legacy.KEY]['kind'] == 'final':
                break
            if packet[legacy.KEY]['kind'] == 'read':
                reads += 1
                for fragment in parts._list_packet_fragments(packet, inventory):
                    chunks.setdefault(fragment['unit'], []).append(fragment['text'])
            self.invoke(assignment)
            if not b_added and any(group['late'] for group in packet[parts.GROUPS_KEY]):
                self.append_search('addition-b', 23000)
                b_added = True
            previous_size = inventory['characters']
            assignment = self.assign('late-turn-' + str(index), assignment['id'])
            if b_added and added_b is None:
                new_inventory = legacy.read_inventory(self.case.artifacts, self.packet(assignment)[legacy.KEY]['inventory'])
                added_b = new_inventory['characters'] - previous_size
        else:
            self.fail('Late additions did not finish.')
        self.assertTrue(b_added)
        level = plan['task']['read']['material_allowance']
        self.assertLessEqual(reads, sum(math.ceil(value / level) for value in (inventory0['characters'], added_a, added_b)))
        for row in inventory['units']:
            if row['required']:
                self.assertEqual(''.join(chunks.get(row['handle'], [])), row['text'])
        state = legacy.verify_series(self.case.read_records(), self.case.artifacts, assignment['id'])['state']
        self.assertLessEqual(state['cursor']['card_count'], plan['allocation']['largest_card_count'])
        self.assertLessEqual(state['cursor']['card_budget'], plan['allocation']['card_budget'])
        self.assertLessEqual(state['cursor']['card_reserve'], plan['allocation']['card_reserve'])
        self.record_final(assignment)

    def test_two_optional_sources_only_requested_source_is_an_obligation(self):
        from research_harness.review_refusal import evidence_arrays
        self.oversized(count=1, characters=50000, limit=1300000)
        first_source = self.case.metadata(91)
        second_source = self.case.metadata(92)
        sentence = 'A captured theorem bounds every finite graph.'
        self.case.capture(first_source, pdf_text=sentence)
        self.case.capture(second_source, pdf_text='Another captured source stays optional.')
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        _, final = self.finish_series(first)
        initial_digest = self.packet(first)[legacy.KEY]['inventory_digest']
        self.invoke(final, dict(kind='requests', unit_requests=[], source_requests=[
            dict(id='requested-source', kind='source', version_id=first_source, depth='fulltext')]))
        answered = self.assign('source-answer', final['id'])
        packet = self.packet(answered)
        self.assertEqual(packet[legacy.KEY]['inventory_digest'], initial_digest)
        inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
        optional = [row for row in inventory['units'] if not row['required']]
        self.assertTrue(any(row['source']['identity'].get('version_id') == second_source for row in optional))
        delivered = packet['review_parts_requests']
        self.assertEqual(''.join(row['text'] for row in delivered), sentence)
        from research_harness.review_handles import expand_handles
        from research_harness.source_links import span_locator
        partial = copy.deepcopy(packet)
        partial['review_parts_requests'][0].update(end=20, text=sentence[:20])
        cited = expand_handles(partial, dict(ref=delivered[0]['unit'], part=1),
                               artifacts=self.case.artifacts, assignment=answered)
        self.assertEqual(cited['link']['locator'], span_locator(sentence, 0, 20, excerpt_length=0))
        output = self.final_output()
        for array in evidence_arrays(output):
            array[:] = [dict(ref=delivered[0]['unit'], part=1, start=0, end=len(sentence))]
        self.invoke(answered, output)
        result = legacy.verify_series(self.case.read_records(), self.case.artifacts, answered['id'])
        self.assertTrue(result['complete'], result['issues'])
        records = self.case.read_records()
        missing = copy.deepcopy(packet)
        missing['review_parts_requests'] = []
        missing['digest'] = digest({key: value for key, value in missing.items() if key != 'digest'})
        records['review_assignment'][answered['id']].update(
            packet=parts._put_value(self.case.artifacts, missing), packet_digest=missing['digest'])
        self.assertFalse(legacy.verify_series(records, self.case.artifacts, answered['id'])['complete'])

    def test_unknown_handle_is_a_review_shape_refusal(self):
        from research_harness.review_handles import expand_handles
        self.oversized(count=1, characters=50000, limit=1300000)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        packet = self.packet(first)
        with self.assertRaises(ResearchError) as caught:
            expand_handles(packet, dict(evidence=[dict(ref='u999999')]),
                           artifacts=self.case.artifacts, assignment=first, raw=True)
        self.assertEqual(caught.exception.code, 'invalid_reference_handle')
