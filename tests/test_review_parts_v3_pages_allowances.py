"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    legacy,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_reduced_allowance_keeps_split_groups_pending_requests_and_arguments(self):
        self.pin_final(7, raised_allowance=1)
        first = self.reach_page(self.start(0))
        original_targets = self.packet(first)[legacy.KEY]['page']['targets']
        self.assertEqual(len(original_targets), 7)
        self.invoke_usage(first, tokens=128000)
        split = self.replace_capacity(first)
        self.assertEqual(self.packet(split)[legacy.KEY]['page']['targets'], original_targets[:4])
        self.invoke_usage(split, dict(kind='requests', unit_requests=[dict(unit='u1', start=0, end=20)],
            source_requests=[]), tokens=64000)
        pending = self.assign('pending-split', split['id'])
        self.assertEqual(self.packet(pending)['review_parts_requests'][0]['end'], 20)
        self.invoke_usage(pending, dict(stage='material', title='Pending argument', part=1,
            text='The first part of the argument.', more=True), tokens=12)
        frozen = self.freeze_records()
        reduced = self.assign('reduced-pending', pending['id'])
        self.assertEqual(len(self.packet(reduced)[legacy.KEY]['page']['targets']), 1)
        self.assertEqual(self.packet(reduced)['review_parts_material_request']['part'], 2)
        before = self.packet(reduced)[legacy.KEY]
        self.invoke_usage(reduced, tokens=128000)
        replacement = self.replace_capacity(reduced)
        after = self.packet(replacement)[legacy.KEY]
        self.assertEqual(after['page_plan_digest'], before['page_plan_digest'])
        self.assertEqual(after['capacity']['answer_bound'], before['capacity']['answer_bound'] // 2)
        resumed = self.advance(replacement, dict(stage='material', title='Pending argument', part=2,
            text='The second part of the argument.', more=False))
        start = len(self.turns)
        final, record = self.finish(resumed)
        for assignment in self.turns[start:] + [final]:
            header = self.packet(assignment)[legacy.KEY]
            if 'page' in header:
                self.assertLessEqual(len(header['page']['targets']), 1)
                targets = set(header['page']['targets'])
                if targets & set(original_targets):
                    self.assertTrue(targets <= set(original_targets[:4]) or targets <= set(original_targets[4:]))
        self.assertEqual(len([target for row in record['pages'] for target in row['targets']]), 18)
        self.assert_frozen(frozen)
