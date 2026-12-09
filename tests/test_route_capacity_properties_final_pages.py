"""Focused selections of the original test_route_capacity_properties tests."""
from __future__ import annotations

import test_route_capacity_properties as fixtures
from test_route_capacity_properties import (
    ResearchError,
    copy,
    patch,
    reading,
    v7,
)


class ReadingCapacityCommandTests(fixtures.ReadingCapacityCommandTests):
    def test_final_pages_five_and_twenty_thousand_targets_stop_both_admissions_then_execute_smaller_answer(self):
        from research_harness import openness_reading_v7
        released = patch.object(openness_reading_v7, 'V7_FINAL_FORMS', ('request',))
        released.start()
        self.addCleanup(released.stop)
        from research_harness import review_protocol as protocol
        from research_harness.problem_openness import export_openness
        for count in (5000, 20000):
            with self.subTest(targets=count):
                case = self.make_case(characters=200)
                case.selected = case.select_statement(identifier='many-targets', candidate_id='candidate-1',
                    neighbours=['Neighbour %d.' % number for number in range(count - 1)])
                # Seed repeated canonical search rows in one fixture transaction;
                # commands still export, validate and refuse the complete minimum.
                formulations = case.selected['neighbours']
                def seed_searches(tx):
                    for number, formulation in enumerate(formulations, 1):
                        row = dict(copy.deepcopy(case.search), id='shape-search-%d' % number,
                                   question=formulation, queries=[formulation])
                        tx.put('literature_search', row['id'], row)
                    return {}
                case.store.mutate('fixture.search-shape', dict(targets=count), seed_searches,
                    expected_revision=case.store.revision, request_id='seed-shape')
                minimum = dict(searches=[dict(formulation=case.selected['statement'], search_id=case.search['id'])] +
                    [dict(formulation=formulation, search_id='shape-search-%d' % number)
                    for number, formulation in enumerate(formulations, 1)],
                               settling_work_id=None, duplicate_resolutions=[])
                with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
                    native = export_openness(case.store, dict(assignment_id='turn-1', reviewer_id='openness-reviewer',
                        minimum=minimum), case.root / 'many-export', accept_gaps=True)['native_packet']
                    revision = case.store.revision
                    with patch.object(protocol.transport, 'send_request') as send, self.assertRaises(ResearchError) as caught:
                        case.assign('turn-1', native)
                    send.assert_not_called()
                    self.assertEqual(caught.exception.code, 'review_route_capacity_below_floor')
                    details = caught.exception.details
                    self.assertEqual({row['protocol'] for row in details['admissions']}, {v7.PROTOCOL, reading.PROTOCOL_V6})
                    self.assertTrue(all(row['state'] == 'stop' for row in details['admissions']))
                    self.assertEqual(case.store.revision, revision)
                    self.assertEqual(len(details['decision']['then']), 2)
                    self.assertFalse(details['serving_routes'])
                    self.assertTrue(details['unserved_range'])
                    # The route answer explicitly names the unserved range:
                    # no registered serving route is hidden behind an export.
                    route_answer = details['decision']['then'][1]
                    self.assertEqual(route_answer['steps'][0]['command'], 'review-route')
                    # Execute the smaller-packet answer's prerequisite, export,
                    # public check, assignment and chain through recording.
                    case.selected = case.select_statement(identifier='smaller', candidate_id='candidate-1', neighbours=[])
                    smaller = case.export(name='smaller-export')
                    from research_harness.check_mode import check_mutation
                    payload = dict(id='turn-1', route_id='route', dossier_id=None, role='native_math',
                        reviewer_id='openness-reviewer', author_id='problem-author', context=dict(native_packet=smaller))
                    checked = check_mutation(case.store, protocol.record_assignment, payload,
                        expected_revision=case.store.revision, request_id='smaller-check', bounded_payload=payload)
                    assigned = case.mutate(protocol.record_assignment, payload)['result']
                    self.assertEqual(checked['protocol_selection'], assigned['protocol_selection'])
                    self.assertEqual(self.drive_commands(case, smaller)['end'], 'recorded_finding')
