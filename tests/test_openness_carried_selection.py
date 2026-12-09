"""Carried-selection and 57-turn continuation journeys."""
from __future__ import annotations

import test_openness_carried_integration as fixtures
from test_openness_carried_integration import (
    bind_statement_searches, export_bindings, list_carried_turns, remove_artifact,
)
import copy
import functools
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
import unittest
from contextlib import contextmanager
from unittest.mock import patch
from openness_reading_fixtures import OpennessReadingCase
from research_harness import openness_reading as reading, openness_reading_v7 as v7
from research_harness import review_protocol as protocol, review_route_capacity as capacity
from research_harness.check_mode import check_mutation
from research_harness.evidence import digest
from research_harness.problem_openness import serialize_record
from research_harness.errors import ResearchError


class Incident57IntegrationTests(fixtures.Incident57IntegrationTests):
    def test_q12_incident_57_v5_turns_carry_without_fulltext_redelivery(self):
        from research_harness import review_excerpts
        from test_review_output_profile import build_row
        self.limit_input(1300000)
        native = self.export(assignment_id='old-1')
        # Scale synthetic material and the legacy turn width together. Choose
        # the width from the actual v5 unit plan so all old records, as well as
        # all texts, finish in exactly 57 authenticated reading commands.
        records = self.store.snapshot()['records']
        binding = json.loads(self.artifacts.read(native))
        rows = reading.list_reading_rows(records, self.artifacts, binding)
        delivery = reading._plan_search_delivery(self.artifacts, binding)
        for content in delivery['bodies'].values():
            self.artifacts.put(content, 'application/json')
        physical = reading.list_delivery_rows(rows, delivery['manifest'])
        width = None
        for candidate in range(10000, 20001, 100):
            with patch.object(review_excerpts, 'TURN_FULLTEXT_CHARACTERS', candidate):
                units = reading.list_reading_units(self.artifacts, physical)
            turns, used = 1, 0
            for unit in units:
                if used and used + unit['characters'] > candidate:
                    turns, used = turns + 1, 0
                used += unit['characters']
            if turns == 57:
                width = candidate
                break
        self.assertIsNotNone(width, 'The synthetic old inventory must have a 57-turn partition.')
        chunking = patch.object(review_excerpts, 'TURN_FULLTEXT_CHARACTERS', width)
        chunking.start()
        self.addCleanup(chunking.stop)
        prior = None
        for number in range(1, 58):
            identifier = 'old-%d' % number
            self.assign(identifier, native, prior=prior)
            packet = self.read_packet(identifier)
            self.assertIn('reading_turn', packet)
            answer = self.build_reading_response(packet, excerpts=[])
            delivered = packet['reading_turn']['reading_plan']['delivered_now']
            for row in delivered:
                if row.get('kind') != 'fulltext':
                    continue
                body = next(body['content'] for body in packet['evidence'] if body['artifact']['sha256'] == row['artifact']['sha256'])
                answer['excerpts'].extend(dict(version_id=row['version_id'], text=body[:170],
                    purpose='Relevance to the exact statement. ' + 'p' * 90) for _ in range(19))
            self.invoke(identifier, answer)
            prior = identifier
        self.assertEqual(packet['reading_turn']['reading_plan']['remaining'], [])
        self.old_records = copy.deepcopy(self.store.snapshot()['records'])
        old_digests = {key: digest(row) for key, row in self.old_records['review_attempt'].items()}
        self.historical_v5 = False
        native = self.export(name='new-export', assignment_id='new')
        priors = [build_row(level=None, thinking=1000, count=8), build_row(kind='final', level=None, thinking=1000, count=8)]
        with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)), patch.object(
                capacity, 'read_profile_priors', return_value=priors):
            receipt = self.assign('new', native)
            self.assertEqual(receipt['protocol_selection']['protocol'], v7.PROTOCOL)
            selection = json.loads(self.artifacts.read(receipt['carried_selection']['artifact']))
            self.assertEqual(len(selection['turns']), 57)
            def answer(packet):
                value = self.answer_v7(packet)
                records = self.store.snapshot()['records']
                assigned = records['review_assignment'][packet['reading_turn']['chain'] if packet['reading_turn']['turn'] == 1
                    else 'new-%d' % packet['reading_turn']['turn']]
                available = v7._list_delivered_carried_entries(packet, self.artifacts, assigned)
                value['excerpts'] = [dict(keep=handle, targets=['t1']) for handle in list(available)[:1]]
                return value
            packets = self.finish_chain(native, answer=answer)
        self.assertFalse(any(row['kind'] == 'fulltext' for packet in packets if 'reading_turn' in packet
                             for row in packet['reading_turn']['plan']['now']))
        records = self.store.snapshot()['records']
        last = records['review_assignment']['new-%d' % len(packets)]
        verified = reading.verify_chain(records, self.artifacts, last)
        self.assertEqual(verified[-1]['assignment_id'], last['id'])
        recorded = self.mutate(self.load_problem_module().record_openness,
                              dict(assignment_id=last['id']))['result']
        self.assertEqual(recorded['outcome'], 'unresolved')
        _, _, state = v7.read_bound_state(self.artifacts, last, packets[-1])
        request = protocol.build_assignment_request(records, self.artifacts, last)
        route = records['review_route']['route']
        result = dict(pool_characters=state['allowances']['pool']['used'],
            carried_reading_turns=sum(any(row['kind'] == 'carried_reading' for row in packet['reading_turn']['plan']['now'])
                for packet in packets if 'reading_turn' in packet),
            final_start=capacity.read_chain_capacity_plan(self.artifacts, receipt)['task']['final']['material_allowance'],
            final_request=capacity.measure_request(route, request)['text_characters'],
            remaining_units=receipt['carried_readings']['remaining_material'],
            remaining_characters=receipt['carried_readings']['remaining_material_characters'], legacy_turn_width=width)
        print('CARRIED_57_MEASUREMENTS ' + json.dumps(result, sort_keys=True))
        self.assertEqual(old_digests, {key: digest(records['review_attempt'][key]) for key in old_digests})



class StoredSelectionIntegrationTests(fixtures.StoredSelectionIntegrationTests):
    def test_postdated_origin_refuses_check_assignment_and_successor(self):
        """The base check and assignment omit the only origin or pick the superseded turn; the planner diverges."""
        from research_harness.check_mode import check_mutation
        from research_harness.openness_successor import admit_successor_chain

        for identifier in ('turn-1', 'repeat'):
            with self.subTest(origin=identifier):
                if identifier == 'repeat':
                    with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (reading.PROTOCOL_V6,)):
                        self.assign('repeat', self.export(name='repeat-export', assignment_id='repeat'))
                    self.invoke('repeat', self.build_reading_response(self.read_packet('repeat')))
                new = 'trial-' + identifier
                native = self.export(name=new + '-export', assignment_id=new)
                payload = dict(id=new, route_id='route', dossier_id=None, role='native_math',
                    reviewer_id='openness-reviewer', author_id='problem-author', context=dict(native_packet=native))

                def check():
                    return check_mutation(self.store, protocol.record_assignment, payload,
                        expected_revision=self.store.revision, request_id=new + '-check', bounded_payload=payload)

                self.assertEqual(list_carried_turns(check()['carried_readings']), {identifier: [identifier]})
                first = self.store.snapshot()['records']['review_assignment'][identifier]
                self.put('review_assignment', identifier, dict(first, recorded_revision=self.store.revision + 100))
                self.assert_origin_refusal(identifier, check)
                self.assert_origin_refusal(identifier, lambda: self.mutate(protocol.record_assignment, payload))
                records = self.store.snapshot()['records']
                self.assertNotIn(new, records['review_assignment'])
                self.assert_origin_refusal(identifier, lambda: admit_successor_chain(
                    records, self.artifacts, records['review_assignment'][identifier]))
                self.put('review_assignment', identifier, first)

    def test_verification_refuses_a_postdated_origin_of_a_stored_selection(self):
        """The base current verifier gives a selection mismatch after replay succeeds at the true cutoff."""
        self.start_chain()
        first = self.store.snapshot()['records']['review_assignment']['new']
        from test_openness_carried import observe_v7
        observe_v7(self, first)
        records = self.store.snapshot()['records']
        v7.verify_problem_coverage(records, self.artifacts, first)
        origin = records['review_assignment']['turn-1']
        self.put('review_assignment', 'turn-1', dict(origin, recorded_revision=self.store.revision + 100))
        records = self.store.snapshot()['records']
        self.assert_origin_refusal('turn-1',
            lambda: v7.verify_problem_coverage(records, self.artifacts, first))

    def test_content_lost_after_the_cutoff_does_not_let_an_omitted_chain_pass(self):
        """The rule of version 2, on a chain that stores a selection of version 2."""
        from research_harness import openness_carried as carried
        with patch.object(carried, 'SELECTION_PROTOCOL', 'exactory-openness-carried-selection-v2'):
            native, receipt = self.start_chain()
        self.assertEqual(receipt['carried_selection']['protocol'], 'exactory-openness-carried-selection-v2')
        self.verify_stored()
        packets = self.finish_chain(native)
        self.hide_extraction_in_bundle()
        records, inventory, identity, selection, cutoff = self.read_selection_context()
        self.assertEqual(selection['turns'], carried.select_carried_readings(
            cutoff.records, cutoff, inventory, identity, protocol=selection['protocol']))
        self.assert_mismatch(dict(selection, turns=[]))
        # The complete stored selection passes the cutoff comparison but its
        # carried origin cannot authenticate on the changed current content.
        with self.assertRaises(ResearchError) as caught:
            self.verify_stored(selection)
        self.assertEqual(caught.exception.code, 'openness_reading_incomplete')
        last = records['review_assignment']['new-%d' % len(packets)]
        with self.assertRaises(ResearchError) as caught:
            reading.verify_chain(records, self.artifacts, last)
        self.assertEqual(caught.exception.code, 'openness_reading_incomplete')

    def test_content_recovered_after_the_cutoff_does_not_change_a_stored_selection(self):
        """The rule of version 2, on a chain that stores a selection of version 2."""
        from research_harness import openness_carried as carried
        hidden = self.hide_extraction_in_bundle()
        from research_harness.problem_openness import export_openness
        minimum = dict(searches=[dict(formulation=self.selected['statement'], search_id=search['id'])
            for search in self.searches], settling_work_id=None, duplicate_resolutions=[])
        native = export_openness(self.store, dict(assignment_id='new', reviewer_id='openness-reviewer',
            minimum=minimum), self.root / 'new-export', accept_gaps=True)['native_packet']
        with patch.object(carried, 'SELECTION_PROTOCOL', 'exactory-openness-carried-selection-v2'):
            receipt = self.assign('new', native)
        self.assertEqual(receipt['carried_selection']['protocol'], 'exactory-openness-carried-selection-v2')
        selection = json.loads(self.artifacts.read(receipt['carried_selection']['artifact']))
        self.assertEqual(selection['turns'], [])
        recovered = copy.deepcopy(hidden)
        recovered['units'] = []
        self.put('source_bundle', hidden['id'], recovered)
        self.verify_stored()
        records, inventory, identity, selection, cutoff = self.read_selection_context()
        present = carried.select_carried_readings(records, self.artifacts, inventory, identity,
                                                  protocol=selection['protocol'])
        self.assertTrue(present)
        self.assert_mismatch(dict(selection, turns=present))

    def test_next_chain_carries_a_chain_with_a_selection_of_version_3(self):
        receipt, packets = self.prepare_successive_chains()
        records, inventory, identity, selection, cutoff = self.read_selection_context()
        self.assertIn('middle', {row['origin']['chain'] for row in selection['turns']})
        last = records['review_assignment']['new-%d' % len(packets)]
        self.assertTrue(reading.verify_chain(records, self.artifacts, last))
        self.assert_mismatch(dict(selection, turns=[row for row in selection['turns']
            if row['origin']['chain'] != 'middle']))

    def test_successive_chains_select_and_verify_on_prepared_and_scoped_views(self):
        from research_harness.openness_carried import select_carried_readings
        self.prepare_successive_chains()
        records, inventory, identity, selection, cutoff = self.read_selection_context()
        expected = select_carried_readings(records, self.artifacts, inventory, identity, protocol=selection['protocol'])
        for preparation in (self.store._read_preparation(), self.store._read_scoped_preparation()):
            with self.subTest(view=type(preparation).__name__):
                self.assertEqual(select_carried_readings(preparation.records, self.artifacts, inventory, identity,
                                                         protocol=selection['protocol']), expected)
                self.verify_stored(records=preparation.records)

    def test_artifact_lost_after_the_cutoff_refuses_the_verification(self):
        self.complete_earlier_readings()
        native, receipt = self.start_chain()
        self.assertEqual(receipt['carried_selection']['protocol'], 'exactory-openness-carried-selection-v3')
        packets = self.finish_chain(native)
        records, inventory, identity, selection, cutoff = self.read_selection_context()
        last = records['review_assignment']['new-%d' % len(packets)]
        old = [row for row in selection['turns'] if row['origin']['chain'] == 'turn-1']
        self.assertGreater(len(old), 1)
        altered = [selection, dict(selection, turns=[]), dict(selection, turns=selection['turns'][:1])]
        first_packet = records['review_assignment']['turn-1']['packet']
        inner_output = records['review_attempt'][old[1]['origin']['attempt_id']]['output']
        for reference, corrupt, code in ((first_packet, False, 'artifact_missing'),
                (inner_output, False, 'artifact_missing'), (first_packet, True, 'artifact_corrupt')):
            with self.subTest(artifact=reference['sha256'], corrupt=corrupt):
                path = self.root / reference['path']
                content = path.read_bytes()
                try:
                    if corrupt:
                        path.write_bytes(bytes([content[0] ^ 1]) + content[1:])
                    else:
                        path.unlink()
                    for changed in altered:
                        with self.assertRaises(ResearchError) as caught:
                            self.verify_stored(changed)
                        self.assertEqual(caught.exception.code, code)
                    with self.assertRaises(ResearchError) as caught:
                        reading.verify_chain(records, self.artifacts, last)
                    self.assertEqual(caught.exception.code, code)
                finally:
                    path.write_bytes(content)
                self.verify_stored()
                self.assert_mismatch(altered[1])
                self.assert_mismatch(altered[2])

    def test_artifact_missing_at_the_first_assignment_refuses_the_assignment(self):
        released = patch.object(v7, 'V7_FINAL_FORMS', ('request',))
        released.start()
        self.addCleanup(released.stop)
        native = self.export(name='new-export', assignment_id='new')
        # The contract assertion comes before removing an artifact, so the base
        # fails for its protocol rather than an incidental refusal.
        from research_harness.openness_carried import build_carried_selection
        records = self.store.snapshot()['records']
        binding = json.loads(self.artifacts.read(native))
        inventory = v7.prepare_inventory(v7.build_inventory(records, self.artifacts, binding),
            binding, records['review_route']['route'])['inventory']
        identity = v7._describe_carried_identity(records, dict(id='new', reviewer_id='openness-reviewer',
            author_id='problem-author'), records['review_route']['route'], binding)
        built = build_carried_selection(records, self.artifacts, inventory, identity)
        self.assertEqual(built['selection']['protocol'], 'exactory-openness-carried-selection-v3')
        reference = records['review_assignment']['turn-1']['packet']
        path = self.root / reference['path']
        content = path.read_bytes()
        before = copy.deepcopy(records)
        try:
            path.unlink()
            with self.assertRaises(ResearchError) as caught:
                self.assign('new', native)
            self.assertEqual(caught.exception.code, 'artifact_missing')
            self.assertEqual(self.store.snapshot()['records'], before)
        finally:
            path.write_bytes(content)
        receipt = self.assign('new', native)
        self.assertIn('turn-1', receipt['carried_readings']['would_carry'] if
            'would_carry' in receipt['carried_readings'] else [row['chain'] for row in receipt['carried_readings']['chains']])
        # The nine-target packet exceeds the v7 per-request target floor and
        # exercises its real v6 fallback, including the diagnostic refusal: the
        # store cannot give the packet of an earlier chain on the same statement.
        bindings = bind_statement_searches(self, 'fallback-statement', ['Neighbour %d.' % number for number in range(8)])
        self.assign('old', export_bindings(self, 'old', bindings))
        self.invoke('old', self.build_reading_response(self.read_packet('old')))
        fallback = export_bindings(self, 'fallback', bindings)
        with remove_artifact(self, self.store.snapshot()['records']['review_assignment']['old']['packet']):
            fallback_receipt = self.assign('fallback', fallback)
        self.assertEqual(fallback_receipt['protocol_selection']['protocol'], reading.PROTOCOL_V6)
        self.assertEqual(fallback_receipt['carried_readings']['refusal']['code'], 'artifact_missing')
