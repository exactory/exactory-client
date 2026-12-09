"""Focused selections of the original test_continuity_guard_forms tests."""
from __future__ import annotations

import test_continuity_guard_forms as fixtures
from test_continuity_guard_forms import (
    forms,
    patch,
    stop_classes,
    unittest,
)


class ControllerObjectiveStopTests(fixtures.ControllerObjectiveStopTests):
    def test_math_v2_native_without_a_controller_directory_stops_with_the_status_step(self):
        """A math v2 native whose root is no controller directory: the plan after the approved final asks the
        controller for the recording, finds no objective, and stops with the registry row and its status step. The
        store takes that step, and the plan stays the same stop."""
        from research_harness import cli, openness_reading as reading
        from test_openness_reading_math_v2 import MathV2RecoveryTests

        case = forms.prepare_unit_fixture(self, MathV2RecoveryTests,
                                          'test_reading_at_output_limit_is_replaced_at_next_lower_level')
        native = case.build_math_packet()
        case.assign('math-1', native)
        form = forms.FormTurn('math-v2', 'reading', case, case, 'math-1')
        while reading.find_stage(form.packet()) == 'reading':
            case.invoke(form.head, form.answer())
            following = 'math-%d' % (len(form.records()['review_assignment']) + 1)
            case.assign(following, native, prior=form.head)
            form.head = following
        self.assertEqual(reading.find_stage(form.packet()), 'final')
        case.invoke(form.head, form.answer())
        plan = form.plan()
        self.assertEqual((plan['state'], plan['code'], plan['details']['step']['command']),
                         ('stop', 'native_review_objective_unavailable', 'status'))
        self.assertEqual(stop_classes.classify_stop(plan['code']), 'decision')
        revision = case.store.revision
        cli.status_report(case.store)
        self.assertEqual(case.store.revision, revision)
        self.assertEqual(form.plan(), plan)


class FifthRoundTests(fixtures.FifthRoundTests):
    def test_corrupt_existing_request_is_refused_before_reservation(self):
        from research_harness.errors import ResearchError
        from strategy_fixtures import StrategyCase

        case = forms.prepare_unit_fixture(self, StrategyCase, 'runTest')
        case.route()
        case.mutate(forms.protocol.record_assignment, dict(id='first', route_id='route', dossier_id=None,
            role='standalone', reviewer_id='reader', author_id='author', context={'artifact_refs': [case.evidence]}))
        form = forms.FormTurn('standalone', 'first', case, case, 'first')
        healthy = form.plan()
        request = forms.protocol.build_assignment_request(form.records(), case.artifacts, form.assignment())
        reference = forms.protocol._put_json(case.artifacts, request)
        self.assertEqual(form.plan(), healthy)
        path = case.root / reference['path']
        path.chmod(0o600)
        bad = b'X' * reference['size']
        path.write_bytes(bad)
        revision = case.store.revision
        with patch.object(forms.protocol.transport, 'send_request') as send:
            blocked = form.plan()
            with self.assertRaises(ResearchError) as refused:
                forms.matrix.execute(case, 'review-run', healthy['payload'])
            self.assertEqual(refused.exception.code, 'artifact_corrupt')
            self.assertEqual((blocked['state'], blocked.get('code')), ('stop', refused.exception.code))
            self.assertEqual(blocked['details']['message'], refused.exception.message)
            send.assert_not_called()
        self.assertEqual(case.store.revision, revision)
        self.assertEqual(path.read_bytes(), bad)

    def test_full_status_limits_assignment_reads_at_eight_and_thirty_two_heads(self):
        from statistics import median
        from time import monotonic, process_time
        from research_harness import cli, review_continuation
        from strategy_fixtures import StrategyCase

        class CountedAssignments(dict):
            rows = 0

            def items(self):
                for key, value in super().items():
                    self.rows += 1
                    yield key, value

            def values(self):
                for _, value in self.items():
                    yield value

        case = forms.prepare_unit_fixture(self, StrategyCase, 'runTest')
        case.route()
        snapshot = case.store.snapshot
        plan_next = review_continuation.plan_next
        for index in range(1, 33):
            case.mutate(forms.protocol.record_assignment, dict(id='head-' + str(index), route_id='route', dossier_id=None,
                role='standalone', reviewer_id='reader-' + str(index), author_id='author',
                context={'artifact_refs': [case.evidence]}))
            if index not in (8, 32):
                continue
            with self.subTest(heads=index):
                counts, walls, cpus = [], [], []
                for _ in range(4):
                    tables, planned = [], []

                    def inspect_snapshot():
                        value = snapshot()
                        table = CountedAssignments(value['records']['review_assignment'])
                        value['records']['review_assignment'] = table
                        tables.append(table)
                        return value

                    def inspect_plan(*args, **kwargs):
                        plan = plan_next(*args, **kwargs)
                        planned.append((plan['head_id'], plan['state']))
                        return plan

                    with patch.object(case.store, 'snapshot', inspect_snapshot), patch.object(
                            review_continuation, 'plan_next', inspect_plan):
                        wall, cpu = monotonic(), process_time()
                        cli.status_report(case.store)
                        walls.append(monotonic() - wall)
                        cpus.append(process_time() - cpu)
                    self.assertEqual(len(tables), 1)
                    self.assertEqual(sorted(planned), sorted(('head-' + str(n), 'run') for n in range(1, index + 1)))
                    counts.append(tables[0].rows)
                print(f'status {index} heads: rows {counts}, median wall {median(walls):.4f} s, CPU {median(cpus):.4f} s')
                self.assertLessEqual(max(counts), {8: 552, 32: 8352}[index])

    def test_planning_arena_releases_peak_derivatives_at_each_head(self):
        from contextlib import nullcontext
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from research_harness.artifacts import ArtifactStore
        from research_harness.errors import ResearchError
        from research_harness.evaluation import Evaluation
        from research_harness.review_state_evaluation import runtime_scope

        with TemporaryDirectory() as folder:
            store = ArtifactStore(Path(folder))
            records = {}
            root = Evaluation(records, store, retention_budget_bytes=8192)
            with runtime_scope(records, root):
                root.once('verified value', lambda: b'v' * 2048)
                for head in range(8):
                    view = root.planning_view()
                    with (view if hasattr(type(view), '__enter__') else nullcontext(view)) as preview:
                        content = bytes([head]) * 131072
                        reference = preview.put(content, 'application/octet-stream')
                        self.assertEqual(preview.read(reference), content)
                        preview.once(('prospective value', head), lambda: b'p' * 4096)
                        self.assertEqual(preview.retention_report()['optional_bytes'],
                                         root.retention_report()['optional_bytes'])
                        self.assertLessEqual(root.retention_report()['optional_bytes'], 8192)
                        with self.assertRaises(ResearchError) as missing:
                            root.read(reference)
                        self.assertEqual(missing.exception.code, 'artifact_missing')
                    with self.assertRaises(ResearchError):
                        preview.read(reference)
                self.assertEqual(root.retention_report()['planning_live_bytes'], 0)
                self.assertEqual(root.retention_report()['planning_peak_bytes'], 131072)
                print('planning peak derivative bytes: 131072')
            fresh = Evaluation({}, store, retention_budget_bytes=8192)
            with self.assertRaises(ResearchError):
                fresh.read(reference)
            self.assertEqual(fresh.retention_report()['planning_peak_bytes'], 0)

    def test_released_problem_reading_forms_plan_and_dispatch_range_assembled_text(self):
        import shutil
        from literature_fixtures import LiteratureCase
        from research_harness import openness_reading, reading, source_links
        from research_harness.errors import ResearchError
        from test_capture_classes import CaptureClassTests
        from test_openness_reading_v7_turns import V7CommandTests
        from test_openness_v6_chain import V6ChainTests

        class V6RangeReview(V6ChainTests):
            # Even when the range capture replaces the first work, the other
            # texts exceed one turn and select the released reading chain.
            text_sizes = (1000, 80000, 80000)

        class V7RangeReview(V7CommandTests):
            text_sizes = (1000,)

        range_case, version, capture = CaptureClassTests.create_capture_case(self, 'http_range_v1')
        source = range_case.store.snapshot()['records']
        bundle = CaptureClassTests.build_bundle(self, range_case, version, capture)
        bundle.update(id='bundle-1', original_sha256=capture['original']['sha256'], sequence=1)
        note = LiteratureCase.full_note(range_case, bundle, 'read-1')
        for selected, fixture in ((openness_reading.PROTOCOL_V6, V6RangeReview),
                                  (openness_reading.PROTOCOL_V7, V7RangeReview)):
            with self.subTest(protocol=selected):
                owner = unittest.TestCase()
                try:
                    case = forms.prepare_unit_fixture(owner, fixture, 'runTest')
                    shutil.copytree(range_case.root / 'research/sources', case.root / 'research/sources', dirs_exist_ok=True)

                    def seed(transaction):
                        for kind in ('work', 'source', 'source_assembly', 'fulltext_unit', 'fulltext_job'):
                            for key, row in source.get(kind, {}).items():
                                transaction.put(kind, key, row)
                        transaction.put('source_bundle', bundle['id'], bundle)
                        transaction.put('reading', note['id'], note)

                    case.store.mutate('fixture.range', {}, seed,
                                      expected_revision=case.store.revision, request_id='range')
                    bound = dict(note, assessment=reading._assess(case.store.snapshot()['records'], case.artifacts, note))
                    case.store.mutate('fixture.assessment', {}, lambda tx: tx.put('reading', bound['id'], bound),
                                      expected_revision=case.store.revision, request_id='range-assessment')
                    native = case.export(assignment_id='p-1')
                    with patch.object(openness_reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (selected,)):
                        assignment = case.assign('p-1', native)
                    self.assertEqual(assignment['prompt']['template_id'], selected + '/reading')
                    form = forms.FormTurn('released', 'reading', case, case, 'p-1')
                    with forms.fork_store(form):
                        plan = form.plan()
                        self.assertEqual((plan['state'], plan['command']), ('run', 'review-run'))
                        packet = case.read_packet('p-1')
                        output = (case.build_v7_answer(packet) if selected == openness_reading.PROTOCOL_V7
                                  else case.build_reading_response(packet, excerpts=[]))
                        with patch.object(forms.protocol.transport, 'send_request',
                                          side_effect=forms.respond_with(output)) as send:
                            receipt = forms.matrix.execute(case, plan['command'], plan['payload'])
                        self.assertEqual(receipt['status'], 'completed')
                        send.assert_called_once()
                    original = capture['original']
                    path = case.root / original['path']
                    path.chmod(0o600)
                    path.write_bytes(b'X' * original['size'])
                    with self.assertRaises(ResearchError) as corrupt:
                        source_links.captured_source(form.records(), case.artifacts, capture['source_id'])
                    self.assertEqual(corrupt.exception.code, 'artifact_corrupt')
                    blocked = form.plan()
                    self.assertIn(blocked['state'], ('stop', 'handoff'))
                    self.assertIn(blocked['code'], stop_classes.STOP_REGISTRY)
                    self.assertTrue({'step', 'decision'} & blocked['details'].keys())
                finally:
                    owner.doCleanups()

    def test_runtime_scope_drift_refuses_public_plan_and_exact_dispatch(self):
        from itertools import cycle
        from research_harness import review_series, review_state_evaluation
        from research_harness.errors import ResearchError

        form = forms.build_turn(self, 'session-v4', 'request')
        healthy = form.plan()
        fingerprint = cycle(('before', 'after'))
        revision = form.case.store.revision
        with patch.object(review_state_evaluation, '_runtime_fingerprint', side_effect=fingerprint), patch.object(
                forms.protocol.transport, 'send_request') as send:
            stopped = form.plan()
            with self.assertRaises(ResearchError) as refused:
                forms.matrix.execute(form.case, 'review-run', healthy['payload'])
            self.assertEqual(refused.exception.code, 'review_runtime_changed')
            self.assertEqual((stopped['state'], stopped.get('code')), ('stop', refused.exception.code))
            self.assertEqual(stopped['details']['message'], refused.exception.message)
            self.assertEqual(stopped['details']['step']['command'], 'review-series')
            self.assertIn(refused.exception.code, review_series.REPLAN_CODES)
            send.assert_not_called()
        self.assertEqual(form.case.store.revision, revision)


class SixthRoundTests(fixtures.SixthRoundTests):
    def test_carried_reading_of_a_released_and_a_math_chain_admits_the_next_chain(self):
        """A healthy earlier chain is carried into the check and the record of a new chain, as release 0.92.0 does;
        a required object that is missing still refuses both."""
        from research_harness import openness_reading, review_protocol
        from research_harness.check_mode import check_mutation
        from research_harness.errors import ResearchError
        from test_openness_reading_math_v2 import MathV2RecoveryTests
        from test_openness_reading_v7_turns import V7CommandTests

        class ReleasedReading(V7CommandTests):
            text_sizes = (1000,)

        class MathReading(MathV2RecoveryTests):
            text_sizes = (1000,)

        for fixture, build, protocol_id in ((ReleasedReading, 'export', openness_reading.PROTOCOL_V7),
                                             (MathReading, 'build_math_packet', openness_reading.MATH_PROTOCOL_V2)):
            with self.subTest(protocol=protocol_id):
                owner = unittest.TestCase()
                try:
                    case = forms.prepare_unit_fixture(owner, fixture, 'runTest')
                    case.assign('earlier', getattr(case, build)(assignment_id='earlier'))
                    case.invoke('earlier', case.build_v7_answer(case.read_packet('earlier')))
                    native = getattr(case, build)(assignment_id='next', name='next-export')
                    payload = dict(id='next', route_id='route', dossier_id=None, role='native_math',
                                   reviewer_id='openness-reviewer', author_id='problem-author',
                                   context={'native_packet': native})

                    def check():
                        return check_mutation(case.store, review_protocol.record_assignment, payload,
                                              expected_revision=case.store.revision, request_id='next',
                                              bounded_payload=payload)

                    def read_folder():
                        return {path: path.read_bytes() for path in (case.root / 'research/sources').rglob('*')
                                if path.is_file()}

                    folder, revision = read_folder(), case.store.revision
                    self.assertEqual([check()['check'] for _ in range(2)], ['accepted', 'accepted'])
                    self.assertEqual((read_folder(), case.store.revision), (folder, revision))
                    required = case.store.snapshot()['records']['review_assignment']['earlier']['packet']
                    path = case.root / required['path']
                    parked = path.with_name('parked')
                    path.rename(parked)
                    try:
                        for admit in (check, lambda: case.assign('next', native)):
                            with self.assertRaises(ResearchError) as missing:
                                admit()
                            self.assertEqual((missing.exception.code, missing.exception.details),
                                             ('artifact_missing', dict(path=required['path'])))
                    finally:
                        parked.rename(path)
                    self.assertEqual(case.store.revision, revision)
                    assignment = case.assign('next', native)
                    self.assertEqual((assignment['prompt']['template_id'], len(assignment['carried_readings']['outputs'])),
                                     (protocol_id + '/reading', 1))
                finally:
                    owner.doCleanups()

    def test_fifth_round_route_fixtures_leave_the_platform_caches_cold(self):
        import platform
        from strategy_fixtures import StrategyCase

        with patch.object(platform, '_platform_cache', {}) as cold, patch.object(platform, '_uname_cache', None):
            fixture = FifthRoundTests('test_corrupt_existing_request_is_refused_before_reservation')
            fixture.setUp()
            try:
                forms.prepare_unit_fixture(fixture, StrategyCase, 'runTest').route()
            finally:
                fixture.doCleanups()
            self.assertEqual((cold, platform._uname_cache), ({}, None))

    def test_nested_plan_evaluations_share_one_arena_and_forget_what_they_staged(self):
        from research_harness import review_continuation
        from research_harness.artifacts import describe_artifact
        from research_harness.errors import ResearchError
        from research_harness.evaluation import Evaluation
        from research_harness.openness_reading_v7 import _PlanningArtifacts

        form = forms.build_turn(self, 'session-v4', 'closing')
        records = form.records()
        root = Evaluation(records, form.case.artifacts, retention_budget_bytes=8192)
        arenas, retain = set(), Evaluation._retain_once

        def observe(evaluation, *args, **kwargs):
            arenas.add(id(evaluation._optional))
            value = retain(evaluation, *args, **kwargs)
            self.assertLessEqual(evaluation._retained_bytes[0], 8192)
            return value

        with patch.object(Evaluation, '_retain_once', observe):
            self.assertEqual(review_continuation.plan_next(records, root, form.head)['state'], 'run')
        self.assertEqual(arenas, {id(root._optional)})
        report = root.retention_report()
        self.assertEqual((report['planning_live_bytes'], root._planning_accounting['entries']), (0, None))

        content = b'b' * 32768
        reference = describe_artifact(content, 'application/octet-stream')
        with self.assertRaises(ResearchError), root.planning_view() as preview:
            nested = _PlanningArtifacts(preview)
            nested.stage_bodies({reference['sha256']: content})
            self.assertEqual(nested.read(reference), content)
            self.assertEqual(root.retention_report()['planning_live_bytes'], len(content))
            inner = Evaluation.of(records, nested)
            self.assertIs(inner._optional, root._optional)
            self.assertIs(inner._runtime_scope, root._runtime_scope)
            for index in range(64):
                inner.once(('planned', index), lambda: b'p' * 512)
            entries = root._planning_accounting['entries']
            self.assertLessEqual(len(entries), len(root._optional) + len(root._requests))
            self.assertLessEqual(root.retention_report()['optional_bytes'], 8192)
            raise ResearchError('review_runtime_changed', 'The plan ends here.')
        self.assertEqual(root.retention_report()['planning_live_bytes'], 0)
        self.assertFalse([key for key in root._optional if isinstance(key, tuple) and inner._namespace in key])

    def test_planning_view_reads_the_store_and_reaches_no_publication(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from research_harness.artifacts import ArtifactStore, _CheckEffectRequired, _StagedArtifacts
        from research_harness.evaluation import Evaluation
        from research_harness.record_check import OfflineArtifacts
        from research_harness.review_staged_protocol import ControllerArtifacts

        def read_folder(root):
            return {path: path.read_bytes() for path in root.rglob('*') if path.is_file()}

        with TemporaryDirectory() as folder:
            root = Path(folder)
            store = ArtifactStore(root)
            stored = store.put(b'stored', 'text/plain')
            for source in (store, _StagedArtifacts(root), ControllerArtifacts(store), OfflineArtifacts(root, [])):
                prepared = source.put(b'prepared', 'text/plain') if isinstance(source, ControllerArtifacts) else None
                for supplied in (source, Evaluation({}, source)):
                    with self.subTest(wrapper=type(source).__name__, evaluated=supplied is not source):
                        before = read_folder(root)
                        with Evaluation({}, supplied).planning_view() as preview:
                            view = preview.store
                            self.assertEqual(view.read(ref=stored), b'stored')
                            view.verify(stored)
                            with view.open_verified(stored) as frozen:
                                self.assertEqual(frozen.stream.read(), b'stored')
                            planned = view.put(b'planned', 'text/plain')
                            self.assertEqual(view.read(planned), b'planned')
                            for name in ('publish', 'put_stream', 'put_file', 'read_digests'):
                                self.assertFalse(hasattr(view, name), name)
                            if isinstance(source, OfflineArtifacts):
                                with self.assertRaises(_CheckEffectRequired):
                                    view.require_external_effect()
                        self.assertEqual(read_folder(root), before)
                if prepared is not None:
                    source.publish()
                    self.assertEqual(store.read(prepared), b'prepared')

    def test_spent_allowance_stops_a_fresh_staged_task_until_a_grant(self):
        import json
        import sys
        from research_harness import review_budget, review_worker
        from research_harness.errors import ResearchError
        import test_review_staged_frontier as frontier
        from test_review_continuation_staged import StagedContinuationTests

        staged = forms.prepare_unit_fixture(self, StagedContinuationTests, 'runTest')
        staged.execute(staged.plan())
        healthy = staged.plan()
        self.assertEqual((healthy['state'], healthy['command']), ('run', 'review-run'))
        charged = review_budget.read_budget_usage(staged.case.read_records())['charged_calls']
        staged.execute(dict(command='review-budget', payload=dict(max_calls=charged, reason='All calls charged.')),
                       request='spent')
        with patch.object(review_worker, 'launch_worker', side_effect=AssertionError('worker')) as worker:
            plans = [staged.plan(), staged.plan()]
            self.assertEqual(plans[0], plans[1])
            blocked = plans[0]
            self.assertEqual((blocked['state'], blocked.get('code')), ('stop', 'review_budget_exhausted'))
            step = blocked['details']['decision']['then'][0]['steps'][0]
            self.assertEqual(step['command'], 'review-budget')
            with self.assertRaises(ResearchError) as refused:
                staged.execute(healthy, request='spent-run')
            self.assertEqual(refused.exception.code, blocked['code'])
            worker.assert_not_called()
        staged.execute(dict(command=step['command'], payload=dict(max_calls=charged + 1, reason='One more call.')),
                       request='grant')
        granted = staged.plan()
        self.assertEqual((granted['state'], granted['command'], granted['payload']),
                         ('run', 'review-run', healthy['payload']))
        output = staged.case.build_review_output('result')
        output['value'].update(objective_adequacy='not_assessed', method_adequacy='not_assessed')
        (staged.case.root / 'scientific.json').write_text(json.dumps(output))
        with patch.object(review_worker, '_entry_command', return_value=[sys.executable, '-c', frontier.WORKER]):
            staged.execute(granted, request='granted-run')
        self.assertEqual(len((staged.case.root / 'calls').read_text().splitlines()), 1)
