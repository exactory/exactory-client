"""PRF-1 fixed-output, authentication, lifetime and paired timing controls."""

from __future__ import annotations

import json
from pathlib import Path
import tempfile
import time
import unittest
from contextlib import ExitStack, nullcontext
from unittest.mock import patch

from research_harness import review_field_classes as fields
from research_harness import review_state_evaluation as states
from research_harness.artifacts import ArtifactStore
from research_harness.errors import ResearchError
from research_harness.evaluation import Evaluation
from research_harness.storage import Store, read_filtered_records
from test_review_route_capacity import build_route


def output_bytes(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode('utf-8')


def naive_declared(table, path):
    if not path:
        return None
    for name, row in table.items():
        components = name.split('.')
        if len(components) == len(path) and all(expected == '*' or expected == str(actual)
                                              for expected, actual in zip(components, path)):
            return row
    return None


def naive_inherited(table, path):
    for length in range(len(path), 0, -1):
        row = naive_declared(table, path[:length])
        if row is not None:
            return row
    return None


def naive_matching():
    stack = ExitStack()
    stack.enter_context(patch.object(fields, '_compile_declarations', side_effect=lambda table: table, create=True))
    stack.enter_context(patch.object(fields, '_find_declared_row', naive_declared))
    stack.enter_context(patch.object(fields, '_find_inherited_row', naive_inherited))
    return stack


def growing_fixture(count):
    table = {'protocol': {'class': 'fixed', 'characters': 512},
             'items': {'class': 'fixed', 'characters': 16000}}
    for index in range(count):
        table['items.*.value' + str(index)] = {'class': 'fixed', 'characters': 256}
    packet = {'protocol': 'prf1', 'items': [{'value' + str(index): {'text': 'value ' + str(index)}}
                                        for index in range(count)]}
    return table, packet


class CompiledMatchingTests(unittest.TestCase):
    def test_overlap_order_nearest_ancestor_and_integer_components(self):
        broad = {'class': 'collection', 'characters': 256, 'unit_rule': 'each_entry'}
        exact = {'class': 'body', 'characters': 12}
        for rows in ([('items.*.value', broad), ('items.0.value', exact)],
                     [('items.0.value', exact), ('items.*.value', broad)]):
            table = dict([('items', {'class': 'fixed', 'characters': 2000})] + rows)
            compiled = fields._compile_declarations(table)
            for path in ((), ('items',), ('items', 0), ('items', 0, 'value'),
                         ('items', '0', 'value'), ('items', 1, 'value', 'nested'),
                         ('items', '*', 'value'), ('absent',)):
                with self.subTest(rows=rows, path=path):
                    self.assertEqual(fields._find_declared_row(compiled, path), naive_declared(table, path))
                    self.assertEqual(fields._find_inherited_row(compiled, path), naive_inherited(table, path))
            self.assertEqual(fields._find_declared_row(compiled, ('items', 0, 'value')), rows[0][1])

    def test_compilation_and_returned_rows_are_immutable_snapshots(self):
        table = {'a': {'class': 'fixed', 'characters': 10, 'metadata': ['original']}}
        compiled = fields._compile_declarations(table)
        table['a']['metadata'].clear()
        first = fields._find_declared_row(compiled, ('a',))
        first['metadata'].clear()
        compiled['a']['metadata'].clear()
        self.assertEqual(fields._find_inherited_row(compiled, ('a', 'child'))['metadata'], ['original'])
        with self.assertRaises((AttributeError, TypeError)):
            compiled['a'] = {}
        with self.assertRaises((AttributeError, TypeError)):
            compiled._trie = {}
        self.assertIs(fields._compile_declarations(compiled), compiled)

    def test_all_installed_declarations_match_the_naive_rules(self):
        for role, forms in fields.FIELD_CLASSES.items():
            for form, table in forms.items():
                compiled = fields._compile_declarations(table)
                for name in table:
                    path = tuple(7 if part == '*' else part for part in name.split('.'))
                    for candidate in (path, path + ('nested',), path + (0, 'leaf')):
                        with self.subTest(role=role, form=form, path=candidate):
                            self.assertEqual(fields._find_declared_row(compiled, candidate), naive_declared(table, candidate))
                            self.assertEqual(fields._find_inherited_row(compiled, candidate), naive_inherited(table, candidate))

    def test_table_replacement_mutation_and_reordering_are_seen_by_next_operation(self):
        route = build_route()
        table = {'protocol': {'class': 'fixed', 'characters': 512},
                 'items': {'class': 'fixed', 'characters': 2000},
                 'items.*.value': {'class': 'body', 'characters': 10},
                 'items.0.value': {'class': 'reference', 'characters': 256}}
        registry = {'prf1': table}
        packet = {'protocol': 'prf1', 'items': [{'value': 'original'}]}
        with patch.dict(fields.FIELD_CLASSES, {'prf1': registry}):
            first = fields.classify_packet(route, 'prf1', packet)
            table['items.*.value']['class'] = 'carried'
            second = fields.classify_packet(route, 'prf1', packet)
            registry['prf1'] = dict(reversed(list(table.items())))
            third = fields.classify_packet(route, 'prf1', packet)
        path = ('items', 0, 'value')
        self.assertEqual([next(row['row']['class'] for row in value['fields'] if row['path'] == path)
                          for value in (first, second, third)], ['body', 'carried', 'reference'])

    def test_fixed_classification_bytes_and_refusal_precedence(self):
        route = build_route()
        table = {'protocol': {'class': 'fixed', 'characters': 512},
                 'items': {'class': 'fixed', 'characters': 2000},
                 'items.*.value': {'class': 'body', 'characters': 10}}
        packet = {'protocol': 'prf1', 'items': [{'value': 'original'}]}
        with patch.dict(fields.FIELD_CLASSES, {'prf1': {'prf1': table}}):
            result = fields.classify_packet(route, 'prf1', packet)
            with naive_matching():
                expected = fields.classify_packet(route, 'prf1', packet)
            self.assertEqual(output_bytes(result), output_bytes(expected))
            self.assertEqual([row['path'] for row in result['fields']], [
                ('items',), ('items', 0), ('items', 0, 'value'), ('protocol',)])
            self.assertEqual([row['travel'] for row in result['fields']], ['frame', 'frame', 'unit', 'frame'])
            self.assertEqual(result['units'], [dict(handle='f-50030ac98214c3cc92b6ffddf25a2a29adec260c67ff3b4d450091a9a108df1a', kind='body',
                characters=12, sha256='4d60935329041e3d1b4fe23e4176dd769a0bedf3788f0c853b1da9ca5cf149a5')])
            for classify in (False, True):
                with naive_matching() if not classify else nullcontext():
                    with self.assertRaises(ResearchError) as caught:
                        fields.classify_packet(route, 'prf1', dict(packet, aaa='first', zzz='last'))
                    self.assertEqual(caught.exception.code, 'review_input_unreadable')
                    self.assertEqual(caught.exception.details, {'role': 'prf1', 'form': 'prf1', 'field': 'aaa'})

    def test_growing_fixture_timings(self):
        route = build_route()
        for count in (32, 128, 512):
            table, packet = growing_fixture(count)
            with patch.dict(fields.FIELD_CLASSES, {'prf1': {'prf1': table}}):
                timings = {}
                results = {}
                for name in ('naive', 'compiled'):
                    wall, cpu = time.perf_counter(), time.process_time()
                    if name == 'naive':
                        with naive_matching():
                            results[name] = fields.classify_packet(route, 'prf1', packet)
                    else:
                        results[name] = fields.classify_packet(route, 'prf1', packet)
                    timings[name] = {'wall_seconds': time.perf_counter() - wall,
                                     'cpu_seconds': time.process_time() - cpu}
                self.assertEqual(output_bytes(results['compiled']), output_bytes(results['naive']))
                print('PRF1_MATCH_TIMING ' + json.dumps({'count': count, **timings}, sort_keys=True), flush=True)


class AuthenticatedReuseTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.artifacts = ArtifactStore(Path(directory.name))
        self.records = {}
        self.evaluation = Evaluation(self.records, self.artifacts, retention_budget_bytes=100000)
        self.reference = self.artifacts.put(b'{"values":["original"]}', 'application/json')
        self.calls = []

    def derive(self):
        self.calls.append('derive')
        return self.evaluation.read_json(self.reference)

    def value(self, key='same'):
        return self.evaluation.authenticated_value(key, self.derive)

    def evict_artifact_values(self):
        for index in range(2):
            reference = self.artifacts.put(bytes([index]) * 80000, 'application/octet-stream')
            self.evaluation.read(reference)
        self.assertGreater(self.evaluation.retention_report()['request_entries'], 0)
        self.assertLessEqual(self.evaluation.retention_report()['optional_bytes'], 100000)

    def test_distinct_and_repeated_derivations_are_isolated(self):
        first = self.value()
        first['values'].clear()
        self.assertEqual(self.value(), {'values': ['original']})
        self.value('different')
        self.assertEqual(self.calls, ['derive', 'derive'])
        self.assertEqual(self.evaluation.counters['artifacts_verified'], 1)

    def test_new_views_and_evaluations_do_not_share_derivations(self):
        self.value()
        for evaluation in (Evaluation(self.records, self.artifacts), Evaluation.of({}, self.evaluation),
                           Evaluation(self.records, self.evaluation)):
            self.assertEqual(evaluation.authenticated_value('same', self.derive), {'values': ['original']})
        self.assertEqual(len(self.calls), 4)

    def test_failed_derivation_releases_collectors_and_does_not_cache(self):
        def fail():
            self.evaluation.read_json(self.reference)
            raise ResearchError('artifact_corrupt', 'Preserve the native failure.')
        with self.assertRaises(ResearchError):
            self.evaluation.authenticated_value('same', fail)
        self.assertEqual(self.value(), {'values': ['original']})
        self.assertFalse(self.evaluation._derivation_reads)

    def test_failed_derivations_clear_every_joined_arena_before_scope_exit(self):
        for entry in ('authenticated_value', 'once', 'reuse_value', 'request_once', 'compute_once_in_root'):
            with self.subTest(entry=entry), states.runtime_scope(self.records, self.evaluation):
                child = Evaluation({}, self.artifacts, retention_budget_bytes=20000)
                failure = ResearchError('artifact_corrupt', 'Preserve the native failure.')

                def fail():
                    self.evaluation.read_json(self.reference)
                    child.read_json(self.reference)
                    raise failure

                with self.assertRaises(ResearchError) as caught:
                    getattr(self.evaluation, entry)('failed', fail)
                self.assertIs(caught.exception, failure)
                for view in (self.evaluation, child):
                    report = view.retention_report()
                    self.assertEqual(report['optional_entries'], 0)
                    self.assertEqual(report['optional_bytes'], 0)
                    self.assertEqual(report['request_bytes'], 0)
                    self.assertFalse(view._derivation_reads)

    def test_failed_derivations_force_the_next_derivation_to_reread_artifacts(self):
        path = self.artifacts.root / self.reference['path']
        original = path.read_bytes()
        path.chmod(0o600)
        for entry in ('authenticated_value', 'once', 'reuse_value', 'request_once', 'compute_once_in_root'):
            with self.subTest(entry=entry), states.runtime_scope(self.records, self.evaluation):
                def fail():
                    self.evaluation.read_json(self.reference)
                    raise ResearchError('artifact_corrupt', 'Preserve the native failure.')

                with self.assertRaises(ResearchError):
                    getattr(self.evaluation, entry)('failed', fail)
                path.write_bytes(b'corrupt')
                try:
                    with self.assertRaises(ResearchError) as caught:
                        self.value('after-failure')
                    self.assertEqual(caught.exception.code, 'artifact_corrupt')
                finally:
                    path.write_bytes(original)

    def test_failed_replay_and_fallback_exception_clear_joined_intermediates(self):
        child = Evaluation({}, self.artifacts, retention_budget_bytes=20000)
        intermediate = self.artifacts.put(b'{"intermediate":true}', 'application/json')

        def derive():
            child.read_json(intermediate)
            return self.evaluation.read_json(self.reference)

        with states.runtime_scope(self.records, self.evaluation):
            self.evaluation.authenticated_value('same', derive)
            self.evict_artifact_values()
            path = self.artifacts.root / self.reference['path']
            path.chmod(0o600)
            path.write_bytes(b'corrupt')
            with self.assertRaises(ResearchError) as caught:
                self.evaluation.authenticated_value('same', derive)
            self.assertEqual(caught.exception.code, 'artifact_corrupt')
            for view in (self.evaluation, child):
                self.assertEqual(view.retention_report()['optional_entries'], 0)
                self.assertEqual(view.retention_report()['optional_bytes'], 0)

    def test_evicted_artifact_is_reauthenticated_before_reuse(self):
        self.value()
        self.evict_artifact_values()
        path = self.artifacts.root / self.reference['path']
        path.chmod(0o600)
        path.write_bytes(b'{"values":["tampered"]}')
        with self.assertRaises(ResearchError) as caught:
            self.value()
        self.assertEqual(caught.exception.code, 'artifact_corrupt')

    def test_warm_parse_and_nested_derivation_dependencies_are_preserved(self):
        self.evaluation.read_json(self.reference)
        def outer():
            return self.evaluation.authenticated_value('inner', self.derive)
        self.evaluation.authenticated_value('outer', outer)
        self.evict_artifact_values()
        path = self.artifacts.root / self.reference['path']
        path.chmod(0o600)
        path.write_bytes(b'corrupt')
        with self.assertRaises(ResearchError):
            self.evaluation.authenticated_value('outer', outer)

    def test_warm_intermediate_dependencies_are_replayed_after_artifact_eviction(self):
        for intermediate in ('once', 'reuse_value'):
            with self.subTest(intermediate=intermediate):
                evaluation = Evaluation({}, self.artifacts, retention_budget_bytes=100000)
                def cached():
                    compute = lambda: evaluation.read_json(self.reference)
                    if intermediate == 'once':
                        return evaluation.once('intermediate', compute)
                    return evaluation.reuse_value('intermediate', compute, protected=True)
                # The intermediate is already warm before the authenticated
                # collector starts, as session binding and lineage often are.
                cached()
                self.assertEqual(evaluation.authenticated_value('outer', cached), {'values': ['original']})
                for index in range(2):
                    evaluation.read(self.artifacts.put(bytes([index]) * 80000, 'application/octet-stream'))
                path = self.artifacts.root / self.reference['path']
                original = path.read_bytes()
                path.chmod(0o600)
                path.write_bytes(b'corrupt')
                try:
                    with self.assertRaises(ResearchError) as caught:
                        evaluation.authenticated_value('outer', cached)
                    self.assertEqual(caught.exception.code, 'artifact_corrupt')
                finally:
                    path.write_bytes(original)

    def test_tampering_before_first_outer_derivation_keeps_native_failure(self):
        def cached():
            return self.evaluation.reuse_value('intermediate', self.derive, protected=True)
        cached()
        self.evict_artifact_values()
        path = self.artifacts.root / self.reference['path']
        path.chmod(0o600)
        path.write_bytes(b'corrupt')
        with self.assertRaises(ResearchError) as caught:
            self.evaluation.authenticated_value('new-outer', cached)
        self.assertEqual(caught.exception.code, 'artifact_corrupt')

    def test_untracked_validation_marker_cannot_skip_native_authentication(self):
        marker = ('lineage_checked', self.evaluation._namespace, 'fixture', 'leaf')
        self.evaluation._retain_once(marker, lambda: True)
        def derive():
            if self.evaluation._retain_once(marker, None):
                return {'ready': True}
            self.evaluation.read_json(self.reference)
            return {'ready': True}
        path = self.artifacts.root / self.reference['path']
        path.chmod(0o600)
        path.write_bytes(b'corrupt')
        with self.assertRaises(ResearchError):
            self.evaluation.authenticated_value('new-outer', derive)

    def test_nested_independent_and_different_budget_reads_remain_dependencies(self):
        for child in (Evaluation({}, self.evaluation, retention_budget_bytes=0),
                      Evaluation({}, self.artifacts, retention_budget_bytes=100000)):
            with self.subTest(child=child):
                def derive():
                    return child.reuse_value('intermediate', lambda: child.read_json(self.reference), protected=True)
                evaluation = Evaluation({}, self.artifacts, retention_budget_bytes=100000)
                evaluation.authenticated_value('outer', derive)
                for index in range(2):
                    evaluation.read(self.artifacts.put(bytes([index]) * 80000, 'application/octet-stream'))
                path = self.artifacts.root / self.reference['path']
                original = path.read_bytes()
                path.chmod(0o600)
                path.write_bytes(b'corrupt')
                try:
                    # Drop a separately owned child's optional bytes too. Its
                    # authenticated parent must still know the descriptor.
                    for index in range(2):
                        child.read(self.artifacts.put(bytes([index]) * 80000, 'application/octet-stream'))
                    with self.assertRaises(ResearchError):
                        evaluation.authenticated_value('outer', derive)
                finally:
                    path.write_bytes(original)

    def test_new_scope_clears_prewarmed_different_budget_views(self):
        child = Evaluation(self.records, self.evaluation, retention_budget_bytes=20000)
        calls = []
        def derive():
            calls.append(True)
            return {'ready': True}
        child.authenticated_value('same', derive)
        with states.runtime_scope(self.records, self.evaluation):
            child.authenticated_value('same', derive)
        self.assertEqual(calls, [True, True])
        self.assertEqual(child.retention_report()['optional_bytes'], 0)

    def test_descriptor_changes_do_not_hit_the_original_derivation(self):
        self.value()
        original = self.reference
        for field, value in (('path', '../outside'), ('size', True), ('sha256', 'invalid'), ('media_type', [])):
            self.reference = dict(original, **{field: value})
            with self.subTest(field=field), self.assertRaises(ResearchError):
                self.evaluation.authenticated_value(('descriptor', field), self.derive)
        self.reference = original

    def test_zero_budget_and_eviction_recompute_within_the_budget(self):
        for budget in (0, 4000):
            evaluation = Evaluation({}, self.artifacts, retention_budget_bytes=budget)
            calls = []
            def derive():
                calls.append(True)
                return {'value': ['original']}
            evaluation.authenticated_value('same', derive)
            for index in range(10):
                evaluation.authenticated_value(index, derive)
            evaluation.authenticated_value('same', derive)
            self.assertEqual(len(calls), 12)
            self.assertLessEqual(evaluation.retention_report()['optional_bytes'], budget)

    def test_runtime_scope_ends_reuse_even_when_the_evaluation_is_reused(self):
        with states.runtime_scope(self.records, self.evaluation):
            self.value()
            self.value()
        with states.runtime_scope(self.records, self.evaluation):
            self.value()
        self.assertEqual(len(self.calls), 2)
        self.assertEqual(self.evaluation.retention_report()['optional_bytes'], 0)

    def test_failed_scope_releases_all_retained_results(self):
        with self.assertRaises(ResearchError):
            with states.runtime_scope(self.records, self.evaluation):
                self.value()
                raise ResearchError('test_failure', 'A failed preparation releases the arena.')
        self.assertEqual(self.evaluation.retention_report()['optional_bytes'], 0)
        self.assertFalse(self.evaluation._derivation_reads)

    def test_state_dependency_failure_runs_native_refusals_in_original_order(self):
        def compute(records, evaluation, identifier):
            try:
                value = evaluation.read_json(self.reference)
                return {'ready': True, 'output': value, 'obligations': []}
            except ResearchError as error:
                return {'ready': False, 'output': None, 'obligations': [error.code, 'later_check']}
        self.assertTrue(states.evaluate_state(self.records, self.evaluation, 'assignment', 'leaf', compute)['ready'])
        self.evict_artifact_values()
        path = self.artifacts.root / self.reference['path']
        path.chmod(0o600)
        path.write_bytes(b'corrupt')
        state = states.evaluate_state(self.records, self.evaluation, 'assignment', 'leaf', compute)
        self.assertEqual(state, {'ready': False, 'output': None, 'obligations': ['artifact_corrupt', 'later_check']})

    def test_refused_fallback_is_not_retained_and_repair_is_visible_in_same_scope(self):
        intermediate = self.artifacts.put(b'{"intermediate":true}', 'application/json')

        def compute(records, evaluation, identifier):
            evaluation.read_json(intermediate)
            try:
                value = evaluation.read_json(self.reference)
                return {'ready': True, 'output': value, 'obligations': []}
            except ResearchError as error:
                return {'ready': False, 'output': None, 'obligations': [error.code, 'later_check']}

        def state():
            return states.evaluate_state(self.records, self.evaluation, 'assignment', 'leaf', compute)

        with states.runtime_scope(self.records, self.evaluation):
            self.assertTrue(state()['ready'])
            self.evict_artifact_values()
            path = self.artifacts.root / self.reference['path']
            original = path.read_bytes()
            path.chmod(0o600)
            path.write_bytes(b'corrupt')
            self.assertEqual(state(), {'ready': False, 'output': None,
                                      'obligations': ['artifact_corrupt', 'later_check']})
            with self.subTest(phase='before-repair'):
                report = self.evaluation.retention_report()
                self.assertEqual(report['optional_entries'], 0)
                self.assertEqual(report['optional_bytes'], 0)
            path.write_bytes(original)
            uncached = compute(self.records, Evaluation(self.records, self.artifacts,
                                                       retention_budget_bytes=0), 'leaf')
            self.assertEqual(uncached, {'ready': True, 'output': {'values': ['original']}, 'obligations': []})
            self.assertEqual(state(), uncached)

    def test_failed_replay_preserves_an_earlier_native_refusal(self):
        earlier_refusal = []

        def compute():
            if earlier_refusal:
                raise ResearchError('native_first', 'This check precedes artifact authentication.')
            return self.evaluation.read_json(self.reference)

        with states.runtime_scope(self.records, self.evaluation):
            self.evaluation.authenticated_value('same', compute)
            self.evict_artifact_values()
            path = self.artifacts.root / self.reference['path']
            path.chmod(0o600)
            path.write_bytes(b'corrupt')
            earlier_refusal.append(True)
            with self.assertRaises(ResearchError) as caught:
                self.evaluation.authenticated_value('same', compute)
            self.assertEqual(caught.exception.code, 'native_first')

    def test_cycle_guard_precedes_a_warm_state_hit(self):
        def compute(records, evaluation, identifier):
            return {'ready': True}
        states.evaluate_state(self.records, self.evaluation, 'assignment', 'leaf', compute)
        self.evaluation._active_states.add(('assignment', 'leaf'))
        with self.assertRaises(ResearchError) as caught:
            states.evaluate_state(self.records, self.evaluation, 'assignment', 'leaf', compute)
        self.assertEqual(caught.exception.code, 'review_context_repair_mismatch')
        self.evaluation._active_states.clear()

    def test_runtime_drift_and_retry_recompute(self):
        version = [1]
        with patch.object(states, '_runtime_fingerprint', side_effect=lambda *args: version[0]):
            with self.assertRaises(ResearchError) as caught:
                with states.runtime_scope(self.records, self.evaluation):
                    self.value()
                    version[0] += 1
            self.assertEqual(caught.exception.code, 'review_runtime_changed')
            with states.runtime_scope(self.records, self.evaluation):
                self.value()
        self.assertEqual(len(self.calls), 2)

    def test_failed_planning_view_drops_prospective_artifacts_and_results(self):
        with self.assertRaises(ResearchError):
            with self.evaluation.planning_view() as preview:
                with states.runtime_scope(preview.records, preview):
                    reference = preview.put(b'prospective bytes', 'text/plain')
                    self.assertEqual(preview.authenticated_value('plan', lambda: preview.read(reference)), b'prospective bytes')
                    raise ResearchError('test_failure', 'Discard a failed preparation.')
        self.assertEqual(self.evaluation.retention_report()['optional_bytes'], 0)
        self.assertEqual(self.evaluation.retention_report()['planning_live_bytes'], 0)
        with self.assertRaises(ResearchError):
            self.evaluation.read(reference)

    def test_historical_and_prospective_views_keep_separate_derivations(self):
        store = Store(self.artifacts.root / 'records', create=True)
        for generation in (1, 2):
            def put_generation(tx):
                if generation == 1:
                    tx.put('configuration', 'research', {'profile': 'research'})
                    tx.put('workspace', 'study', {'stage': 'evaluate'})
                tx.put('task', 'one', {'generation': generation})
            store.mutate('fixture', {}, put_generation,
                         expected_revision=generation - 1, request_id=str(generation))
        evaluation = Evaluation(store.snapshot()['records'], self.artifacts)
        old, current = evaluation.read_snapshot(1), evaluation.read_snapshot(2)
        prospective = Evaluation.of(dict(evaluation.records, task={'one': {'generation': 3}}), evaluation)
        calls = []
        for view, expected in ((old, 1), (current, 2), (prospective, 3), (old, 1), (current, 2)):
            def derive():
                calls.append(expected)
                return view.records['task']['one']
            self.assertEqual(view.authenticated_value('same', derive), {'generation': expected})
        self.assertEqual(calls, [1, 2, 3])

    def test_scoped_dependencies_stay_bound_and_hits_are_never_commit_proofs(self):
        store = Store(self.artifacts.root / 'records', create=True)
        store.mutate('fixture', {}, lambda tx: tx.put('task', 'one', {'generation': 1}),
                     expected_revision=0, request_id='first')
        preparation = store._read_scoped_preparation()
        evaluation = Evaluation(preparation.records, self.artifacts)
        calls = []
        def derive():
            calls.append(True)
            row = evaluation.records['task']['one']
            self.assertNotIn('absent', evaluation.records.get('task', {}))
            self.assertEqual(list(evaluation.records.get('pending', {})), [])
            self.assertEqual(read_filtered_records(evaluation.records, 'review_attempt', assignment_id='one'), {})
            return row
        self.assertEqual(evaluation.authenticated_value('same', derive), {'generation': 1})
        self.assertEqual(evaluation.authenticated_value('same', derive), {'generation': 1})
        self.assertEqual(calls, [True])
        proof = preparation.release_proof()
        self.assertEqual({(kind, key) for kind, key, _ in proof.reads}, {('task', 'one'), ('task', 'absent')})
        self.assertIn(('pending', ()), proof.memberships)
        self.assertEqual(len(proof.filtered_memberships), 1)
        with self.assertRaises(ResearchError) as closed:
            evaluation.authenticated_value('same', derive)
        self.assertEqual(closed.exception.code, 'invalid_preparation')
        store.mutate('fixture', {}, lambda tx: tx.put('task', 'one', {'generation': 2}),
                     expected_revision=1, request_id='second')
        with self.assertRaises(ResearchError) as stale:
            store.mutate_scoped('accept', {}, lambda tx, revision: None, request_id='accept', _preparation=proof)
        self.assertEqual(stale.exception.code, 'review_task_dependency_changed')


if __name__ == '__main__':
    unittest.main()
