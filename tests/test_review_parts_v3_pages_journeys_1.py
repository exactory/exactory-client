"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_forty_targets_reach_a_recorded_review(self):
        self.finish(self.start(22))

    def test_q7_eight_hundred_targets_check_admits_and_forecasts_pages(self):
        revision = self.case.store.revision
        result = self.start(782, check=True)  # With the 18 fixed targets of a result review: 800 targets.
        self.assertGreater(result['capacity_forecast']['by_kind']['final']['pages'], 1)
        self.assertEqual(self.case.store.revision, revision + 2)  # start seeds its two search records.
        # The read frame holds the table of the 800 targets beside its four reserves, each at its whole size.
        read = result['capacity_plan']['frame']['read']
        reserves = ('$groups', '$continued_unit', '$seam', '$protocol')
        self.assertEqual({name: read['bounded_fields'][name] for name in reserves},
                         {name: read['fields'][name] for name in reserves})
