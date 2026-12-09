"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    capacity,
    continuation,
    digest,
    json,
    legacy,
    parts,
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_checked_contradiction_reaches_page_after_condensing_then_records(self):
        """Read a late required search while originals of a checked, condensed page are queued.

        Twenty characters of a fragment record are delivered after the currency change. The first delivery asks
        for four of them again by the printed handle. Pages cite three of them on the delivery and after a refusal
        replacement and a capacity replacement, and the closing takes the planner's recording step.
        """
        self.pin_final(9)
        assignment = self.start(0)
        for _ in range(60):
            packet = self.packet(assignment)
            header = packet[legacy.KEY]
            if header['kind'] == 'combine' and header.get('mode') == 'scientific':
                break
            output = self.answer(assignment)
            if header['kind'] == 'read':
                card = output['cards'][0]
                card.update(summary='"' * 12000, depends_on='Read alongside the checked finding.',
                    statements=[dict(unit=card['group']['first']['unit'], text='x' * 2000,
                        why='Inspect the source.') for _ in range(8)],
                    bearing=[dict(target=header['targets'][0]['id'], relation='context', reason='Relevant.')])
                route = self.case.read_records()['review_route']['route']
                while capacity.measure_capacity_value(route, card) > 34000:
                    card['summary'] = card['summary'][:len(card['summary']) // 2]
                output['unborne'] = output['unborne'][1:]
            assignment = self.advance_from_plan(assignment, output)
        else:
            self.fail('No scientific combination was assigned.')
        target = header['targets'][0]['id']
        scientific = dict(units=['u1'], question='Does the evidence support the implication?',
            view='It appears supported.', read=[dict(unit='u1', start=0, end=1000)],
            bearing=[dict(target=target)])
        combination_assignment = assignment
        assignment = self.advance_from_plan(assignment, dict(kind='combine', turn=header['turn'],
            combinations=[scientific], rest='No other interactions.'))
        packet = self.packet(assignment)
        header = packet[legacy.KEY]
        inventory = parts._read_value(self.case.artifacts, header['inventory'])
        quotation = inventory['units'][0]['text'][:30]
        conclusion = 'The checked evidence contradicts the initial view.'
        finding = dict(combination=header['check_combinations'][0], effect='contradicts',
            finding=conclusion + 'A' * 54000,
            statements=[dict(unit='u1', text=quotation, why='The inspected evidence.')])
        check_assignment = assignment
        assignment = self.advance_from_plan(assignment, dict(kind='check', turn=header['turn'], findings=[finding]))
        state = parts._read_value(self.case.artifacts, self.packet(assignment)[legacy.KEY]['state'])
        checked = state['findings'][0]
        summary = dict(effect='contradicts', finding=conclusion,
                       verified_statements=checked['carried']['verified_statements'])
        seen_condensing = False
        while self.packet(assignment)[legacy.KEY].get('final_form') != 'page':
            header = self.packet(assignment)[legacy.KEY]
            output = self.answer(assignment)
            if header.get('final_form') == 'combine':
                refs = [ref for ref in header['block']['entries'] if ref == checked['id'] or
                        ref.startswith(checked['id'] + '@')]
                if refs:
                    output.update(summary=json.dumps(summary), refs=refs[:1])
                    seen_condensing = True
            assignment = self.advance_from_plan(assignment, output)
        self.assertTrue(seen_condensing)
        state = parts._read_value(self.case.artifacts, self.packet(assignment)[legacy.KEY]['state'])
        checked = state['findings'][0]
        self.assertEqual([{key: value for key, value in row.items() if key != 'at'}
            for row in checked['carried']['verified_statements']], finding['statements'])
        self.assertEqual(checked['carried']['verified_statements'][0]['at']['unit'], 'u1')
        records = self.case.read_records()
        original = {row['id']: digest(row) for row in records['review_attempt'].values()
                    if row['assignment_id'] in (combination_assignment['id'], check_assignment['id'])}
        delivered = self.packet(assignment)[legacy.STATE_KEY]
        self.assertIn('t1', self.packet(assignment)[legacy.KEY]['page']['targets'])
        condensed = next(row for values in delivered.values() for row in values
                         if row.get('summary') == json.dumps(summary))
        block = condensed['block']
        fragment = next(handle for handle in state['final_entries'] if handle.startswith(checked['id'] + '@'))
        receipt = self.invoke(assignment, dict(kind='requests',
            unit_requests=[dict(unit='u1'), dict(unit=checked['id'], start=0, end=256), dict(unit=block, entries=True),
                           dict(unit=fragment, start=0, end=20)],
            source_requests=[]))
        self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))
        search = dict(id='late-checked-original', queries=['late original'], reason='New required evidence.')
        self.case.put('literature_search', search['id'], search)
        self.case.expected['openness_searches'].append(dict(search=search, sources=[]))
        assignment = self.assign_planned_successor(assignment)
        from research_harness.artifacts import describe_artifact
        fragment_text = legacy.render_json(state['final_entries'][fragment])
        fragment_digest = describe_artifact(fragment_text.encode(), 'application/json')['sha256']
        requested, versions, read_new_inventory, asked_again = {}, {}, False, False
        for _ in range(70):
            packet = self.packet(assignment)
            header = packet[legacy.KEY]
            if header['kind'] == 'read':
                self.assertNotEqual(header['inventory_digest'], state['final_currency']['inventory_digest'])
                read_new_inventory = True
            for row in packet.get('review_parts_requests', []):
                requested.setdefault(row['unit'], []).append(row['text'])
                versions[row['unit']] = row['descriptor']['digest']
            printed = [row['unit'] for row in packet.get('review_parts_requests', [])
                       if row['descriptor']['digest'] == fragment_digest]
            if printed and not asked_again:
                # The catalog name of the fragment was replaced; the printed handle of this delivery names it.
                asked_again = True
                assignment = self.advance_from_plan(assignment, dict(kind='requests',
                    unit_requests=[dict(unit=printed[0], start=0, end=4)], source_requests=[]))
                continue
            if header['kind'] == 'final' and not header.get('pending_ranges'):
                break
            output = (dict(kind='requests', unit_requests=[], source_requests=[])
                      if header.get('pending_ranges') else self.answer(assignment))
            assignment = self.advance_from_plan(assignment, output)
        else:
            self.fail('The late inventory prevented the original requests from completing.')
        self.assertTrue(read_new_inventory)
        planned_headers = [self.packet(turn)[legacy.KEY] for turn in self.turns]
        self.assertTrue(any(header.get('mode') == 'condense' and 'final_form' not in header
                            for header in planned_headers))
        finding_ref, block_ref, fragment_ref = [
            describe_artifact(legacy.render_json(record).encode(), 'application/json')
            for record in (checked['output'], state['final_blocks'][block], state['final_entries'][fragment])]
        finding_handle, block_handle, fragment_handle = [
            next(handle for handle, checksum in versions.items() if checksum == reference['sha256'])
            for reference in (finding_ref, block_ref, fragment_ref)]
        self.assertIn(conclusion, ''.join(requested[finding_handle]))
        self.assertEqual(''.join(requested[block_handle]), legacy.render_json(state['final_blocks'][block]))
        self.assertEqual(requested[fragment_handle], [fragment_text[:20], fragment_text[:4]])
        span = dict(ref=fragment_handle, start=1, end=4)
        output, field = self.answer_citing(assignment, span)
        output['targets'][0]['fields'][field].insert(-1, dict(ref=block_handle))
        following = self.advance_from_plan(assignment, output)
        _, accepted = protocol.read_assignment_output(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertIn(block_ref, accepted['targets'][0]['fields'][field])
        self.assert_cited_span(assignment, field, fragment_text)
        self.assertEqual(self.packet(following)[legacy.KEY]['final_form'], 'page')
        foreign = self.answer(following)
        foreign['targets'][0]['target'] = 't' + '9' * 12
        receipt = self.invoke(following, foreign)
        self.assertEqual(receipt.get('output_refusal', {}).get('code'), 'review_composition_conflict')
        action = continuation.plan_next(self.case.read_records(), self.case.artifacts, following['id'])
        self.assertEqual(action['command'], 'review-assignment', action)
        refused = self.case.mutate(protocol.record_assignment, action['payload'])['result']
        self.invoke_usage(refused, self.answer_citing(refused, span)[0], tokens=128000)
        smaller = self.replace_capacity(refused)
        output, field = self.answer_citing(smaller, span)
        following = self.advance_from_plan(smaller, output)
        self.assert_cited_span(smaller, field, fragment_text)
        self.finish(following)
        self.assertEqual(original, {key: digest(self.case.read_records()['review_attempt'][key]) for key in original})
