"""Focused selections of the original test_review_session_v4_pages tests."""
from __future__ import annotations

import test_review_session_v4_pages as fixtures


class SessionPagesTests(fixtures.SessionPagesSupport):
    def test_a12_page_at_output_limit_splits_and_records(self):
        current = self.start(targets=9)
        before = self.read_packet(current)['session_final']['page']['targets']
        replacement = self.replace_capacity(current)
        after = self.read_packet(replacement)['session_final']['page']['targets']
        self.assertEqual(after, before[:(len(before) + 1) // 2])
        _, _, record = self.finish_pages(replacement)
        self.assertEqual(len({key for row in record['pages'] for key in row['targets']}), 9)

    def test_a5_a14_bar_pages_reach_recorded_review(self):
        current = self.start()
        final, packets, record = self.finish_pages(current)
        self.assertGreater(len(record['pages']), 1)

    def test_a5_a14_result_200_objections_reach_recorded_review(self):
        self.finish_pages(self.start('result', 200))

    def test_a5_a14_slate_pages_reach_recorded_review(self):
        self.finish_pages(self.start('slate'))

    def test_admission_forecasts_pages_condensing_and_closing(self):
        current = self.start(check=True)
        self.assertEqual(self.admission_check['check'], 'accepted')
        self.assertFalse(self.admission_check['recorded'])
        checked = self.admission_check['session_admission']
        self.assertEqual(checked['state'], 'record')
        self.assertGreater(checked['forecast']['by_kind']['final']['pages'], 1)
        self.assertEqual(checked['forecast']['by_kind']['final']['closing_pages'], 1)
        self.assertIn('condensing_turns', checked['forecast']['by_kind']['final'])
        final = current['capacity_forecast']['by_kind']['final']
        self.assertGreater(final['pages'], 1)
        self.assertEqual(final['closing_pages'], 1)
        self.assertIn('condensing_turns', final)

    def test_astra_b7_one_request_input_limit_replaced_by_pages(self):
        self.finish_pages(self.replace_capacity(self.start(targets=7), 'input_over_limit'))

    def test_astra_b7_one_request_output_limit_replaced_by_pages(self):
        current = self.start(targets=7)
        self.assertNotIn('page', self.read_packet(current)['session_final'])
        self.finish_pages(self.replace_capacity(current))

    def test_astra_b7_one_request_timeout_replaced_by_pages(self):
        self.finish_pages(self.replace_capacity(self.start(targets=7), 'timeout'))
