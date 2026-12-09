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
    def test_A1_A6_A15_Q2_real_series_reaches_recorded_result(self):
        self.oversized(count=8, characters=200000, limit=1300000)
        first = self.assign()
        self.assertEqual(self.packet(first)[legacy.KEY]['protocol'], parts.PROTOCOL)
        turns, final = self.finish_series(first)
        review = self.record_final(final)
        records = self.case.read_records()
        result = legacy.verify_series(records, self.case.artifacts, final['id'])
        self.assertTrue(result['complete'], result['issues'])
        self.assertEqual(self.coverage(review), [])
        plan_ref = first['capacity_plan']
        for assignment in turns + [final]:
            self.assertEqual(assignment['capacity_plan'], plan_ref)
            self.assertEqual(self.packet(assignment)[legacy.KEY].get('entry'), self.packet(first)[legacy.KEY].get('entry'))
            packet = self.packet(assignment)
            self.assertNotIn('handle_table', packet)
            self.assertNotIn('receipts', packet[legacy.KEY])
            request = self.request(assignment)
            measured = capacity.measure_request(records['review_route']['route'], request)['text_characters']
            self.assertLessEqual(measured, packet[legacy.KEY]['capacity']['request_bound']['text_characters'])

    def test_Q17_repeated_occurrences_record_a_review_and_missing_turn_fails(self):
        from test_review_output_profile import build_row
        self.oversized(count=1, characters=11, limit=1300000)
        original = copy.deepcopy(self.case.expected['openness_searches'][0])
        self.case.expected['openness_searches'] = [copy.deepcopy(original) for _ in range(1000)]
        priors = [dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                  for kind in ('read', 'combine', 'check', 'final')]
        with patch.object(capacity, 'read_profile_priors', return_value=priors):
            turns, final = self.finish_series()
            inventory = legacy.read_inventory(self.case.artifacts, self.packet(final)[legacy.KEY]['inventory'])
            self.assertTrue(any(row['kind'] == 'reference' for row in inventory['units']))
            self.assertEqual(max(len(row['occurrences']) for row in inventory['units']), 1000)
            review = self.record_final(final)
            self.assertEqual(self.coverage(review), [])
            records = self.case.read_records()
            records['review_attempt'].pop('attempt-' + turns[0]['id'])
            self.assertFalse(legacy.verify_series(records, self.case.artifacts, final['id'])['complete'])

    def test_a_quote_from_another_part_of_the_same_unit_gets_no_credit(self):
        from test_review_output_profile import build_row
        self.oversized(count=1, characters=640000, limit=1300000)
        search = self.case.expected['openness_searches'][0]['search']
        search['reason'] = ''.join('x' * 99000 + 'Only range number %d contains this distinct sentence.' % index for index in range(7))
        self.case.put('literature_search', search['id'], search)
        priors = [dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                  for kind in legacy.KINDS]
        with patch.object(capacity, 'read_profile_priors', return_value=priors):
            first = self.assign()
        packet = self.packet(first)
        inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
        self.assertGreater(len(packet[parts.GROUPS_KEY]), 1)
        groups = packet[parts.GROUPS_KEY]
        found = None
        for number in range(7):
            quote = 'Only range number %d contains this distinct sentence.' % number
            owners = []
            for group in groups:
                for row, start, end in parts._list_interval_units(inventory, group['first'], group['last']):
                    if quote in row['text'][parts._find_text_offset(row, start):parts._find_text_offset(row, end)]:
                        owners.append((group['handle'], row['handle']))
            if owners and owners[0][0] != groups[0]['handle'] and owners[0][1] == groups[0]['first']['unit']:
                found = quote, owners[0][1]
                break
        self.assertIsNotNone(found)
        output = make_turn_output(packet)
        output['cards'][0]['statements'] = [dict(unit=found[1], text=found[0], why='This range belongs to another group.')]
        delta = parts.validate_turn_output(self.case.read_records(), self.case.artifacts, first, packet, output)
        self.assertEqual(delta['cards'][0]['statements'], [])
        self.assertEqual(delta['cards'][0]['unverified_statements'], 1)
        self.invoke(first, output)
        _, final = self.finish_series(self.assign('after-part-test', first['id']))
        self.record_final(final)

    def test_capacity_read_replacement_uses_next_pinned_level(self):
        from codex_route_fixtures import build_codex_response
        from research_harness import review_transport as transport, review_failure_class as failures
        first = self.start_grouped_series()
        def at_limit(route, request, credential):
            response = build_codex_response(route, request, self.output(first))
            response['usage']['output_tokens'] = route['configuration']['max_output_tokens']
            response['status'] = 'incomplete'
            response['incomplete_details'] = dict(reason='max_output_tokens')
            return response
        with patch.object(transport, 'send_request', side_effect=at_limit):
            protocol.invoke_assignment(self.case.store, dict(id='at-limit', assignment_id=first['id']),
                credential='test', expected_revision=self.case.store.revision, request_id='at-limit-call')
        records = self.case.read_records()
        recovery = capacity.plan_capacity_recovery(records, self.case.artifacts, first, 'output_over_cap')
        self.assertEqual(recovery['kind'], 'replace', recovery)
        replacement = self.case.mutate(protocol.record_assignment, recovery['payload'])['result']
        before, after = self.packet(first)[legacy.KEY], self.packet(replacement)[legacy.KEY]
        self.assertEqual(before['plan_digest'], after['plan_digest'])
        self.assertEqual(before['series_assignment_id'], after['series_assignment_id'])
        self.assertLess(after['capacity']['material_allowance'], before['capacity']['material_allowance'])
        _, final = self.finish_series(replacement)
        self.record_final(final)
        self.assertTrue(legacy.verify_series(self.case.read_records(), self.case.artifacts, final['id'])['complete'])

    def test_combine_capacity_replacement_halves_the_block_and_replays(self):
        first = self.start_grouped_series()
        assignment = first
        for index in range(25):
            if self.packet(assignment)[legacy.KEY]['kind'] == 'combine':
                break
            self.invoke(assignment)
            assignment = self.assign('before-half-' + str(index), assignment['id'])
        else:
            self.fail('No scientific combine was assigned.')
        header = self.packet(assignment)[legacy.KEY]
        before = header.get('block', {}).get('characters', header.get('block_characters'))
        self.cap_attempt(assignment, 'combine-capped')
        recovery = capacity.plan_capacity_recovery(self.case.read_records(), self.case.artifacts, assignment, 'output_over_cap')
        self.assertEqual(recovery['kind'], 'replace', recovery)
        replacement = self.case.mutate(protocol.record_assignment, recovery['payload'])['result']
        next_header = self.packet(replacement)[legacy.KEY]
        after = next_header.get('block', {}).get('characters', next_header.get('block_characters'))
        self.assertLessEqual(after, before // 2)
        _, final = self.finish_series(replacement)
        self.record_final(final)

    def test_final_unquoted_delivered_unit_and_card_handles_record_expanded(self):
        from research_harness.review_refusal import evidence_arrays
        self.oversized(count=3, characters=50000, limit=1300000)
        with patch.object(capacity, 'read_profile_priors', return_value=[]):
            first = self.assign()
        _, final = self.finish_series(first)
        packet = self.packet(final)
        state = parts._read_value(self.case.artifacts, packet[legacy.KEY]['state'])
        from research_harness.review_handles import expand_handles
        inventory = parts._read_value(self.case.artifacts, packet[legacy.KEY]['inventory'])
        fragment = state['delivered_parts']['u3'][0]
        citation = expand_handles(packet, dict(ref='u3', part=1, start=0, end=15),
                                  artifacts=self.case.artifacts, assignment=final)
        self.assertEqual(self.case.artifacts.read(citation).decode('utf-8'),
                         inventory['units'][2]['text'][fragment['start']:fragment['start'] + 15])
        part_citation = expand_handles(packet, dict(ref='u3', part=1), artifacts=self.case.artifacts, assignment=final)
        self.assertEqual(self.case.artifacts.read(part_citation).decode('utf-8'),
                         inventory['units'][2]['text'][fragment['start']:fragment['end']])
        output = self.final_output()
        for array in evidence_arrays(output):
            array[:] = [dict(ref='u1'), dict(ref='u3', part=1, start=0, end=15), dict(ref=state['cards'][0]['id'])]
        invoked = self.invoke(final, output)
        self.assertNotIn('output_refusal', invoked, repr(invoked))
        records = self.case.read_records()
        attempt, expanded = protocol.read_assignment_output(records, self.case.artifacts, final['id'])
        self.assertIn('handle_expansion', attempt)
        self.assertGreater(attempt['handle_expansion']['references'], 1)
        self.assertNotIn('"ref":', json.dumps(expanded))
        review = self.case.mutate(__import__('research_harness.research_decisions', fromlist=['record_value_review']).record_value_review,
            dict(expanded, id='expanded-review', dossier_id=None, assignment_id=final['id']))['result']
        self.assertEqual(self.coverage(review), [])
        self.assertTrue(protocol.authenticate_attempt(self.case.read_records(), self.case.artifacts, final, attempt))

    def test_group_missing_duplicate_or_changed_boundaries_is_refused(self):
        first = self.start_grouped_series()
        packet = self.packet(first)
        records = self.case.read_records()
        for mutate in (lambda output: output['cards'].pop(),
                       lambda output: output['cards'].append(copy.deepcopy(output['cards'][0])),
                       lambda output: output['cards'][0]['group']['first'].update(unit='u999'),
                       lambda output: output['cards'][0]['group']['last'].update(offset=0),
                       lambda output: output['cards'][0]['group'].update(unit_count=999)):
            output = make_turn_output(packet)
            mutate(output)
            with self.assertRaises(ResearchError) as caught:
                parts.validate_turn_output(records, self.case.artifacts, first, packet, output)
            self.assertEqual(caught.exception.code, 'invalid_value_review')
        _, final = self.finish_series(first)
        self.record_final(final)
        self.assertTrue(legacy.verify_series(self.case.read_records(), self.case.artifacts, final['id'])['complete'])
