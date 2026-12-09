"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    legacy,
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_a14_page_at_output_limit_splits_then_records(self):
        first = self.reach_page(self.start(0))
        before = self.packet(first)[legacy.KEY]['page']['targets']
        self.invoke_usage(first, tokens=128000)
        frozen = self.freeze_records()
        replacement = self.replace_capacity(first)
        after = self.packet(replacement)[legacy.KEY]['page']['targets']
        self.assertEqual(after, before[:(len(before) + 1) // 2])
        self.finish(replacement)
        self.assert_frozen(frozen)

    def test_a6_refused_closing_is_replaced_with_notice_then_records(self):
        from research_harness.review_continuation import plan_next
        assignment = self.reach_page(self.start(0))
        while self.packet(assignment)[legacy.KEY].get('final_form') != 'closing':
            assignment = self.advance(assignment)
        refused = self.answer(assignment)
        refused['fields']['/value/status'] = 'invalid-status'
        receipt = self.invoke(assignment, refused)
        self.assertIn('output_refusal', receipt)
        frozen = self.freeze_records()
        action = plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertEqual(action['state'], 'replace', action)
        replacement = self.case.mutate(protocol.record_assignment, action['payload'])['result']
        self.assertIn('output_refusal', self.packet(replacement))
        self.finish(replacement)
        self.assert_frozen(frozen)

    def test_pending_multipart_argument_resumes_page_and_authenticates(self):
        assignment = self.reach_page(self.start(0))
        targets = self.packet(assignment)[legacy.KEY]['page']['targets']
        assignment = self.advance_from_plan(assignment, dict(stage='material', title='Independent argument',
            part=1, text='First part of the finite argument.', more=True))
        self.assertEqual(self.packet(assignment)[legacy.KEY]['page']['targets'], targets)
        self.assertEqual(self.packet(assignment)['review_parts_material_request']['part'], 2)
        assignment = self.advance_from_plan(assignment, dict(stage='material', title='Independent argument',
            part=2, text='Second part of the finite argument.', more=False))
        self.assertEqual(self.packet(assignment)[legacy.KEY]['page']['targets'], targets)
        output = self.answer(assignment)
        field = next(path for path in output['targets'][0]['fields'] if path.endswith('/evidence'))
        output['targets'][0]['fields'][field].append(dict(ref='m1'))
        assignment = self.advance_from_plan(assignment, output)
        final, record = self.finish(assignment)
        self.assertEqual(len({key for page in record['pages'] for key in page['targets']}), 18)

    def test_q7_five_thousand_targets_start_the_series_of_the_next_protocol(self):
        # About 4 s. The count is the subject: the table of 5,000 targets is larger than the frame of a turn.
        assignment = self.start(4982)
        header = self.packet(assignment)[legacy.KEY]
        self.assertEqual((header['protocol'], header['kind'], len(header['targets'])), (legacy.PROTOCOL, 'read', 5000))
        self.assertNotIn('capacity_plan', assignment)
