"""Driver contention keeps authenticated retries bounded and endings resumable."""

from __future__ import annotations

import copy
import json
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

from research_harness import cli, review_series, stop_classes
from research_harness.errors import ResearchError
from research_harness.storage import Store
import test_review_continuation as fixtures


class Clock:
    def __init__(self):
        self.wall = 0.0
        self.cpu = 0.0
        self.sleeps = []

    def monotonic(self):
        return self.wall

    def process_time(self):
        return self.cpu

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.wall += seconds

    def time_ns(self):
        return time.time_ns()

    def prepare(self, seconds):
        self.wall += seconds
        self.cpu += seconds / 2


class ContentionBoundaryTests(unittest.TestCase):
    """Exercise driver boundaries with an empty store and local preparations."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.store = Store(Path(directory.name), create=True)
        self.clock = Clock()
        self.plan = dict(state='run', command='review-run', head_id='head', chain='session',
                         progress={}, payload=dict(id='run', assignment_id='head'))
        self.driver = dict(assignment_id='head', scope=dict(kind='store'))

    def drive(self, prepare, operate):
        rows = []
        with patch.object(review_series, 'time', self.clock), patch.object(
                review_series, '_read_plan', side_effect=prepare), patch.dict(
                cli.OPERATIONS, {'review-run': operate}), patch.object(
                review_series, 'render_workspace_views', return_value=None):
            code = review_series._run_series(self.store, 'head', self.driver, emit=rows.append)
        return code, rows

    def commit_progress(self):
        revision = self.store.snapshot()['revision']
        self.store.mutate('fixture.progress', {}, lambda tx: tx.put('fixture', 'progress', {}),
                          expected_revision=revision, request_id='progress-' + str(revision))

    def test_deadline_crossed_during_planning_prevents_operation_dispatch(self):
        preparations, operations = [], []

        def prepare(store, head):
            preparations.append(self.clock.wall)
            if len(preparations) == 2:
                self.clock.prepare(601)
            return store.snapshot(), copy.deepcopy(self.plan)

        def operate(store, payload, **identity):
            operations.append(self.clock.wall)
            self.commit_progress()
            raise ResearchError('stale_revision', 'Concurrent writer',
                dict(expected_revision=identity['expected_revision'], revision=store.snapshot()['revision']))

        code, rows = self.drive(prepare, operate)
        self.assertEqual(operations, [0])
        self.assertEqual(code, 3)
        self.assertEqual((rows[-1]['state'], rows[-1]['stop_class']), ('wait', 'waiting'))
        marker = rows[-1]['details']['driver_contention']
        self.assertEqual((marker['attempts'], marker['exhausted_limit']), (1, 'deadline'))
        self.assertEqual(marker['elapsed_wall_seconds'], 601)

    def test_prefetched_conflict_counts_toward_eight_preparations(self):
        conflicts = []

        def prepare(store, head):
            snapshot = store.snapshot()
            if snapshot['revision'] == 0:
                return snapshot, copy.deepcopy(self.plan)
            conflicts.append(self.clock.wall)
            self.clock.prepare(2)
            raise ResearchError('stale_revision', 'Concurrent planning',
                dict(expected_revision=0, revision=snapshot['revision']))

        code, rows = self.drive(prepare, lambda store, payload, **identity: self.commit_progress())
        self.assertEqual(len(conflicts), 8)
        self.assertEqual((code, rows[-1]['state']), (3, 'wait'))
        marker = rows[-1]['details']['driver_contention']
        self.assertEqual((marker['attempts'], marker['exhausted_limit']), (8, 'attempts'))
        self.assertEqual((marker['elapsed_wall_seconds'], marker['elapsed_cpu_seconds']), (16, 8))
        self.assertEqual(rows[0]['command'], 'review-run')
        self.assertEqual(rows[0]['details']['omitted']['next_plan']['code'], 'stale_revision')

    def test_prefetched_conflict_retains_its_preparation_deadline(self):
        preparations = []

        def prepare(store, head):
            preparations.append(self.clock.wall)
            snapshot = store.snapshot()
            if len(preparations) == 1:
                return snapshot, copy.deepcopy(self.plan)
            if len(preparations) == 2:
                self.clock.prepare(601)
                raise ResearchError('review_task_dependency_changed', 'Concurrent planning',
                                    dict(prepared_revision=0, revision=snapshot['revision']))
            return snapshot, dict(self.plan, state='done')

        code, rows = self.drive(prepare, lambda store, payload, **identity: self.commit_progress())
        self.assertEqual(len(preparations), 2)
        self.assertEqual((code, rows[-1]['state']), (3, 'wait'))
        marker = rows[-1]['details']['driver_contention']
        self.assertEqual((marker['attempts'], marker['exhausted_limit']), (1, 'deadline'))
        self.assertEqual((marker['elapsed_wall_seconds'], marker['elapsed_cpu_seconds']), (601, 300.5))
        self.assertEqual(rows[0]['details']['omitted']['next_plan']['code'], 'review_task_dependency_changed')

    def test_prefetched_conflict_recovers_after_emitting_successful_progress(self):
        preparations = []

        def prepare(store, head):
            preparations.append(self.clock.wall)
            snapshot = store.snapshot()
            if len(preparations) == 1:
                return snapshot, copy.deepcopy(self.plan)
            if len(preparations) == 2:
                raise ResearchError('stale_revision', 'Concurrent planning',
                                    dict(expected_revision=0, revision=snapshot['revision']))
            return snapshot, dict(self.plan, state='done')

        code, rows = self.drive(prepare, lambda store, payload, **identity: self.commit_progress())
        self.assertEqual((code, rows[-1]['state']), (0, 'done'))
        self.assertEqual(len(preparations), 3)
        self.assertEqual(rows[0]['command'], 'review-run')
        self.assertEqual(rows[0]['details']['omitted']['next_plan']['code'], 'stale_revision')
        self.assertNotIn('driver_contention', rows[-1]['details'])

    def test_unchanged_contention_polling_does_not_authenticate_history_each_second(self):
        authenticated = []
        snapshot = self.store.snapshot

        def authenticate():
            authenticated.append(self.clock.wall)
            return snapshot()

        def operate(store, payload, **identity):
            raise ResearchError('stale_revision', 'Dependency changed',
                dict(expected_revision=identity['expected_revision'], revision=identity['expected_revision']))

        with patch.object(self.store, 'snapshot', side_effect=authenticate):
            code, rows = self.drive(lambda store, head: (store.snapshot(), copy.deepcopy(self.plan)), operate)
        self.assertEqual(sum(self.clock.sleeps), 600)
        self.assertEqual([wall for wall in authenticated if 0 < wall < 600], [])
        self.assertEqual((code, rows[-1]['state'], rows[-1]['stop_class']), (3, 'wait', 'waiting'))
        self.assertEqual(rows[-1]['details']['driver_contention']['attempts'], 1)

    def test_advisory_revision_change_recovers_with_fresh_authenticated_plan(self):
        operations = []
        sleep = self.clock.sleep

        def prepare(store, head):
            snapshot = store.snapshot()
            return snapshot, dict(self.plan, state='done' if len(operations) == 2 else 'run')

        def operate(store, payload, **identity):
            operations.append(identity['expected_revision'])
            if len(operations) == 1:
                raise ResearchError('stale_revision', 'Dependency changed',
                                    dict(expected_revision=0, revision=0))

        def advance(seconds):
            sleep(seconds)
            if self.clock.wall == 3:
                self.commit_progress()

        self.clock.sleep = advance
        code, rows = self.drive(prepare, operate)
        self.assertEqual((code, rows[-1]['state']), (0, 'done'))
        self.assertEqual(operations, [0, 1])
        self.assertEqual(self.clock.sleeps, [1, 1, 1])

    def test_receipt_readers_use_complete_plan_without_granting_automatic_overrides(self):
        from research_harness.automatic_overrides import record_automatic_override, record_series_stop
        from research_harness.record_check import describe_series_stops, read_ending_files

        variants = [('wait', dict(version=1, exhausted_limit='attempts'), 'waiting'),
                    ('wait', dict(version=1, exhausted_limit='deadline'), 'waiting'),
                    ('wait', None, 'decision'),
                    ('stop', dict(version=1, exhausted_limit='attempts'), 'decision'),
                    ('wait', dict(version=2, exhausted_limit='attempts'), 'decision'),
                    ('wait', dict(version=1, exhausted_limit=None), 'decision')]
        for code in ('stale_revision', 'review_task_dependency_changed'):
            for index, (state, marker, classification) in enumerate(variants):
                with self.subTest(code=code, state=state, marker=marker):
                    head = code + '-' + str(index)
                    details = {} if marker is None else dict(driver_contention=marker)
                    plan = dict(state=state, head_id=head, progress=None, code=code, details=details)
                    retained = record_series_stop(self.store, plan)
                    stored = describe_series_stops(dict(review_series_stop={retained['id']: retained}))
                    with patch.object(review_series, 'ENDING_RECEIPTS_DIRECTORY', '.exactory/series-endings/' + head):
                        review_series._write_ending_file(self.store, plan)
                        workspace = read_ending_files(self.store.root)
                    self.assertEqual((stored[0]['stop_class'], workspace[0]['stop_class']),
                                     (classification, classification))
                    with self.assertRaises(ResearchError) as caught:
                        record_automatic_override(self.store, dict(stop_id=retained['id']),
                            expected_revision=self.store.snapshot()['revision'], request_id='override-' + head)
                    self.assertEqual(caught.exception.code, 'gate_override_stop_class')


class ContentionTests(unittest.TestCase):
    def setUp(self):
        fixture = fixtures.ContinuationTests()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.case = fixture.case
        self.clock = Clock()
        self.original_plan = review_series.plan_next
        self.original_run = cli.OPERATIONS['review-run']

    def drive(self, head='bar-first'):
        rows = []
        with patch.object(review_series, 'time', self.clock):
            code = review_series.run_series(self.case.store, head, emit=rows.append)
        return code, rows

    def concurrent_commit(self):
        revision = self.case.store.snapshot()['revision']
        return self.case.store.mutate('fixture.other_chain', {},
            lambda tx: tx.put('other_chain', str(revision), {}),
            expected_revision=revision, request_id='other-chain-' + str(revision))

    def collide_during_plan(self, count, seconds=0):
        preparations = []

        def plan(records, artifacts, head):
            result = self.original_plan(records, artifacts, head)
            if head == 'bar-first' and result['state'] == 'run':
                preparations.append(result)
                self.clock.prepare(seconds)
                if len(preparations) <= count:
                    self.concurrent_commit()
            return result
        return plan, preparations

    def assert_waiting(self, row, code, attempts, limit):
        self.assertEqual((row['state'], row['stop_class'], row['code']), ('wait', 'waiting', code))
        self.assertEqual(row['error']['code'], code)
        self.assertNotIn('decision', row['details'])
        self.assertEqual(row['details']['step'], dict(command='review-series',
            arguments={'--workspace': str(self.case.store.root), '--assignment': row['head_id']},
            payload={}, chooses=[], prerequisites=[dict(not_before=row['not_before'])]))
        evidence = row['details']['driver_contention']
        self.assertEqual((evidence['version'], evidence['attempts'], evidence['exhausted_limit']),
                         (1, attempts, limit))
        self.assertGreaterEqual(evidence['elapsed_wall_seconds'], 0)
        self.assertGreaterEqual(evidence['elapsed_cpu_seconds'], 0)
        self.assertIn('prepared_revision', evidence)
        self.assertIn('observed_revision', evidence)
        self.assertEqual(row['details']['refused_action']['command'], 'review-run')
        self.assertEqual(row['details']['refused_action']['request_id'], row['request_id'])

    def test_persistent_conflicts_retain_waiting_same_head_and_original_refusal(self):
        plan, preparations = self.collide_during_plan(8)
        with patch.object(review_series, 'plan_next', side_effect=plan), patch(
                'research_harness.review_transport.send_request', side_effect=AssertionError('No reviewer send')):
            code, rows = self.drive()
        self.assertEqual(code, 3)
        self.assertEqual(len(preparations), 8)
        row = rows[-1]
        self.assert_waiting(row, 'stale_revision', 8, 'attempts')
        self.assertGreater(row['details']['driver_contention']['observed_revision'],
                           row['details']['driver_contention']['prepared_revision'])
        retained = self.case.read_records()['review_series_stop'][row['stop_id']]['plan']
        self.assertEqual(retained['stop_class'], 'waiting')
        self.assertEqual(retained['details']['driver_contention'], row['details']['driver_contention'])
        self.assertEqual(retained['error'], row['error'])
        self.assertEqual(stop_classes.classify_stop('stale_revision'), 'decision')
        self.assertEqual(stop_classes.classify_stop('review_task_dependency_changed'), 'decision')

    def test_preparation_time_stops_scheduling_before_eight_attempts(self):
        plan, preparations = self.collide_during_plan(8, seconds=301)
        with patch.object(review_series, 'plan_next', side_effect=plan):
            code, rows = self.drive()
        self.assertEqual(code, 3)
        self.assertEqual(len(preparations), 2)
        self.assert_waiting(rows[-1], 'stale_revision', 1, 'deadline')
        evidence = rows[-1]['details']['driver_contention']
        self.assertEqual((evidence['elapsed_wall_seconds'], evidence['elapsed_cpu_seconds']), (602, 301))

    def test_newer_revision_allows_immediate_fresh_authenticated_plan(self):
        plan, preparations = self.collide_during_plan(3)
        with patch.object(review_series, 'plan_next', side_effect=plan), patch(
                'research_harness.review_transport.send_request',
                return_value=self.case.build_provider_response(self.case.build_review_output('bar'))) as send:
            code, rows = self.drive()
        self.assertEqual((code, rows[-1]['state']), (0, 'done'))
        self.assertEqual(len(preparations), 4)
        self.assertEqual(self.clock.sleeps, [])
        self.assertEqual(send.call_count, 1)
        self.assertEqual(len(self.case.read_records()['value_review']), 1)

    def test_unchanged_revision_waits_with_advisory_reads_until_deadline(self):
        attempts = []
        advisory = self.case.store.read_records

        def refuse(store, payload, **identity):
            attempts.append(identity)
            raise ResearchError('review_task_dependency_changed', 'Dependency changed',
                dict(prepared_revision=identity['expected_revision'], revision=identity['expected_revision'],
                     dependency={'kind': 'review_invocation'}))

        with patch.dict(cli.OPERATIONS, {'review-run': refuse}), patch.object(
                self.case.store, 'read_records', wraps=advisory) as reads, patch.object(
                type(self.case.store), 'revision', new_callable=unittest.mock.PropertyMock,
                side_effect=AssertionError('Do not replay history while polling')):
            code, rows = self.drive()
        self.assertEqual(code, 3)
        self.assertEqual(len(attempts), 1)
        self.assertGreater(len(reads.call_args_list), 1)
        self.assertTrue(all(call.args == ((),) for call in reads.call_args_list))
        self.assertEqual(sum(self.clock.sleeps), 600)
        self.assert_waiting(rows[-1], 'review_task_dependency_changed', 1, 'deadline')
        self.assertEqual(rows[-1]['error']['details']['dependency'], {'kind': 'review_invocation'})

    def test_other_refusals_do_not_spend_the_conflict_attempt_budget(self):
        attempts = []

        def operate(store, payload, **identity):
            attempts.append(identity)
            if len(attempts) <= 7:
                raise ResearchError('store_busy', 'Writer owns the store')
            if len(attempts) <= 14:
                self.concurrent_commit()
                raise ResearchError('stale_revision', 'Concurrent writer',
                    dict(expected_revision=identity['expected_revision'], revision=store.snapshot()['revision']))
            return self.original_run(store, payload, **identity)

        with patch.dict(cli.OPERATIONS, {'review-run': operate}), patch(
                'research_harness.review_transport.send_request',
                return_value=self.case.build_provider_response(self.case.build_review_output('bar'))) as send:
            code, rows = self.drive()
        self.assertEqual((code, rows[-1]['state']), (0, 'done'))
        self.assertEqual((len(attempts), send.call_count), (15, 1))

    def test_different_refusal_does_not_reset_the_episode_deadline(self):
        attempts = []

        def operate(store, payload, **identity):
            attempts.append(identity)
            if len(attempts) == 1:
                self.concurrent_commit()
                raise ResearchError('stale_revision', 'Concurrent writer',
                    dict(expected_revision=identity['expected_revision'], revision=store.snapshot()['revision']))
            self.clock.prepare(600)
            raise ResearchError('store_busy', 'Writer owns the store')

        with patch.dict(cli.OPERATIONS, {'review-run': operate}):
            code, rows = self.drive()
        self.assertEqual(code, 3)
        self.assertEqual(len(attempts), 2)
        self.assert_waiting(rows[-1], 'stale_revision', 1, 'deadline')

    def test_first_conflict_includes_preparation_of_a_cached_next_step(self):
        preparations = []

        def plan(records, artifacts, head):
            result = self.original_plan(records, artifacts, head)
            if result['state'] == 'continue':
                preparations.append(result)
                self.clock.prepare(601)
                self.concurrent_commit()
            return result

        output = self.case.build_review_output('bar')
        output.update(source_requests=[dict(id='page', kind='inventory_page', page=0)])
        output['value']['status'] = 'unresolved'
        with patch.object(review_series, 'plan_next', side_effect=plan), patch(
                'research_harness.review_transport.send_request',
                return_value=self.case.build_provider_response(output)) as send:
            code, rows = self.drive()
        self.assertEqual((code, rows[-1]['state'], send.call_count), (3, 'wait', 1))
        self.assertEqual(len(preparations), 1)
        self.assertEqual(rows[-1]['details']['driver_contention']['elapsed_wall_seconds'], 601)
        self.assertEqual(rows[-1]['details']['driver_contention']['exhausted_limit'], 'deadline')

    def test_successful_transition_starts_a_new_conflict_episode(self):
        attempts = {}

        def operate(store, payload, **identity):
            head = payload['assignment_id']
            attempts[head] = attempts.get(head, 0) + 1
            if attempts[head] <= 7:
                self.concurrent_commit()
                raise ResearchError('stale_revision', 'Concurrent writer',
                    dict(expected_revision=identity['expected_revision'], revision=store.snapshot()['revision']))
            return self.original_run(store, payload, **identity)

        first = self.case.build_review_output('bar')
        first.update(source_requests=[dict(id='page', kind='inventory_page', page=0)])
        first['value']['status'] = 'unresolved'
        responses = [self.case.build_provider_response(output)
                     for output in (first, self.case.build_review_output('bar'))]
        with patch.dict(cli.OPERATIONS, {'review-run': operate}), patch(
                'research_harness.review_transport.send_request', side_effect=responses) as send:
            code, rows = self.drive()
        self.assertEqual((code, rows[-1]['state'], send.call_count), (0, 'done', 2))
        self.assertEqual(attempts, {'bar-first': 8, 'bar-first-t2': 8})

    def test_stop_requested_during_revision_wait_takes_priority(self):
        self.assert_stop_priority(1)

    def test_stop_requested_on_final_deadline_poll_takes_priority(self):
        self.assert_stop_priority(600)

    def assert_stop_priority(self, stop_after):
        from research_harness.review_stop import request_stop
        attempts = []
        sleep = self.clock.sleep

        def refuse(store, payload, **identity):
            attempts.append(identity)
            raise ResearchError('stale_revision', 'Concurrent writer',
                dict(expected_revision=identity['expected_revision'], revision=identity['expected_revision']))

        def stop(seconds):
            sleep(seconds)
            if self.clock.wall == stop_after:
                request_stop(self.case.store, dict(id='stop-contention', action='stop', assignment_id='bar-first',
                    mode='now', reason='Stop while the driver waits'), request_id='stop-contention')

        self.clock.sleep = stop
        with patch.dict(cli.OPERATIONS, {'review-run': refuse}):
            code, rows = self.drive()
        self.assertEqual((code, rows[-1]['code']), (3, 'review_chain_stopped'))
        self.assertEqual(len(attempts), 1)
        self.assertEqual(self.clock.sleeps, [1] * stop_after)
        self.assertNotIn('driver_contention', rows[-1]['details'])

    def test_captured_call_recovers_the_same_request_without_a_second_send(self):
        from research_harness import review_call_capture
        capture = review_call_capture.capture_call
        requests = []

        def capture_then_refuse(store, *args, **kwargs):
            result = capture(store, *args, **kwargs)
            requests.append(kwargs['request_id'])
            revision = store.snapshot()['revision']
            raise ResearchError('stale_revision', 'Capture committed before concurrent refusal',
                dict(expected_revision=revision - 1, revision=revision, request_id=kwargs['request_id']))

        with patch.object(review_call_capture, 'capture_call', side_effect=capture_then_refuse), patch(
                'research_harness.review_transport.send_request',
                return_value=self.case.build_provider_response(self.case.build_review_output('bar'))) as send:
            code, rows = self.drive()
        self.assertEqual((code, rows[-1]['state']), (0, 'done'))
        self.assertEqual(send.call_count, 1)
        self.assertEqual([row['request_id'] for row in rows if row.get('command') == 'review-run'],
                         requests * 2)
        self.assertEqual(len(self.case.read_records()['review_attempt']), 1)

    def test_waiting_evidence_survives_workspace_and_output_fallback(self):
        plan, _ = self.collide_during_plan(8)
        rows = []

        def emit(row):
            if row.get('state') == 'wait' and not rows:
                rows.append(copy.deepcopy(row))
                raise OSError('Output disconnected')
            if row.get('state') == 'wait':
                rows.append(row)

        with patch.object(review_series, 'plan_next', side_effect=plan), patch.object(
                review_series, 'time', self.clock), patch(
                'research_harness.automatic_overrides.record_series_stop', side_effect=OSError('Store unavailable')):
            self.assertEqual(review_series.run_series(self.case.store, 'bar-first', emit=emit), 3)
        self.assertEqual(len(rows), 2)
        self.assert_waiting(rows[0], 'stale_revision', 8, 'attempts')
        self.assertEqual(rows[1]['details']['driver_contention'], rows[0]['details']['driver_contention'])
        retained = json.loads((self.case.root / rows[0]['details']['receipt']['path']).read_text())
        self.assertEqual(retained['stop_class'], 'waiting')
        self.assertEqual(retained['details']['driver_contention'], rows[1]['details']['driver_contention'])
        self.assertIn('stop_record_error', retained)

    def test_fair_schedule_allows_both_chains_to_finish_without_extra_sends(self):
        self.case.assign('bar', 'second', **self.case.deliver_supporting('second'))
        second = []
        schedule = []

        def plan(records, artifacts, head):
            result = self.original_plan(records, artifacts, head)
            if head == 'bar-first' and not schedule:
                schedule.append('second')
                self.assertEqual(review_series.run_series(self.case.store, 'bar-second', emit=second.append), 0)
            return result

        with patch.object(review_series, 'plan_next', side_effect=plan), patch(
                'research_harness.review_transport.send_request',
                return_value=self.case.build_provider_response(self.case.build_review_output('bar'))) as send:
            code, first = self.drive()
        self.assertEqual((code, first[-1]['state'], second[-1]['state']), (0, 'done', 'done'))
        self.assertEqual(send.call_count, 2)
        self.assertEqual(len(self.case.read_records()['value_review']), 2)


if __name__ == '__main__':
    unittest.main()
