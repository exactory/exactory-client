"""Focused selections of the original test_review_parts_v3_pages tests."""
from __future__ import annotations

import test_review_parts_v3_pages as fixtures
from test_review_parts_v3_pages import (
    capacity,
    legacy,
    make_turn_output,
    parts,
    patch,
)


class PagedSeriesTests(fixtures.PagedSeriesTests):
    def test_final_request_matrix_from_one_recorded_store(self):
        """Reuse the recorded reads and block. Vary the final request, timing, currency and delivery size."""
        from itertools import product
        from research_harness.review_refusal import evidence_arrays
        from test_review_output_profile import build_row

        self.pin_final(18)
        self.oversized(count=1, characters=4000, limit=1300000)
        self.objections = []
        version = self.case.metadata(91)
        self.case.capture(version, pdf_text='The source records a finite example.')
        profile = [dict(build_row(level=None, kind=kind, thinking=1), largest_output_tokens=12)
                   for kind in ('single', 'read', 'combine', 'check', 'final')]

        choose_block = parts._select_condensing_block
        def one_block(route, plan, limits, state, **options):
            if not options['reading'] and state['entries'] and not state['combinations']:
                entries = parts._describe_entry_rows(route, parts._list_state_entries(state))
                return parts.cut_condensing_blocks(entries, limits['material_allowance'])[0]
            return choose_block(route, plan, limits, state, **options)

        def read_or_combine(packet):
            answer = make_turn_output(packet)
            if packet[legacy.KEY]['kind'] == 'read':
                for card in answer['cards']:
                    card['summary'] = 'Original note. ' * 180
            return answer

        with patch.object(capacity, 'read_profile_priors', return_value=profile), \
                patch.object(parts, '_select_condensing_block', side_effect=one_block):
            from research_harness import review_single_request
            with patch.object(review_single_request, 'describe_task_entry', return_value='task'):
                seed = self.assign()
            seed_seen = set()
            while self.packet(seed)[legacy.KEY]['kind'] != 'final':
                receipt = self.run_matrix_step(seed, seed_seen, read_or_combine)
                self.assertNotIn('output_refusal', receipt, receipt.get('output_refusal'))
                seed = self.run_matrix_step(seed, seed_seen)
            self.assertNotIn('final_page_plan', self.packet(seed)[legacy.KEY])
            cases = [(request, when, event, split)
                     for request, when, event, split in product(
                         ('unit', 'record', 'entries', 'source'), ('before', 'after', 'unfinished'),
                         ('none', 'late', 'currency'), (False, True))]
            cases.extend((request, when, 'none', False)
                         for request, when in product(('legacy_source', 'settlement'), ('before', 'after')))
            example = self.case.build_review_output('result')
            for request, when, event, split in cases:
                with self.subTest(request=request, when=when, event=event, split=split), self.copy_store():
                    self.drive_final_request_case(seed, request, when, event, split, example,
                                                  read_or_combine, evidence_arrays)
