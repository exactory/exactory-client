"""Focused selections of the original test_continuity_guard_forms tests."""
from __future__ import annotations

import test_continuity_guard_forms as fixtures
from test_continuity_guard_forms import (
    G4_EVIDENCE,
    MATH_CARRY_EVIDENCE,
    failures,
    forms,
    guard,
    patch,
    record_reachable_errors,
    require_evidence_tests,
    stage3,
    stop_classes,
    unittest,
)


class FormCountingTests(fixtures.FormCountingTests):
    def test_g4_page_split_starts_new_positions_without_spending_a_refusal_replacement(self):
        self.assertEqual(require_evidence_tests(G4_EVIDENCE), {})
        for family in guard.FORM_FAMILIES.values():
            with self.subTest(family=family):
                try:
                    form = forms.build_turn(self, family, 'page')
                    plan, counts, _ = forms.drive_failures(self, form, forms.fail_size_request('output_over_cap', None),
                                                           'output_over_cap', limit=4)
                    self.assertEqual(plan['state'], 'replace', plan)
                    before = forms.list_page_targets(form)
                    boundary = forms.check_replacement(self, form, plan)
                    after = forms.list_page_targets(form, boundary['id'])
                    self.assertLess(len(after), len(before))
                    self.assertTrue(set(after) < set(before))
                    records = form.records()
                    following = records['review_assignment'][boundary['id']]
                    position = failures.count_position(records, form.case.artifacts, following)
                    self.assertEqual(position['replacements']['output_refused'], 0)
                    self.assertEqual(position['attempts'], [])
                    parent = failures.count_position(records, form.case.artifacts, records['review_assignment'][form.head])
                    self.assertEqual(parent['failed_attempts'], counts[1], parent)
                finally:
                    self.doCleanups()


class FormFindingTests(fixtures.FormFindingTests):
    pass


class FormJourneyTests(fixtures.FormJourneyTests):
    @record_reachable_errors('plan_next')
    def test_g8_v5_and_v6_finals_over_the_input_limit_hand_off_to_a_v7_chain_in_pages_that_records(self):
        """A chain of v5 and one of v6 whose final the provider refused for its input, over a statement of nine
        formulations: the handoff export starts a v7 chain that carries the readings, and whose final, in pages,
        records a finding. The two old chains of four large texts are what needs the time of this test."""
        import test_openness_reading_v7_refusal_successors as refusal
        from test_openness_page_replacement import PageReplacementTests
        from unittest.mock import patch
        from research_harness import openness_reading as reading, openness_reading_v7 as v7
        from research_harness.review_continuation import plan_next
        self.assertEqual(require_evidence_tests(MATH_CARRY_EVIDENCE), {})
        for historical in (True, False):
            with self.subTest(protocol='v5' if historical else 'v6'):
                try:
                    case = forms.prepare_unit_fixture(self, refusal.LegacySuccessorTests,
                                                      'test_k7_v5_input_limit_exports_to_v7_carries_and_records')
                    pages = patch.object(v7, 'V7_FINAL_FORMS', ('request', 'pages'))
                    pages.start()
                    self.addCleanup(pages.stop)
                    case.select_targets(9)
                    case.historical_v5 = historical
                    with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS',
                                      (reading.PROTOCOL_V5,) if historical else (reading.PROTOCOL_V6,)):
                        head = case.fail_legacy_final(
                            expected_protocol=reading.PROTOCOL_V5 if historical else reading.PROTOCOL_V6)
                    with patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6)):
                        plan = plan_next(case.store.snapshot()['records'], case.artifacts, head)
                        self.assertEqual((plan['state'], plan['command']), ('handoff', 'export'), plan)
                        self.assertIn(plan['code'], stop_classes.STOP_REGISTRY)
                        reference, receipt = case.execute_export(plan)
                        self.assertEqual(receipt['protocol_selection']['protocol'], v7.PROTOCOL)
                        self.assertTrue(receipt['carried_readings']['chains'])
                        current, stages = 'successor', []
                        for number in range(40):
                            packet = case.read_packet(current)
                            stages.append(reading.find_stage(packet))
                            case.invoke(current, PageReplacementTests.answer(case, packet))
                            if stages[-1] in ('final', 'closing'):
                                break
                            case.assign('successor-%d' % number, reference, prior=current)
                            current = 'successor-%d' % number
                        self.assertIn('page', stages)
                        self.assertEqual(stages[-1], 'closing')
                        records = case.store.snapshot()['records']
                        self.assertTrue(reading.verify_chain(records, case.artifacts, records['review_assignment'][current]))
                        result = case.mutate(case.load_problem_module().record_openness,
                                             dict(assignment_id=current))['result']
                        self.assertEqual(result['outcome'], 'unresolved')
                finally:
                    self.doCleanups()
