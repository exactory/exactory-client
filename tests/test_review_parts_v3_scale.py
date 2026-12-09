"""Focused selections of the original test_review_parts_v3 tests."""
from __future__ import annotations

import test_review_parts_v3 as fixtures
from test_review_parts_v3 import (
    copy,
    patch,
    protocol,
)


class BuilderScaleTests(fixtures.BuilderScaleTests):
    def test_100000_units_of_twenty_characters_count_their_rows(self):
        result = self.run_inventory('fits', 100000, 20)
        self.assertGreaterEqual(result['delivery_characters'], 8400000)

    def test_10000_small_units_on_every_prior_class(self):
        for state in ('fits', 'over_limit_expected', 'unmeasured'):
            with self.subTest(state=state):
                self.run_inventory(state, 10000, 200)

    def test_Q17_reference_shapes_keep_one_body_and_rebuild_every_occurrence(self):
        from research_harness import review_parts_roles
        adapter = review_parts_roles.get_adapter('study_verification')
        for field in ('occurrences', 'citations', 'aliases'):
            for count in (1, 1000, 100000):
                with self.subTest(field=field, count=count):
                    item = dict(id='record-0', reason='x' * 11)
                    originals = {'entry-' + str(index): copy.deepcopy(item)
                                 for index in range(count if field == 'occurrences' else 1)}
                    source = dict(item=item, occurrences=[dict(path=['paper', 'sources', 'work'], key=key) for key in originals])
                    citations = ['citation-' + str(index) for index in range(count)] if field == 'citations' else []
                    if field == 'aliases':
                        body = self.artifacts.put(b'x' * 11, 'text/plain')
                        source['bodies'] = [dict(artifact=body, content='x' * 11, encoding='utf-8',
                            aliases=[dict(body, path='aliases/' + str(index)) for index in range(count)])]
                    logical = dict(protocol=protocol.PROTOCOL, role='verification', reviewer_id='reviewer', dossier_id=None,
                        paper=dict(kind='verification', task_digest='a' * 64, sources=dict(work=originals)), evidence=[])
                    if field == 'aliases':
                        logical['evidence'] = [dict(artifact=body, content='x' * 11, encoding='utf-8')]
                    definition = dict(adapter, enumerate_units=lambda packet: [copy.deepcopy(source)],
                                      citations=lambda unit: copy.deepcopy(citations))
                    with patch.object(review_parts_roles, 'get_adapter', return_value=definition):
                        self.run_inventory('fits', 1, 11, logical_override=logical)

    def test_thirty_times_capacity_10000_units_uses_full_card_allowances(self):
        for state in ('fits', 'over_limit_expected', 'unmeasured'):
            with self.subTest(state=state):
                self.run_inventory(state, 10000, None, use_allowances=True)
