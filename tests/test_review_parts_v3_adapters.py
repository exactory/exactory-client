"""Focused selections of the original test_review_parts_v3 tests."""
from __future__ import annotations

import test_review_parts_v3 as fixtures
from test_review_parts_v3 import (
    ResearchError,
    build_native_acceptance_case,
    capacity,
    copy,
    legacy,
    make_turn_output,
    parts,
    patch,
    protocol,
    set_up_parts_v2_fixture,
)


class AdapterJourneyTests(fixtures.AdapterJourneyTests):
    def test_adjudicator_adapter_records_its_disposition(self):
        import test_review_parts_adjudication_journey as fixtures
        from research_harness import review_transport as transport
        case = fixtures.AdjudicationPartsCase()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.oversized(count=4, paragraphs=30000)
        from test_review_output_profile import build_row
        priors = [dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                  for kind in ('read', 'combine', 'check', 'final')]
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000), \
                patch.object(capacity, 'read_profile_priors', return_value=priors), \
                patch.object(case, 'output', side_effect=lambda assignment: make_turn_output(case.packet(assignment))):
            turns, final = case.finish_series()
            self.assertEqual(case.packet(final)[legacy.KEY]['protocol'], parts.PROTOCOL)
            try:
                case.record_final(final)
            except ResearchError as error:
                self.fail(repr(error.as_dict()))
        result = legacy.verify_series(case.case.read_records(), case.case.artifacts, final['id'])
        self.assertTrue(result['complete'], result['issues'])

    def test_context_repair_history_is_unitized_under_the_stored_frame(self):
        import test_review_parts_repair_journey as fixtures
        from test_review_output_profile import build_row
        case = fixtures.ResultRepairJourneyTests()
        case.output_tokens = 128000
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.oversized(count=2, characters=900000, limit=1300000)
        priors = [dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                  for kind in ('read', 'combine', 'check', 'final')]
        with patch.object(capacity, 'read_profile_priors', return_value=priors), \
                patch.object(fixtures, 'make_output', side_effect=make_turn_output):
            predecessor = case.assign()
            case.invoke(predecessor, make_turn_output(case.packet(predecessor)))
            binding = case.contaminate(predecessor)
            with patch.object(capacity, 'read_profile_priors', return_value=[]):
                repaired = case.repair_assignment(predecessor, binding)
            self.assertEqual(case.packet(repaired)[legacy.KEY]['protocol'], parts.PROTOCOL)
            self.assertEqual(case.packet(repaired)[legacy.KEY]['adapter'], 'context_repair')
            final = case.finish_repair(repaired)
            output = case.final_output()
            output['reassessment'] = dict(assignment_id=predecessor['id'], findings=[])
            case.record_final(final, output)
            verified = legacy.verify_series(case.case.read_records(), case.case.artifacts, final['id'])
            self.assertTrue(verified['complete'], verified['issues'])

    def test_native_adapter_recorded_final_authenticates_without_inline_handles(self):
        import test_review_parts_native as fixtures
        from codex_route_fixtures import invoke_codex
        case = set_up_parts_v2_fixture(self, fixtures.NativePartsTests())
        with patch.object(fixtures, 'make_output', side_effect=make_turn_output):
            turns, final = case.finish_series()
        self.assertEqual(case.read_packet(final)[legacy.KEY]['protocol'], parts.PROTOCOL)
        state = parts._read_value(case.artifacts, case.read_packet(final)[legacy.KEY]['state'])
        invoke_codex(case, final['id'], case.final_output([dict(ref='u1'), dict(ref=state['cards'][0]['id'])]))
        result = legacy.verify_series(case.store.snapshot()['records'], case.artifacts, final['id'])
        self.assertTrue(result['complete'], result['issues'])

    def test_native_command_accepts_and_audits_a_v3_series(self):
        case = build_native_acceptance_case(self, 'parts_v3_native_command_fixture')
        from research_harness import review_transport as transport
        turns = []
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000):
            assignment = case.assign_turn('turn-1')
            for number in range(40):
                turns.append(assignment['id'])
                packet = case.read_turn(assignment['id'])
                self.assertEqual(packet[legacy.KEY]['protocol'], parts.PROTOCOL)
                if packet[legacy.KEY]['kind'] == 'final':
                    state = parts._read_value(case.artifacts, packet[legacy.KEY]['state'])
                    output = copy.deepcopy(case.review)
                    output['schema_version'] = 2
                    output['findings']['openness'] = dict(outcome='unresolved',
                        statement_digest=output['claim_digest'], searched_at='2026-11-16',
                        coverage='The exact exported evidence.', reason='The series records an unresolved finding.',
                        evidence=[dict(ref='u1', start=0, end=20), dict(ref=state['cards'][0]['id'])])
                    case.invoke(assignment['id'], output)
                    case.review = protocol.assignment_state(case.store.snapshot()['records'], case.artifacts, assignment['id'])['output']
                    break
                case.invoke(assignment['id'], make_turn_output(packet))
                assignment = case.assign_turn('turn-' + str(number + 2), assignment['id'])
            else:
                self.fail('The native v3 command did not reach its final.')
        receipts = case.check_review()['reading_turns']
        self.assertEqual([row['assignment_id'] for row in receipts], turns)
        case.accept_result()
        self.assertIn('acceptance-000001', case.controller.status(full_audit=True)['acceptances'])

    def test_readiness_adapter_reaches_its_review_command_boundary(self):
        import test_review_parts_study as fixtures
        from research_harness import review_transport as transport, development
        case = set_up_parts_v2_fixture(self, fixtures.ReadinessPartsTests())
        case.enlarge_readiness()
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000), \
                patch.object(fixtures, 'make_output', side_effect=make_turn_output):
            turns, final = case.finish()
            self.assertEqual(case.packet(final)[legacy.KEY]['protocol'], parts.PROTOCOL)
            output = case.final_output(final, all_citations=True)
            case.invoke(final, output)
            verified = legacy.verify_series(case.records(), case.case.artifacts, final['id'])
            self.assertTrue(verified['complete'], verified['issues'])
            self.assertTrue(development._review(development._Context(case.records(), case.case.artifacts), output['support'], case.candidate,
                                               assignment_id=final['id'])['ready'])
            case.case.mutate(development.record_readiness_review, output['support'])
            self.assertEqual(case.records()['readiness_review'][output['support']['id']]['payload'], output['support'])

    def test_verification_adapter_reaches_the_verdict_command_boundary(self):
        import test_review_parts_study as fixtures
        from research_harness import review_transport as transport, verification
        case = set_up_parts_v2_fixture(self, fixtures.VerificationPartsTests())
        case.enlarge_verification()
        with patch.object(transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000), \
                patch.object(fixtures, 'make_output', side_effect=make_turn_output):
            turns, final = case.finish()
            self.assertEqual(case.packet(final)[legacy.KEY]['protocol'], parts.PROTOCOL)
            output = case.final_output(final)
            inventory = parts._read_value(case.case.artifacts, case.packet(final)[legacy.KEY]['inventory'])
            linked = next(row for row in inventory['units'] if case.case.linked in row['citations'])
            for check in output['checks']:
                check['evidence'] = [dict(ref=linked['handle'])]
            case.invoke(final, output)
            _, output = protocol.read_assignment_output(case.records(), case.case.artifacts, final['id'])
            self.assertTrue(verification.require_verdict_assignment(case.records(), case.case.artifacts,
                case.bind_value(final, output), output['verdict'])['ready'])
            payload = case.case.build_bind_payload(case.task['digest'], output['verdict'], observed=False)
            payload['assessment'].update(assignment_id=final['id'], checks=output['checks'])
            saved = case.case.mutate(verification.bind_verdict, payload)['result']
            self.assertEqual(saved['assessment']['assignment_id'], final['id'])
        self.assertTrue(legacy.verify_series(case.records(), case.case.artifacts, final['id'])['complete'])
