"""Focused selections of the original test_openness_carried_integration tests."""
from __future__ import annotations

import openness_record12_fixtures as fixtures
from test_openness_carried_integration import (
    digest,
    patch,
    protocol,
    reading,
    v7,
)


class Record12ShapeTests(fixtures.Record12ShapeCase):
    def test_selection_of_the_real_shape_is_of_version_3_and_verifies(self):
        from openness_legacy_fixtures import select_as_0_91_1
        receipt, selection = self.start_shape_successor()
        self.assertEqual(receipt['carried_selection']['protocol'], 'exactory-openness-carried-selection-v3')
        self.verify_stored()
        report = next(row for row in receipt['carried_readings']['outputs'] if row['chain'] == 'stopped')
        zero = dict(excerpts=0, passages=0, characters=0)
        self.assertEqual(report['superseded'], zero)
        self.assertEqual(report['source_changed'], zero)
        records, inventory, identity, selection, cutoff = self.read_selection_context()
        previous = select_as_0_91_1(cutoff.records, cutoff, inventory, identity)
        def list_credits(turns):
            return {row['origin']['assignment_id']: (row['ranges'], row['searches']) for row in turns
                    if row['ranges'] or row['searches']}
        self.assertEqual(list_credits(selection['turns']), list_credits(previous))

    def test_stopped_chain_carries_all_57_turns_and_every_output(self):
        receipt, selection = self.start_shape_successor()
        stopped = [row for row in selection['turns'] if row['origin']['chain'] == 'stopped']
        self.assertEqual(len(stopped), 57)
        selected = {row['origin']['assignment_id']: row for row in stopped}
        for number in [28, 29] + list(range(30, 49, 2)):
            assignment = 'stopped-%d' % number
            self.assertIn(assignment, selected)
            observed = self.shape_observations['stopped'][number - 1]
            expected = [dict(kind=kind, index=index) for kind in ('excerpt', 'passage')
                for index, row in enumerate(observed[kind + 's'])
                if row['status'] == ('verified' if kind == 'excerpt' else 'delivered')]
            self.assertEqual(selected[assignment]['entries'], expected)
        self.assertEqual(self.read_packet('new')['reading_turn']['notes'],
            self.shape_observations['stopped'][-1]['notes'])

    def test_v7_chain_reaches_a_verified_finding_with_the_carried_outputs(self):
        from codex_route_fixtures import build_codex_response
        from research_harness import review_excerpts
        from research_harness.review_series import run_series
        receipt, selection = self.start_shape_successor()
        packets = []
        def respond(route, request, credential):
            packet = review_excerpts.read_sent_packet(request)
            packets.append(packet)
            if 'reading_turn' in packet:
                output = self.answer_v7(packet)
            else:
                binding = packet['reading_final']
                # The final of a new chain takes finding version 2, where a reviewer_gap needs the fields of a
                # named gap; an own argument keeps the outcome unresolved, as in finish_chain.
                output = dict(schema_version=3,
                    **{key: binding[key] for key in ('subject_digest', 'claim_digest', 'reviewer')},
                    findings=dict({key: 'Assessed the supplied formulation.' for key in
                        ('statement', 'assumptions', 'scope', 'dependencies', 'policy')},
                        openness=dict(outcome='unresolved', coverage='Reviewed the bound material.',
                            reason='A remaining literature gap.', grounds=[dict(kind='own_argument',
                                text='The reviewer argument requires further checking.')])) )
            return build_codex_response(route, request, output)
        steps = []
        with patch.object(protocol.transport, 'send_request', side_effect=respond):
            self.assertEqual(run_series(self.store, 'new', emit=steps.append), 0, steps[-1] if steps else [])
        records = self.store.snapshot()['records']
        own = [row for row in records['review_assignment'].values()
               if row.get('reading_chain', {}).get('first_assignment_id') == 'new']
        last = max(own, key=lambda row: row['reading_chain']['turn'])
        final = self.read_packet(last['id'])
        final_entries = final['reading_final']['entries']
        delivered_entries = []
        for packet in packets:
            if 'reading_turn' not in packet:
                continue
            assignment = next(row for row in own if row['reading_chain']['turn'] == packet['reading_turn']['turn'])
            delivered_entries.extend(v7._list_delivered_carried_entries(packet, self.artifacts, assignment).values())
        present = final_entries + delivered_entries
        inventory = v7.read_carried_inventory(self.artifacts, records['review_assignment']['new'])
        sources = {(digest(row['identity']), row['sha256']): row['handle'] for row in inventory['units']}
        def build_entry_key(row):
            return tuple(row[key] for key in ('kind', 'unit', 'start', 'end', 'sha256', 'text', 'purpose', 'status'))
        present_keys = {build_entry_key(row) for row in present}
        missing = []
        for number in [28, 29] + list(range(30, 49, 2)):
            observation = self.shape_observations['stopped'][number - 1]
            for kind in ('excerpt', 'passage'):
                for index, entry in enumerate(observation[kind + 's']):
                    expected = dict(entry, kind=kind, unit=sources[digest(entry['identity']), entry['source_sha256']])
                    if build_entry_key(expected) not in present_keys:
                        missing.append(('stopped-%d' % number, kind, index))
        self.assertEqual(missing, [], 'Every output of the twelve turns reaches the final pool or a delivered unit')
        verified = reading.verify_chain(records, self.artifacts, last)
        finding = next(row for row in records['problem_openness'].values() if row['assignment_id'] == last['id'])
        self.assertEqual(verified, finding['reading_turns'])
        self.assertFalse(any(row['kind'] == 'fulltext' for packet in packets if 'reading_turn' in packet
                             for row in packet['reading_turn']['plan']['now']))
        for kind, group in self.old_records.items():
            self.assertEqual({key: digest(row) for key, row in group.items()},
                {key: digest(records[kind][key]) for key in group})
