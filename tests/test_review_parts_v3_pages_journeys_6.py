"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_single_final_input_limit_becomes_pages_and_records(self):
        self.run_single_final_capacity_event('input_over_limit')

    def test_single_final_output_limit_becomes_pages_and_records(self):
        self.run_single_final_capacity_event('output_over_cap')

    def test_single_final_timeout_becomes_pages_and_records(self):
        self.run_single_final_capacity_event('timeout')
