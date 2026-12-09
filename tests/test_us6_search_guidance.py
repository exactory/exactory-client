"""Exercise explicit search completion and append-only recovery with local captures."""

from __future__ import annotations

import copy

from research_harness.errors import ResearchError
from research_harness.evidence import digest
from research_harness import openness_minimum as minimums
from test_search_receipts import SearchCaptureCase


class SearchGuidanceTests(SearchCaptureCase):
    def build_material_payload(self, *, question=None, captured_at='2026-09-07T12:00:00Z',
                               rows=None, total=None, query='bounded', **parameters):
        rows = rows if rows is not None else [
            {'id': 'https://openalex.org/W1', 'title': 'Synthetic bounded result', 'type': 'article'}]
        capture = self.capture_page({'meta': {'count': len(rows) if total is None else total}, 'results': rows},
                                    query=query, captured_at=captured_at, **parameters)
        payload = self.build_search_payload([capture], [query])
        payload['captured_at'] = captured_at
        if question is not None:
            payload['question'] = question
        for row in payload['dispositions']:
            row['disposition'] = 'relevant'
        return payload

    def build_minimum(self, searches):
        return dict(schema_version=1, statement=searches[0]['question'], neighbours=[],
                    searches=[dict(formulation=search['question'], search_digest=digest(search))
                              for search in searches], reading_digests=[], settling_work_id=None)

    def test_stale_refusal_explains_explicit_completion_without_recency_inference(self):
        _, earlier = self.record_search_payload(self.build_material_payload())
        _, later = self.record_search_payload(self.build_material_payload(captured_at='2026-09-08T12:00:00Z'))
        minimum = self.build_minimum([later])
        before = self.read_workspace()
        with self.assertRaises(ResearchError) as caught:
            minimums.validate_minimum_bindings(minimum, later['question'], self.store.snapshot()['records'])
        self.assertEqual(caught.exception.code, 'openness_search_stale')
        self.assertEqual(caught.exception.details['search_ids'], [earlier['id']])
        self.assertEqual(self.read_workspace(), before)
        self.assertIn('record and bind a new search that explicitly completes it', str(caught.exception))
        self.assertIn('A newer date alone does not replace an earlier search.', str(caught.exception))

    def test_appended_completion_reuses_captures_and_preserves_both_stored_rounds(self):
        _, earlier = self.record_search_payload(self.build_material_payload())
        later_payload = self.build_material_payload(captured_at='2026-09-08T12:00:00Z')
        _, later = self.record_search_payload(later_payload)
        history = copy.deepcopy(self.store.snapshot()['records'])
        pins = {key: digest(row) for key, row in history['literature_search'].items()}
        payload = dict(later_payload, id='completing-search', completes=[
            dict(search_id=row['id'], closed_gaps=[]) for row in (earlier, later)])
        _, completing = self.record_search_payload(payload)
        minimum = self.build_minimum([completing])
        records = self.store.snapshot()['records']
        before = self.read_workspace()
        minimums.validate_minimum_bindings(minimum, minimum['statement'], records)
        notices = minimums.list_minimum_notices(minimum, records, self.artifacts)
        self.assertEqual(self.read_workspace(), before)
        self.assertEqual(completing['responses'], later['responses'])
        self.assertEqual(completing['captured_at'], later['captured_at'])
        self.assertEqual(len(records['literature_search']), 3)
        for kind, values in history.items():
            for key, value in values.items():
                self.assertEqual(records[kind][key], value)
        self.assertEqual({key: digest(records['literature_search'][key]) for key in pins}, pins)
        self.assertEqual(notices[0]['completes'], [
            dict(search_id=row['id'], search_digest=pins[row['id']], closed_gaps=[],
                 not_returned=[], completing_search_id=completing['id']) for row in (earlier, later)])

    def test_receipt_and_check_expose_the_same_append_only_recovery_guidance(self):
        _, earlier = self.record_search_payload(self.build_material_payload())
        payload = self.build_material_payload(captured_at='2026-09-08T12:00:00Z')
        payload['completes'] = [dict(search_id=earlier['id'], closed_gaps=[])]
        before = self.read_workspace()
        checked = self.assert_accepted_check(self.invoke_command('search', payload), self.store.revision)
        self.assertEqual(self.read_workspace(), before)
        receipt, completing = self.record_search_payload(payload)
        self.assertIn('completion_guidance', receipt)
        self.assertEqual(checked['completion_guidance'], receipt['completion_guidance'])
        self.assertIn('declare completes when recording each search', receipt['completion_guidance'])
        self.assertIn('keep them unchanged', receipt['completion_guidance'])
        self.assertIn('using the retained captures', receipt['completion_guidance'])
        self.assertIn('every material predecessor', receipt['completion_guidance'])
        self.assertIn('Bind those new searches in the minimum.', receipt['completion_guidance'])
        records = self.store.snapshot()['records']
        with self.assertRaises(ResearchError) as caught:
            minimums.validate_minimum_bindings(self.build_minimum([earlier]), earlier['question'], records)
        self.assertIn(receipt['completion_guidance'], str(caught.exception))
        minimums.validate_minimum_bindings(self.build_minimum([completing]), completing['question'], records)

    def test_invalid_completion_keeps_the_earlier_binding_required(self):
        cases = [('missing_work', 'works'), ('weaker_coverage', 'clean'), ('changed_query', 'queries'),
                 ('unresolved_judgment', 'judgments'), ('unclosed_gap', 'gaps')]
        for name, condition in cases:
            with self.subTest(case=name):
                question = 'Synthetic formulation for ' + name + '.'
                earlier_payload = self.build_material_payload(question=question)
                if name == 'missing_work':
                    earlier_payload = self.build_material_payload(question=question, rows=[
                        {'id': 'https://openalex.org/W1', 'title': 'First synthetic result', 'type': 'article'},
                        {'id': 'https://openalex.org/W2', 'title': 'Second synthetic result', 'type': 'article'}])
                if name == 'unclosed_gap':
                    earlier_payload['gaps'] = ['An earlier source remains uninspected.']
                _, earlier = self.record_search_payload(earlier_payload)
                options = dict(total=20) if name == 'weaker_coverage' else {}
                if name == 'changed_query':
                    options['filter'] = 'is_paratext:false'
                later_payload = self.build_material_payload(question=question,
                    captured_at='2026-09-08T12:00:00Z', **options)
                if name == 'unresolved_judgment':
                    later_payload['dispositions'][0]['disposition'] = 'out_of_scope'
                _, later = self.record_search_payload(later_payload)
                payload = dict(later_payload, id='completing-' + name, completes=[
                    dict(search_id=row['id'], closed_gaps=[]) for row in (earlier, later)])
                before = self.read_workspace()
                with self.assertRaises(ResearchError) as caught:
                    self.record_search_payload(payload)
                self.assertEqual(caught.exception.code, 'search_completion_invalid')
                self.assertEqual(caught.exception.details['condition'], condition)
                self.assertEqual(caught.exception.details['search_id'], earlier['id'])
                records = self.store.snapshot()['records']
                with self.assertRaises(ResearchError) as stale:
                    minimums.validate_minimum_bindings(self.build_minimum([later]), question, records)
                self.assertEqual(stale.exception.code, 'openness_search_stale')
                self.assertEqual(stale.exception.details['search_ids'], [earlier['id']])
                self.assertEqual(self.read_workspace(), before)

    def test_six_formulations_reduce_twelve_bindings_and_sixty_duplicates_to_six_and_thirty(self):
        formulations = ['Synthetic formulation %d.' % index for index in range(6)]
        rounds, payloads = [], []
        for round_index in range(2):
            searches = []
            for index, formulation in enumerate(formulations):
                rows = [dict(id='https://openalex.org/W%d' % (index * 10 + offset + 1),
                             title='Synthetic result %d %d' % (index, offset), type='article')
                        for offset in range(6)]
                payload = self.build_material_payload(question=formulation, rows=rows, per_page=10,
                    query='synthetic query %d' % index, captured_at='2026-09-0%dT12:00:00Z' % (round_index + 7))
                for row in payload['dispositions'][1:]:
                    row['disposition'] = 'duplicate'
                _, search = self.record_search_payload(payload)
                searches.append(search)
                if round_index == 1:
                    payloads.append(payload)
            rounds.append(searches)

        def bind_searches(searches):
            minimum = self.build_minimum(searches)
            minimum['neighbours'] = formulations[1:]
            minimum['duplicate_resolutions'] = [dict(search_digest=digest(search), work_id=row['work_id'],
                canonical_work_id=search['dispositions'][0]['work_id']) for search in searches
                for row in search['dispositions'][1:]]
            return minimum

        history = copy.deepcopy(self.store.snapshot()['records']['literature_search'])
        pins = {key: digest(row) for key, row in history.items()}
        full = bind_searches(rounds[0] + rounds[1])
        minimums.validate_minimum_bindings(full, formulations[0], self.store.snapshot()['records'])
        self.assertEqual(len(full['searches']), 12)
        self.assertEqual(len(full['duplicate_resolutions']), 60)
        with self.assertRaises(ResearchError) as caught:
            minimums.validate_minimum_bindings(bind_searches(rounds[1]), formulations[0], self.store.snapshot()['records'])
        self.assertEqual(caught.exception.code, 'openness_search_stale')
        self.assertEqual(caught.exception.details['search_ids'], sorted(row['id'] for row in rounds[0]))
        completing = []
        for index, payload in enumerate(payloads):
            appended = dict(payload, id='completing-formulation-%d' % index, completes=[
                dict(search_id=searches[index]['id'], closed_gaps=[]) for searches in rounds])
            _, search = self.record_search_payload(appended)
            completing.append(search)
        reduced = bind_searches(completing)
        records = self.store.snapshot()['records']
        before = self.read_workspace()
        minimums.validate_minimum_bindings(reduced, formulations[0], records)
        notices = minimums.list_minimum_notices(reduced, records, self.artifacts)
        self.assertEqual(self.read_workspace(), before)
        self.assertEqual(len(reduced['searches']), 6)
        self.assertEqual(len(reduced['duplicate_resolutions']), 30)
        self.assertEqual(len(records['literature_search']), 18)
        self.assertEqual({key: records['literature_search'][key] for key in history}, history)
        self.assertEqual({key: digest(records['literature_search'][key]) for key in pins}, pins)
        self.assertEqual(len(notices), 6)
        for index, notice in enumerate(notices):
            self.assertEqual([row['search_digest'] for row in notice['completes']],
                             [pins[searches[index]['id']] for searches in rounds])
            self.assertTrue(all(row['not_returned'] == [] for row in notice['completes']))

    def test_hits_per_query_refusal_reports_all_four_limit_origins_and_policy(self):
        from research_harness import depth as depth_module, lineage
        from research_harness.principles import initialize_research

        rev = self.store.snapshot()['revision']
        initialize_research(self.store, {'profile': 'research', 'target': None, 'preparation_policy': lineage.LINEAGE},
                            expected_revision=rev, request_id='enable-lineage-policy')
        rows = [dict(id='https://openalex.org/W%d' % (900 + i),
                     title='Limit origin work %d' % i, type='article')
                for i in range(lineage.HITS_PER_QUERY + 1)]
        base_payload = self.build_material_payload(
            question='Limit origin question.', rows=rows, per_page=max(100, len(rows)),
            query='limit origin query', captured_at='2026-09-09T12:00:00Z')
        small_rows = rows[:3]
        small_payload = self.build_material_payload(
            question='Small limit origin question.', rows=small_rows, per_page=10,
            query='small origin query', captured_at='2026-09-09T12:05:00Z')

        with self.subTest(origin='default'):
            with self.assertRaises(ResearchError) as caught:
                self.record_search_payload(dict(base_payload, id='origin-default'))
            self.assertEqual(caught.exception.code, 'invalid_search')
            self.assertEqual(caught.exception.details['limit_source'], 'default')
            self.assertEqual(caught.exception.details['limit'], lineage.HITS_PER_QUERY)
            self.assertEqual(caught.exception.details['found'], len(rows))
            self.assertEqual(caught.exception.details['policy'], lineage.LINEAGE)
            self.assertIn('from default, under preparation policy ' + lineage.LINEAGE, caught.exception.message)

        with self.subTest(origin='payload'):
            with self.assertRaises(ResearchError) as caught:
                self.record_search_payload(dict(small_payload, id='origin-payload', hits_per_query=2))
            self.assertEqual(caught.exception.details['limit_source'], 'payload')
            self.assertEqual(caught.exception.details['limit'], 2)
            self.assertEqual(caught.exception.details['policy'], lineage.LINEAGE)
            self.assertIn('from payload, under preparation policy ' + lineage.LINEAGE, caught.exception.message)

        with self.subTest(origin='payload.depth'):
            with self.assertRaises(ResearchError) as caught:
                self.record_search_payload(dict(small_payload, id='origin-nested', depth={'hits_per_query': 2}))
            self.assertEqual(caught.exception.details['limit_source'], 'payload.depth')
            self.assertEqual(caught.exception.details['limit'], 2)
            self.assertEqual(caught.exception.details['policy'], lineage.LINEAGE)
            self.assertIn('from payload.depth, under preparation policy ' + lineage.LINEAGE, caught.exception.message)

        with self.subTest(origin='depth_plan'):
            rev = self.store.snapshot()['revision']
            depth_module.record_depth(
                self.store,
                {'id': 'plan-tight', 'values': {'hits_per_query': 2}, 'reason': 'tight bound test'},
                expected_revision=rev, request_id='plan-tight-req')
            with self.assertRaises(ResearchError) as caught:
                self.record_search_payload(dict(small_payload, id='origin-plan'))
            self.assertEqual(caught.exception.details['limit_source'], 'depth_plan')
            self.assertEqual(caught.exception.details['limit'], 2)
            self.assertEqual(caught.exception.details['policy'], lineage.LINEAGE)
            self.assertIn('from depth_plan, under preparation policy ' + lineage.LINEAGE, caught.exception.message)
