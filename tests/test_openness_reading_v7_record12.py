"""Focused selections of the original test_openness_reading_v7_refusal tests."""
from __future__ import annotations

import test_openness_reading_v7_refusal as fixtures
from test_openness_reading_v7_refusal import (
    digest,
    plan_next,
    v7,
)


class Record12ShapeTests(fixtures.unittest.TestCase):
    def test_stopped_head_is_handed_to_an_export_whose_chain_carries_it(self):
        from openness_record12_fixtures import Record12ShapeCase as ShapeFixture, check_record12_cut_unchanged
        # A writable copy of the one build of this process; the last cleanup checks that the build kept its bytes.
        fixture = ShapeFixture.load_cut()
        self.addCleanup(check_record12_cut_unchanged)
        self.addCleanup(fixture.doCleanups)
        before = fixture.store.snapshot()['records']
        plan = plan_next(before, fixture.artifacts, 'stopped-57')
        self.assertEqual((plan['state'], plan.get('command')), ('handoff', 'export'), plan)
        self.assertEqual(plan['details']['successor']['protocol'], v7.PROTOCOL)
        _, receipt = fixtures.LegacySuccessorTests.execute_export(fixture, plan, identifier='shape-handoff')
        self.assertEqual(receipt['protocol_selection']['protocol'], v7.PROTOCOL)
        self.assertEqual(receipt['carried_readings'], plan['details']['successor']['carried_readings'])
        stopped = next(row for row in receipt['carried_readings']['chains'] if row['chain'] == 'stopped')
        self.assertEqual(len(stopped['turns']), 57)
        after = fixture.store.snapshot()['records']
        for kind, group in before.items():
            for key, row in group.items():
                self.assertEqual(digest(after[kind][key]), digest(row), (kind, key))
