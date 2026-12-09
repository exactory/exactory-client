"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_every_level_at_limit_repeats_at_floor_then_decision_stop(self):
        from research_harness.review_continuation import plan_next
        assignment = self.reach_page(self.start(0))
        repeated = False
        for index in range(30):
            self.invoke_usage(assignment, tokens=128000, attempt_id='floor-cap-%d' % index)
            action = plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])
            if action['state'] == 'replace':
                assignment = self.case.mutate(protocol.record_assignment, action['payload'])['result']
            elif action['state'] == 'run':
                repeated = True
            else:
                self.assertTrue(repeated)
                self.assertEqual((action['state'], action['code']), ('stop', 'review_output_over_cap'), action)
                return
        self.fail('The pinned floor did not reach its D2 decision stop.')

    def test_floor_decision_through_plan_next_is_taken_by_the_store(self):
        """S-F4 of the review of the merged tree of 0.93.0, for the parts protocol v3: a page whose answers are whole
        at the output limit ends, through plan_next, with the decision of its capacity recovery. Its answer moves the
        series to a route of another class (the condition of item A16), because the store refuses a route of the same
        class for this series."""
        from research_harness.review_continuation import plan_next
        from research_harness.review_route_capacity import OUTPUT_CLASS_ROUTE_CONDITION
        assignment = self.reach_page(self.start(0))
        for index in range(30):
            self.invoke_usage(assignment, tokens=128000, attempt_id='floor-cap-%d' % index)
            action = plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])
            if action['state'] == 'replace':
                assignment = self.case.mutate(protocol.record_assignment, action['payload'])['result']
            elif action['state'] != 'run':
                break
        self.assertEqual((action['state'], action['code']), ('stop', 'review_output_over_cap'), action)
        self.assertEqual(action['details']['decision']['then'], action['details']['recovery']['then'])
        [answer] = action['details']['decision']['then']
        self.assertEqual((answer['answer'], answer['condition']), ('Move to another route', OUTPUT_CLASS_ROUTE_CONDITION))

    def test_successful_page_above_seventy_five_percent_lowers_level_and_records(self):
        self.run_adaptation(480000, 100000)

    def test_successful_page_below_thirty_five_percent_raises_level_and_records(self):
        self.run_adaptation(120000, 12)
