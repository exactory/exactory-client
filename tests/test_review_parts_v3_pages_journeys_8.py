"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    composition,
    continuation,
    legacy,
    protocol,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_closing_capacity_condenses_rows_and_refused_block_keeps_its_level(self):
        from research_harness.review_continuation import plan_next
        assignment = self.reach_page(self.start(0))
        while self.packet(assignment)[legacy.KEY].get('final_form') != 'closing':
            assignment = self.advance(assignment)
        self.invoke_usage(assignment, tokens=128000)
        assignment = self.replace_capacity(assignment)
        header = self.packet(assignment)[legacy.KEY]
        self.assertEqual(header['final_form'], 'combine')
        bad = dict(block=header['block']['handle'], summary='Oversized.' * 1000, refs=header['block']['entries'][:1])
        receipt = self.invoke(assignment, bad)
        self.assertIn('output_refusal', receipt)
        frozen = self.freeze_records()
        action = plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertEqual(action['state'], 'replace', action)
        following = self.case.mutate(protocol.record_assignment, action['payload'])['result']
        self.assertEqual(self.packet(following)[legacy.KEY]['block'], header['block'])
        self.assertEqual(self.packet(following)[legacy.KEY]['capacity']['material_allowance'], header['capacity']['material_allowance'])
        final, record = self.finish(following)
        self.assertEqual(len(record['closing']['condensing']), 2)
        self.assert_frozen(frozen)

    def test_composed_output_refusal_belongs_to_closing_with_notice(self):
        from research_harness.review_continuation import plan_next
        source = self.case.metadata(95)
        self.case.capture(source, pdf_text='An optional source was never requested.')
        assignment = self.reach_page(self.start(0))
        while self.packet(assignment)[legacy.KEY].get('final_form') != 'closing':
            assignment = self.advance(assignment)
        packet = self.packet(assignment)
        inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
        optional = next(row for row in inventory['units'] if not row['required'] and
                        row['source']['identity'].get('version_id') == source)
        output = self.answer(assignment)
        output['fields']['/value/evidence'] = [dict(ref=optional['handle'])]
        receipt = self.invoke(assignment, output)
        self.assertIn('output_refusal', receipt)
        self.assertTrue(receipt['output_refusal']['details']['composed_output'])
        self.assertFalse(self.case.read_records().get('review_composite'))
        frozen = self.freeze_records()
        action = plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertEqual(action['state'], 'replace', action)
        following = self.case.mutate(protocol.record_assignment, action['payload'])['result']
        notice = self.packet(following)['output_refusal']['composed_finding']
        self.assertEqual(notice['path'], '/value/evidence')
        final, record = self.finish(following)
        self.assertEqual(record['closing']['assignment_id'], final['id'])
        self.assert_frozen(frozen)

    def test_page_citing_an_unrequested_unit_is_refused_at_the_page(self):
        """S-F1 of the review of the merged tree of 0.93.0. The rule that a page cites only what this series delivered
        reads the records, so it ran only on the composed answer. A page that cites an optional unit that no turn
        requested is refused at its own place, and the plan replaces the page."""
        source = self.case.metadata(95)
        self.case.capture(source, pdf_text='An optional source was never requested.')
        assignment = self.reach_page(self.start(0))
        packet = self.packet(assignment)
        inventory = legacy.read_inventory(self.case.artifacts, packet[legacy.KEY]['inventory'])
        optional = next(row for row in inventory['units'] if not row['required'] and
                        row['source']['identity'].get('version_id') == source)
        output, field = self.answer_citing(assignment, dict(ref=optional['handle']))
        receipt = self.invoke(assignment, output)
        refusal = receipt['output_refusal']
        self.assertEqual(refusal['check'], 'review.evidence_delivery', refusal)
        self.assertEqual(refusal['details']['path'], '/targets/0/fields/' + composition._escape_field(field))
        action = continuation.plan_next(self.case.read_records(), self.case.artifacts, assignment['id'])
        self.assertEqual(action['state'], 'replace', action)

    def test_successful_page_denser_ratio_repacks_without_level_change_and_records(self):
        self.run_adaptation(480000, 64000, ratio=True)
