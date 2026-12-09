"""Normalized quotations retain the exact delivered source characters."""

from __future__ import annotations

import unittest
import unicodedata
from itertools import product

from research_harness import review_excerpts
from research_harness import review_text_matching as matching


CONTRACT = 'exactory-review-normalized-quotes-v1'


class ReviewTextMatchingTests(unittest.TestCase):
    def test_composed_quote_keeps_decomposed_delivered_source_and_legacy_refusal(self):
        source = 'The\u0301ore\u0300me\n  establishes this result.'
        quote = 'Théorème establishes this result.'
        match = getattr(review_excerpts, 'find_delivered_excerpt', None)
        self.assertTrue(callable(match), 'The new-contract delivered excerpt matcher is missing.')
        found = match([dict(unit='u1', start=7, content=source)], 'u1', quote,
                      contract='exactory-review-normalized-quotes-v1')
        self.assertEqual(found, dict(unit='u1', start=7, end=7 + len(source), text=source))
        legacy_source, _ = review_excerpts.normalize_with_offsets(source)
        legacy_quote, _ = review_excerpts.normalize_with_offsets(quote)
        self.assertNotIn(legacy_quote, legacy_source)

    def test_intervals_cover_composition_expansion_hangul_and_whitespace(self):
        cases = [
            ('e\u0301', 'é', [(0, 2)]),
            ('\ufb03', 'ffi', [(0, 1), (0, 1), (0, 1)]),
            ('\u1100\u1161\u11a8', '각', [(0, 3)]),
            ('\u3131\u314f', '가', [(0, 2)]),
            ('a\u0315\u0300', 'à\u0315', [(0, 3), (1, 2)]),
            ('\u0344', '\u0308\u0301', [(0, 1), (0, 1)]),
            ('\t A\u00a0 \nB \r', 'A B', [(2, 3), (3, 6), (6, 7)]),
            (' \n\t', '', []),
            ('', '', []),
        ]
        for source, text, intervals in cases:
            with self.subTest(source=source):
                self.assertEqual(matching.normalize_with_intervals(source), (text, intervals))

    def test_mixed_combining_sequences_follow_whole_string_unicode_normalization(self):
        alphabet = ('A', '\u0300', '\u0315', '\u0344', '\u1100', '\u1161', '\u11a8', '\ufb01', '\u00a8', '\t')
        for sequence in product(alphabet, repeat=3):
            source = ''.join(sequence)
            expected = ' '.join(unicodedata.normalize('NFKC', source).split())
            normalized, intervals = matching.normalize_with_intervals(source)
            self.assertEqual(normalized, expected, repr(source))
            self.assertEqual(len(intervals), len(expected), repr(source))
            self.assertTrue(all(0 <= low < high <= 3 for low, high in intervals), repr(source))

    def test_exact_substring_check_refuses_partial_expansion_and_extra_mark(self):
        cases = [('\ufb01', 'f'), ('\ufb01', 'i'), ('\ufb03\u0301', 'ff'),
                 ('a\u0315\u0300', 'à'), ('\u0344', '\u0308')]
        for source, text in cases:
            with self.subTest(source=source, text=text):
                self.assertIsNone(matching.find_text_match(source, text))
        self.assertEqual(matching.find_text_match('\ufb01 f', 'f'), dict(start=2, end=3, text='f'))
        self.assertEqual(matching.find_text_match('a\u0315\u0300', '\u0315'),
                         dict(start=1, end=2, text='\u0315'))
        self.assertEqual(matching.find_text_match('a\u0315\u0300', 'à\u0315'),
                         dict(start=0, end=3, text='a\u0315\u0300'))

    def test_matches_retain_full_hangul_and_compatibility_source_intervals(self):
        self.assertEqual(matching.find_text_match('X\u1100\u1161\u11a8 Y', '각', start=10),
                         dict(start=11, end=14, text='\u1100\u1161\u11a8'))
        self.assertEqual(matching.find_text_match('The \ufb03 form', 'ffi'),
                         dict(start=4, end=5, text='\ufb03'))

    def test_source_substring_can_trim_space_emitted_by_compatibility_character(self):
        self.assertEqual(matching.find_text_match('x\u00a8y', '\u0308y'),
                         dict(start=1, end=3, text='\u00a8y'))

    def test_empty_normalized_quote_cannot_supply_evidence(self):
        for quote in ('', ' \t\n'):
            self.assertIsNone(matching.find_text_match('delivered source', quote))

    def test_deliveries_cannot_bridge_gaps_adjacent_spans_or_units(self):
        cases = [
            [dict(unit='u1', start=0, content='Alpha '), dict(unit='u1', start=20, content='Beta')],
            [dict(unit='u1', start=0, content='Alpha '), dict(unit='u1', start=6, content='Beta')],
            [dict(unit='u1', start=0, content='Alpha '), dict(unit='u2', start=6, content='Beta')],
            [dict(unit='u2', start=0, content='Alpha Beta')],
        ]
        for deliveries in cases:
            with self.subTest(deliveries=deliveries):
                self.assertIsNone(review_excerpts.find_delivered_excerpt(
                    deliveries, 'u1', 'Alpha Beta', contract=CONTRACT))

    def test_matching_chooses_earliest_original_offset_without_mutating_deliveries(self):
        deliveries = [dict(unit='u1', start=30, content='source'),
                      dict(unit='u1', start=10, content='source')]
        found = review_excerpts.find_delivered_excerpt(deliveries, 'u1', 'source', contract=CONTRACT)
        self.assertEqual(found, dict(unit='u1', start=10, end=16, text='source'))
        self.assertEqual(deliveries, [dict(unit='u1', start=30, content='source'),
                                      dict(unit='u1', start=10, content='source')])

    def test_new_helper_does_not_enable_new_matching_for_legacy_contract(self):
        with self.assertRaises(ValueError):
            review_excerpts.find_delivered_excerpt([], 'u1', 'quote', contract=review_excerpts.PROTOCOL)

    def test_reordered_table_row_stays_refused_with_precise_difference(self):
        source = 'Z/2Z × Z/8Z H 1/24 2 1'
        quote = '1/24 Z/2Z × Z/8Z H 2 1'
        self.assertIsNone(matching.find_text_match(source, quote))
        describe = getattr(matching, 'describe_text_mismatch', None)
        self.assertTrue(callable(describe), 'The bounded mismatch helper is missing.')
        self.assertEqual(describe(source, quote), dict(
            normalized_matching_prefix_characters=5, matching_prefix_characters=5,
            source_start=14, source_window_start=19, source_window='2 1'))

    def test_missing_anchor_returns_only_terminal_not_found_status(self):
        answer = getattr(review_excerpts, 'answer_normalized_passage', None)
        self.assertTrue(callable(answer), 'The normalized passage helper is missing.')
        for _ in range(2):
            self.assertEqual(answer('delivered source', 'absent anchor', 20, contract=CONTRACT),
                             dict(status='not_found', reason='anchor_not_found'))
        self.assertEqual(answer('', None, 20, contract=CONTRACT),
                         dict(status='not_found', reason='anchor_not_found'))

    def test_mismatch_uses_longest_prefix_anywhere_and_earliest_source_tie(self):
        describe = getattr(matching, 'describe_text_mismatch', None)
        self.assertTrue(callable(describe), 'The bounded mismatch helper is missing.')
        self.assertEqual(describe('abX then abcdZ and abcdY', 'abcdQ', start=100), dict(
            normalized_matching_prefix_characters=4, matching_prefix_characters=4,
            source_start=109, source_window_start=113, source_window='Z and abcdY'))

    def test_mismatch_counts_only_complete_original_reviewer_prefixes(self):
        describe = getattr(matching, 'describe_text_mismatch', None)
        self.assertTrue(callable(describe), 'The bounded mismatch helper is missing.')
        cases = [('éZ', 'e\u0301X', 1, 2, 1, 'Z'),
                 ('fZ', '\ufb01X', 1, 0, 1, 'Z'),
                 ('ffZ', '\ufb03X', 2, 0, 2, 'Z'),
                 ('àZ', 'a\u0315\u0300X', 1, 0, 1, 'Z'),
                 ('f\ufb01Z', 'ffiX', 3, 3, 2, 'Z')]
        for source, quote, normalized, original, difference, window in cases:
            with self.subTest(source=source, quote=quote):
                details = describe(source, quote)
                self.assertEqual(details['normalized_matching_prefix_characters'], normalized)
                self.assertEqual(details['matching_prefix_characters'], original)
                self.assertEqual(details['source_window_start'], difference)
                self.assertEqual(details['source_window'], window)

    def test_mismatch_window_starts_at_original_difference_and_stays_bounded(self):
        describe = getattr(matching, 'describe_text_mismatch', None)
        self.assertTrue(callable(describe), 'The bounded mismatch helper is missing.')
        details = describe('e\u0301\n  ' + 'Z' * 200, 'é Q', start=8)
        self.assertEqual(details, dict(normalized_matching_prefix_characters=2, matching_prefix_characters=2,
                                      source_start=8, source_window_start=13, source_window='Z' * 120))
        self.assertEqual(describe('abc', 'abcd')['source_window'], '')
        self.assertEqual(describe('abc', 'abcd')['source_window_start'], 3)
        self.assertEqual(describe('abc', 'Z'), dict(normalized_matching_prefix_characters=0,
                                                   matching_prefix_characters=0, source_start=0,
                                                   source_window_start=0, source_window='abc'))
        self.assertEqual(describe('', 'Z'), dict(normalized_matching_prefix_characters=0,
                                                matching_prefix_characters=0, source_start=0,
                                                source_window_start=0, source_window=''))

    def test_delivered_mismatch_filters_units_and_ties_by_original_source_offset(self):
        describe = getattr(review_excerpts, 'describe_delivered_excerpt_mismatch', None)
        self.assertTrue(callable(describe), 'The delivered mismatch helper is missing.')
        deliveries = [dict(unit='u1', start=100, content='abcZ'),
                      dict(unit='u2', start=0, content='abcd'),
                      dict(unit='u1', start=20, content='abcY')]
        self.assertEqual(describe(deliveries, 'u1', 'abcd', contract=CONTRACT), dict(
            unit='u1', normalized_matching_prefix_characters=3, matching_prefix_characters=3,
            source_start=20, source_window_start=23, source_window='Y'))
        self.assertEqual(describe(deliveries, 'u3', 'abcd', contract=CONTRACT), dict(
            unit='u3', normalized_matching_prefix_characters=0, matching_prefix_characters=0,
            source_start=None, source_window_start=None, source_window=''))
        with self.assertRaises(ValueError):
            describe(deliveries, 'u1', 'abcd', contract=review_excerpts.PROTOCOL)

    def test_normalized_anchor_and_start_anchor_retain_exact_bounded_source(self):
        answer = getattr(review_excerpts, 'answer_normalized_passage', None)
        self.assertTrue(callable(answer), 'The normalized passage helper is missing.')
        source = 'X e\u0301\n  next'
        self.assertEqual(answer(source, 'é next', 5, contract=CONTRACT, start=20),
                         dict(status='delivered', start=22, end=27, text='e\u0301\n  '))
        self.assertEqual(answer(source, None, 2, contract=CONTRACT, start=20),
                         dict(status='delivered', start=20, end=22, text='X '))
        self.assertEqual(answer(source, ' \n', 5, contract=CONTRACT),
                         dict(status='not_found', reason='anchor_not_found'))
        for characters in (0, -1, True, 1.5):
            with self.subTest(characters=characters), self.assertRaises(ValueError):
                answer(source, None, characters, contract=CONTRACT)
        with self.assertRaises(ValueError):
            answer(source, None, 2, contract=review_excerpts.PROTOCOL)

    def test_long_repetitive_sources_keep_precise_prefix_without_crossing_expansions(self):
        describe = getattr(matching, 'describe_text_mismatch', None)
        self.assertTrue(callable(describe), 'The bounded mismatch helper is missing.')
        source = 'a' * 100000 + 'Z'
        quote = 'a' * 1000 + 'Q'
        details = describe(source, quote)
        self.assertEqual(details['normalized_matching_prefix_characters'], 1000)
        self.assertEqual(details['source_start'], 0)
        self.assertEqual(details['source_window_start'], 1000)
        self.assertEqual(details['source_window'], 'a' * 120)
        self.assertIsNone(matching.find_text_match('\ufb01' * 20000, 'if' * 500 + 'i'))

    def test_zero_prefix_fallback_picks_earliest_original_offset_under_reordered_marks(self):
        source = '\u0315\u0300ABC'
        for base in (0, 17):
            with self.subTest(start=base):
                details = matching.describe_text_mismatch(source, 'Z', start=base)
                self.assertEqual(details['normalized_matching_prefix_characters'], 0)
                self.assertEqual(details['matching_prefix_characters'], 0)
                self.assertEqual(details['source_start'], base)
                self.assertEqual(details['source_window_start'], base)
                self.assertEqual(details['source_window'], source)


if __name__ == '__main__':
    unittest.main()
