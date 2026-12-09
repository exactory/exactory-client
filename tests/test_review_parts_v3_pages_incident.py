"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    capacity,
    json,
    patch,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_a5_q7_two_hundred_material_objections_record_a_composite(self):
        from test_review_output_profile import build_row
        measured = patch.object(capacity, 'read_profile_priors', return_value=[
            dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
            for kind in ('single', 'read', 'combine', 'check', 'final')])
        measured.start()
        self.addCleanup(measured.stop)
        assignment, final = self.finish(self.start(200))
        self.assertGreater(len(final['pages']), 1)
        self.assertEqual(len({target for page in final['pages'] for target in page['targets']}), 218)
        for member in self.turns + [assignment]:
            attempt = next(row for row in self.case.read_records()['review_attempt'].values()
                           if row['assignment_id'] == member['id'])
            sizes = attempt['preflight']['plan_comparison']['sizes']['text_characters']
            self.assertLessEqual(sizes['value'], sizes['bound'])
        print('parts-v3 acceptance ' + json.dumps(dict(targets=218, pages=len(final['pages']),
            condensing_turns=len(final['closing']['condensing']), closing_pages=1), sort_keys=True))
