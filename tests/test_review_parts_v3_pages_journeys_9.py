"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    capacity,
    legacy,
    patch,
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_closing_after_a_capped_single_final_counts_only_its_own_cap_and_records(self):
        """A final in one request that splits into pages whose closing condenses after its cap. Each turn after the
        caps measures the room of the plan again, and the page plans that the turns leave replay in verify_series."""
        from test_review_output_profile import build_row
        from research_harness import review_failure_class as failures
        measured = patch.object(capacity, 'read_profile_priors', return_value=[
            dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
            for kind in ('read', 'combine', 'check', 'final', 'single')])
        measured.start()
        self.addCleanup(measured.stop)
        assignment = self.start(0)
        while self.packet(assignment)[legacy.KEY]['kind'] != 'final':
            assignment = self.advance(assignment)
        self.assertNotIn('page_plan_digest', self.packet(assignment)[legacy.KEY])
        self.invoke_usage(assignment, tokens=128000)
        assignment = self.replace_capacity(assignment)
        while self.packet(assignment)[legacy.KEY].get('final_form') != 'closing':
            assignment = self.advance(assignment)
        closing = assignment
        records = self.case.read_records()
        self.assertEqual(failures.count_position(records, self.case.artifacts, closing)['failed_attempts'], 0)
        self.invoke_usage(assignment, tokens=128000)
        assignment = self.replace_capacity(assignment)
        while self.packet(assignment)[legacy.KEY].get('final_form') == 'combine':
            assignment = self.advance(assignment)
        self.assertEqual(self.packet(assignment)[legacy.KEY]['final_form'], 'closing')
        records = self.case.read_records()
        self.assertEqual(failures.read_paged_position(self.case.artifacts, closing),
                         failures.read_paged_position(self.case.artifacts, assignment))
        self.assertEqual(failures.count_position(records, self.case.artifacts, assignment)['failed_attempts'], 1)
        self.finish(assignment)

    def test_refused_page_keeps_level_notice_and_notice_survives_capacity_split(self):
        from research_harness.review_continuation import plan_next
        first = self.reach_page(self.start(0))
        header = self.packet(first)[legacy.KEY]
        output = self.answer(first)
        status = next(path for path in output['targets'][0]['fields'] if path.endswith('/status'))
        output['targets'][0]['fields'][status] = 'invalid-status'
        receipt = self.invoke(first, output)
        self.assertIn('output_refusal', receipt)
        action = plan_next(self.case.read_records(), self.case.artifacts, first['id'])
        following = self.case.mutate(protocol.record_assignment, action['payload'])['result']
        corrected = self.packet(following)
        self.assertEqual(corrected[legacy.KEY]['page'], header['page'])
        self.assertEqual(corrected[legacy.KEY]['capacity']['material_allowance'], header['capacity']['material_allowance'])
        self.invoke_usage(following, tokens=128000)
        frozen = self.freeze_records()
        smaller = self.replace_capacity(following)
        packet = self.packet(smaller)
        self.assertEqual(packet['output_refusal'], corrected['output_refusal'])
        self.assertLess(len(packet[legacy.KEY]['page']['targets']), len(header['page']['targets']))
        self.finish(smaller)
        self.assert_frozen(frozen)
