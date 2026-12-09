"""Parts v2 read turns must leave room for a valid minimum card answer."""

from __future__ import annotations

import unittest

from research_harness import review_parts as parts
from research_harness.errors import ResearchError
from research_harness.evidence import digest
from review_parts_fixtures import make_output, make_packet, plan


def make_minimum_output(turn):
    output = make_output(turn)
    for card in output['cards']:
        card['summary'] = 'x'
    return output


class ReadCardAllowanceTests(unittest.TestCase):
    def assert_accepts_minimum(self, turn):
        header = turn[parts.KEY]
        output = make_minimum_output(turn)
        self.assertLessEqual(len(parts.render_json(output['cards'])), header['output_allowance'])
        delta = parts.validate_output(turn, output, turn['_test_inventory'])
        self.assertLessEqual(len(parts.render_json(delta['cards'])), header['card_budget_remaining'])
        return delta

    def test_short_units_fit_both_wire_and_retained_card_budgets(self):
        packet = make_packet(100, 1, body='x' * 80000)
        turn = plan(packet, room=40000)
        header = turn[parts.KEY]
        self.assertEqual(header['kind'], 'read')
        self.assertGreater(len(make_minimum_output(turn)['cards']), 1)
        self.assert_accepts_minimum(turn)

    def test_raise_allowance_for_distinct_owners_including_shared_fragments(self):
        packet = make_packet(100, 1)
        packet['problem_evidence']['readings'] = [dict(id='reading', text='r')]
        packet['problem_evidence']['passages'] = [
            dict(reading_id='reading', text='a'), dict(reading_id='reading', text='b')]
        packet['problem_evidence']['computations'] = [dict(description='x' * 500000)]
        # Isolate card fitting from the route input fitter.
        turn = plan(packet, input_limit=80000, measure=lambda candidate: 0)
        output = make_minimum_output(turn)

        self.assertEqual(len(output['cards']), 102)
        self.assertEqual(turn[parts.KEY]['output_allowance'], len(parts.render_json(output['cards'])))
        self.assertGreater(turn[parts.KEY]['output_allowance'], 4000)
        delta = self.assert_accepts_minimum(turn)
        shared = next(card for card in delta['cards'] if card['unit'] == 'u101')
        self.assertEqual([row['handle'] for row in shared['carded_units']], ['u102', 'u103'])

    def test_reduce_owners_when_retained_metadata_exceeds_the_budget(self):
        turn = plan(make_packet(100, 1, body='x' * 80000),
                    input_limit=40000, measure=lambda candidate: 0)

        self.assertLess(len(make_minimum_output(turn)['cards']), 101)
        self.assert_accepts_minimum(turn)

    def test_reduce_owners_when_minimum_cards_exceed_the_turn_cap(self):
        turn = plan(make_packet(1000, 1), input_limit=1000000, measure=lambda candidate: 0)

        self.assertLess(len(make_minimum_output(turn)['cards']), 1000)
        self.assertLessEqual(turn[parts.KEY]['output_allowance'], 80000)
        self.assert_accepts_minimum(turn)

    def test_include_shared_fragment_metadata_in_the_retained_budget(self):
        packet = make_packet(0)
        packet['problem_evidence']['readings'] = [dict(id='reading', text='r')]
        packet['problem_evidence']['passages'] = [
            dict(reading_id='reading', text=text,
                 cite=dict(kind='record', record_kind='source', id=text * 11000))
            for text in ('a', 'b')]
        turn = plan(packet, input_limit=40000, measure=lambda candidate: 0)

        self.assertEqual([card['unit'] for card in make_minimum_output(turn)['cards']], ['u1'])
        delta = self.assert_accepts_minimum(turn)
        self.assertEqual([row['handle'] for row in delta['cards'][0]['carded_units']], ['u2'])

    def test_refuse_an_owner_whose_minimum_retained_card_cannot_fit(self):
        packet = make_packet(1, 1)
        packet['problem_evidence']['openness_searches'][0]['cite'] = dict(
            kind='record', record_kind='literature_search', id='a' * 22000)

        with self.assertRaises(ResearchError) as raised:
            plan(packet, room=40000)

        self.assertIn(raised.exception.code, ('review_parts_no_progress', 'review_parts_inventory_too_large'))

    def test_keep_a_feasible_v2_packet_byte_identical(self):
        turn = plan(make_packet(8, 18000))
        clean = {key: value for key, value in turn.items() if key != '_test_inventory'}

        # Captured from the unpatched planner at the lane base.
        self.assertEqual(digest(clean), '68e00154b775e4411206a6787bf4bb20da99383d0dcd4cd92f27c5c424d54dff')
        self.assert_accepts_minimum(turn)
