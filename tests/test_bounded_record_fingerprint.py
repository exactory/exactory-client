"""Bounded record authentication and byte-compatible fingerprints."""

from __future__ import annotations

from contextlib import contextmanager
import gc
import hashlib
import io
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
import tempfile
import tracemalloc
import types
import unittest
from unittest.mock import patch

from ci.record_fingerprint import fingerprint_snapshot
from research_harness.storage import Store
from research_harness.errors import ResearchError


@contextmanager
def _selected_storage(storage):
    name = 'research_harness.storage'
    original = sys.modules[name]
    with patch(name, storage):
        sys.modules[name] = storage
        try:
            yield
        finally:
            sys.modules[name] = original


class BoundedFingerprintTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.store = Store(self.root, create=True)

    def test_large_event_payload_does_not_materialize_during_fingerprint(self):
        # Measure scanning rather than first-import initialization.
        fingerprint_snapshot(self.root)
        payload = {'text': 'x' * (6 * 1024 * 1024)}
        self.store.mutate('synthetic', payload, lambda transaction: None,
                          expected_revision=0, request_id='large-event')
        del payload
        gc.collect()
        tracemalloc.start()
        try:
            result = fingerprint_snapshot(self.root)
            peak = tracemalloc.get_traced_memory()[1]
        finally:
            tracemalloc.stop()
        self.assertEqual(result, {'assignments': {}})
        self.assertLess(peak, 4 * 1024 * 1024, 'Fingerprint retained a complete event payload')

    def test_history_is_lazy_and_preserves_cutoffs_and_recorded_digests(self):
        from research_harness.storage import BoundedStore, _canonical, _digest
        for revision in range(1, 4):
            value = {'revision': revision, 'text': 'λ' * 100000}
            self.store.mutate('synthetic', {}, lambda transaction: transaction.put('problem_post', 'p', value),
                              expected_revision=revision - 1, request_id=str(revision))
        with BoundedStore(self.root).bounded_snapshot() as snapshot:
            records = snapshot['records']
            self.assertEqual(list(records['problem_post']), ['p'])
            self.assertEqual(records.read_creation_revision('problem_post', 'p'), 1)
            for revision in range(1, 4):
                expected = {'revision': revision, 'text': 'λ' * 100000}
                identity = _digest(_canonical(expected))
                view = records.read_snapshot(revision)
                self.assertEqual(view['problem_post']['p'], expected)
                self.assertEqual(view.read_record('problem_post', 'p', identity), expected)
                self.assertTrue(records.verify_record_version('problem_post', 'p', revision, identity))
            self.assertIsNone(records.read_snapshot(1).read_record('problem_post', 'p', identity))

    def test_tampered_event_and_projection_report_native_first_failure(self):
        from research_harness.storage import BoundedStore
        self.store.mutate('synthetic', {}, lambda transaction: transaction.put('sample', 'p', {'v': 1}),
                          expected_revision=0, request_id='one')
        with sqlite3.connect(self.store._path) as connection:
            connection.execute('DROP TRIGGER events_no_update')
            connection.execute("UPDATE events SET payload = 'broken', digest = 'wrong'")
            connection.execute("UPDATE records SET value = 'broken'")
            from research_harness.storage import _SCHEMA
            connection.execute(_SCHEMA[('trigger', 'events_no_update')])
        with self.assertRaises(ResearchError) as native:
            self.store.snapshot()
        with self.assertRaises(ResearchError) as bounded:
            with BoundedStore(self.root).bounded_snapshot():
                self.fail('A corrupt store was exposed')
        self.assertEqual(bounded.exception.as_dict(), native.exception.as_dict())

    def test_sql_blob_identity_and_multiple_corruptions_keep_native_diagnostics(self):
        from research_harness.storage import BoundedStore, _SCHEMA
        self.store.mutate('synthetic', {}, lambda transaction: transaction.put('sample', 'p', {'v': 1}),
                          expected_revision=0, request_id='one')
        with sqlite3.connect(self.store._path) as connection:
            pristine = connection.execute('SELECT payload,changes FROM events').fetchone()
        for field, value in (('payload', b'{}'), ('payload', b'broken'),
                             ('changes', '[{"key":"p","kind":"sample","value":{}}]')):
            with self.subTest(field=field, value=value):
                with sqlite3.connect(self.store._path) as connection:
                    original = pristine
                    connection.execute('DROP TRIGGER events_no_update')
                    connection.execute('UPDATE events SET payload=?,changes=?', pristine)
                    connection.execute('UPDATE events SET ' + field + '=?, digest=?', (value, 'wrong'))
                    connection.execute(_SCHEMA[('trigger', 'events_no_update')])

                with self.assertRaises(ResearchError) as native:
                    self.store.snapshot()
                with self.assertRaises(ResearchError) as bounded:
                    with BoundedStore(self.root).bounded_snapshot():
                        self.fail('Corrupt history was exposed')
                self.assertEqual(bounded.exception.as_dict(), native.exception.as_dict())
                with sqlite3.connect(self.store._path) as connection:
                    connection.execute('DROP TRIGGER events_no_update')
                    connection.execute('UPDATE events SET payload=?,changes=?', original)
                    connection.execute(_SCHEMA[('trigger', 'events_no_update')])

    def test_invalid_sql_text_precedes_json_and_identity_faults(self):
        from research_harness.storage import BoundedStore, _SCHEMA
        self.store.mutate('synthetic', {}, lambda transaction: None, expected_revision=0, request_id='one')
        with sqlite3.connect(self.store._path) as connection:
            connection.execute('DROP TRIGGER events_no_update')
            connection.execute("UPDATE events SET request_id='', payload='broken', changes=CAST(x'ff' AS TEXT)")
            connection.execute(_SCHEMA[('trigger', 'events_no_update')])
        with self.assertRaises(ResearchError) as native:
            self.store.snapshot()
        with self.assertRaises(ResearchError) as bounded:
            with BoundedStore(self.root).bounded_snapshot():
                self.fail('Invalid TEXT was accepted')
        self.assertEqual(bounded.exception.as_dict(), native.exception.as_dict())

    def test_lazy_iteration_does_not_decode_oversized_values(self):
        from research_harness.storage import BoundedStore, _BoundedResourceIncomplete
        value = {'text': 'x' * (9 * 1024 * 1024)}
        self.store.mutate('synthetic', {}, lambda transaction: transaction.put('sample', 'p', value),
                          expected_revision=0, request_id='one')
        with BoundedStore(self.root).bounded_snapshot() as snapshot:
            self.assertEqual(list(snapshot['records']['sample']), ['p'])
            with self.assertRaises(_BoundedResourceIncomplete) as caught:
                snapshot['records']['sample']['p']
            self.assertEqual(caught.exception.code, 'record_resource_incomplete')

    def test_filtered_consumers_do_not_decode_unrelated_oversized_records(self):
        from research_harness.storage import BoundedStore, read_filtered_records
        def apply(transaction):
            transaction.put('review_attempt', 'large', {'assignment_id': 'other', 'text': 'x' * (9 * 1024 * 1024)})
            transaction.put('review_attempt', 'small', {'assignment_id': 'wanted', 'text': 'small'})
        self.store.mutate('synthetic', {}, apply, expected_revision=0, request_id='one')
        with BoundedStore(self.root).bounded_snapshot() as snapshot:
            rows = read_filtered_records(snapshot['records'], 'review_attempt', assignment_id='wanted')
            self.assertEqual(rows, {'small': {'assignment_id': 'wanted', 'text': 'small'}})

    def test_utf16_text_and_chunk_boundary_unicode_have_native_identity(self):
        from research_harness.storage import BoundedStore, _SCHEMA, _canonical, _digest
        value = {'text': 'x' * 65523 + 'λ😀' * 100}
        self.store.mutate('synthetic', {'text': value}, lambda transaction: transaction.put('sample', 'p', value),
                          expected_revision=0, request_id='one')
        for encoding in ('UTF-16le', 'UTF-16be'):
            with self.subTest(encoding=encoding), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                (root / '.exactory').mkdir()
                database = root / '.exactory/research.sqlite3'
                with sqlite3.connect(database) as target, sqlite3.connect(self.store._path) as source:
                    target.execute("PRAGMA encoding='" + encoding + "'")
                    for (kind, name), sql in _SCHEMA.items():
                        if kind == 'table':
                            target.execute(sql)
                    for table in ('metadata', 'records', 'events', 'receipts'):
                        for row in source.execute('SELECT * FROM ' + table):
                            target.execute('INSERT INTO ' + table + ' VALUES (' + ','.join('?' for _ in row) + ')', row)
                    for (kind, name), sql in _SCHEMA.items():
                        if kind == 'trigger':
                            target.execute(sql)
                with BoundedStore(root).bounded_snapshot() as snapshot:
                    self.assertEqual(snapshot['records']['sample']['p'], value)
                    self.assertTrue(snapshot['records'].verify_record_version('sample', 'p', 1, _digest(_canonical(value))))

    def test_incomplete_scan_never_emits_assignments(self):
        from ci.record_fingerprint import main
        from research_harness.storage import _bounded_resource
        for failure in (MemoryError(), _bounded_resource('synthetic artifact limit')):
            with self.subTest(failure=type(failure).__name__):
                output, receipts = io.StringIO(), io.StringIO()
                with patch('ci.record_fingerprint.fingerprint_snapshot', side_effect=failure), patch(
                        'sys.stdout', output), patch('sys.stderr', receipts):
                    status = main(['--harness', str(Path(__file__).resolve().parents[1]),
                                   '--workspace', str(self.root)])
                self.assertEqual(status, 2)
                self.assertEqual(output.getvalue(), '')
                result = json.loads(receipts.getvalue().splitlines()[-1])
                self.assertEqual(result['receipt']['status'], 'incomplete')
                self.assertNotIn('assignments', result)
                if not isinstance(failure, MemoryError):
                    self.assertEqual(result['receipt']['error']['code'], 'record_resource_incomplete')

    def test_existing_bounded_reader_upgrades_legacy_resource_contract(self):
        from ci.record_fingerprint import _install_bounded_reader, main
        from research_harness import storage, review_protocol as protocol
        from test_research_record_check import RecordCheckTests
        case = RecordCheckTests()
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.observe()

        class LegacyResourceIncomplete(ResearchError):
            def __init__(self, reason):
                super().__init__('record_resource_incomplete', reason, {'status': 'incomplete'})

        class LegacyBoundedArtifacts(storage.BoundedArtifacts):
            def read(self, reference):
                raise LegacyResourceIncomplete('Legacy resource refusal')

        for exposes_exception in (False, True):
            with self.subTest(exposes_exception=exposes_exception):
                selected = types.ModuleType(storage.__name__)
                selected.__dict__.update(vars(storage))
                selected.BoundedArtifacts = LegacyBoundedArtifacts
                selected._bounded_resource = LegacyResourceIncomplete
                if exposes_exception:
                    selected._BoundedResourceIncomplete = LegacyResourceIncomplete
                else:
                    del selected._BoundedResourceIncomplete
                with _selected_storage(selected):
                    _install_bounded_reader()
                    self.assertTrue(hasattr(selected, '_BoundedResourceIncomplete'))
                    self.assertFalse(issubclass(selected._BoundedResourceIncomplete, ResearchError))
                    reader = sys.modules[selected.BoundedArtifacts.__module__]
                    with selected.BoundedStore(case.case.root).bounded_snapshot() as snapshot:
                        records = snapshot['records']
                        assignment = records['review_assignment'][case.assignment['id']]
                        attempt = records['review_attempt']['observed']
                        artifacts = selected.BoundedArtifacts(case.case.root)
                        self.assertTrue(protocol.authenticate_attempt(records, artifacts, assignment, attempt))
                        with patch.object(reader, '_BOUNDED_VALUE_BYTES', 1):
                            with self.assertRaises(selected._BoundedResourceIncomplete):
                                protocol.authenticate_attempt(records, artifacts, assignment, attempt)
                    output, receipts = io.StringIO(), io.StringIO()
                    with patch.object(reader, '_BOUNDED_VALUE_BYTES', 1), patch(
                            'sys.stdout', output), patch('sys.stderr', receipts):
                        status = main(['--harness', str(Path(__file__).resolve().parents[1]),
                                       '--workspace', str(case.case.root)])
                self.assertEqual(status, 2)
                self.assertEqual(output.getvalue(), '')
                receipt = json.loads(receipts.getvalue().splitlines()[-1])['receipt']
                self.assertEqual(receipt['status'], 'incomplete')
                self.assertEqual(receipt['error']['code'], 'record_resource_incomplete')

    def test_bounded_reader_upgrades_incomplete_interfaces(self):
        from ci.record_fingerprint import _install_bounded_reader
        from research_harness import storage
        missing = [(name, None) for name in (
            'BoundedStore', 'BoundedArtifacts', '_BoundedResourceIncomplete', '_bounded_resource',
            '_BOUNDED_VALUE_BYTES', '_bounded_memory_check')]
        missing += [('BoundedStore', 'bounded_snapshot'), ('BoundedArtifacts', 'read'),
                    ('BoundedArtifacts', 'open_verified'), ('_BoundedResourceIncomplete', 'as_dict')]
        for attribute, method in missing:
            with self.subTest(attribute=attribute, method=method):
                selected = types.ModuleType(storage.__name__)
                selected.__dict__.update(vars(storage))
                if method is None:
                    delattr(selected, attribute)
                else:
                    setattr(selected, attribute, type('Incomplete', (getattr(storage, attribute),), {method: None}))
                with _selected_storage(selected):
                    _install_bounded_reader()
                    self.assertTrue(hasattr(selected, attribute))
                    self.assertEqual(fingerprint_snapshot(self.root), {'assignments': {}})
                    if method is not None:
                        self.assertTrue(callable(getattr(getattr(selected, attribute), method)))

    def test_legacy_corrupt_state_refusal_returns_structured_error(self):
        from ci.record_fingerprint import main
        from research_harness import storage
        selected = types.ModuleType(storage.__name__)
        selected.__dict__.update(vars(storage))
        del selected._BoundedResourceIncomplete
        refusal = ResearchError('corrupt_state', 'Stored record is corrupt', {'revision': 1})
        output, receipts = io.StringIO(), io.StringIO()
        with _selected_storage(selected), patch(
                'ci.record_fingerprint._install_bounded_reader', side_effect=refusal), patch(
                'sys.stdout', output), patch('sys.stderr', receipts):
            status = main(['--harness', str(Path(__file__).resolve().parents[1]),
                           '--workspace', str(self.root)])
        self.assertEqual(status, 2)
        self.assertEqual(output.getvalue(), '')
        receipt = json.loads(receipts.getvalue().splitlines()[-1])['receipt']
        self.assertEqual(receipt['status'], 'incomplete')
        self.assertEqual(receipt['error'], {
            'code': 'corrupt_state', 'message': 'Stored record is corrupt', 'details': {'revision': 1}})

    def test_comparison_distinguishes_equal_different_and_incomplete(self):
        from ci.record_fingerprint import compare_fingerprints
        complete = {'status': 'complete', 'result_sha256': hashlib.sha256(b'{}').hexdigest()}
        different = {'status': 'complete', 'result_sha256': hashlib.sha256(b'[]').hexdigest()}
        self.assertEqual(compare_fingerprints(io.BytesIO(b'{}'), io.BytesIO(b'{}'), complete, complete),
                         'complete_equal')
        self.assertEqual(compare_fingerprints(io.BytesIO(b'{}'), io.BytesIO(b'[]'), complete, different),
                         'complete_different')
        self.assertEqual(compare_fingerprints(io.BytesIO(b'{}'), io.BytesIO(b'{}'),
                                             {'status': 'incomplete'}, complete), 'incomplete')

    def test_comparison_authenticates_both_captured_streams(self):
        from ci.record_fingerprint import compare_fingerprints
        raw = b'{"assignments": {}}\n'
        receipt = {'status': 'complete', 'result_sha256': hashlib.sha256(raw).hexdigest(),
                   'result_bytes': len(raw)}
        for captured in (b'', raw[:-1], raw[:-3]):
            for side in ('left', 'right', 'both'):
                with self.subTest(captured=captured, side=side):
                    left = captured if side in ('left', 'both') else raw
                    right = captured if side in ('right', 'both') else raw
                    self.assertEqual(compare_fingerprints(io.BytesIO(left), io.BytesIO(right), receipt, receipt),
                                     'incomplete')
        bad_length = dict(receipt, result_bytes=len(raw) + 1)
        self.assertEqual(compare_fingerprints(io.BytesIO(raw), io.BytesIO(raw), bad_length, receipt), 'incomplete')
        self.assertEqual(compare_fingerprints(io.BytesIO(raw), io.BytesIO(raw), receipt, bad_length), 'incomplete')
        self.assertEqual(compare_fingerprints(io.BytesIO(raw), io.BytesIO(raw), {'status': 'complete'}, receipt),
                         'incomplete')

    def test_complete_receipt_follows_flushed_stdout_and_names_delivered_bytes(self):
        from ci.record_fingerprint import main
        events = []

        class Output(io.StringIO):
            def write(self, value):
                events.append('write')
                return super().write(value)

            def flush(self):
                events.append('flush')

        class Receipts(io.StringIO):
            def write(self, value):
                if '"status": "complete"' in value:
                    self.flushed_before_complete = events[-1:] == ['flush']
                return super().write(value)

        output, receipts = Output(), Receipts()
        with patch('sys.stdout', output), patch('sys.stderr', receipts):
            status = main(['--harness', str(Path(__file__).resolve().parents[1]), '--workspace', str(self.root)])
        self.assertEqual(status, 0)
        self.assertTrue(receipts.flushed_before_complete)
        receipt = json.loads(receipts.getvalue().splitlines()[-1])['receipt']
        delivered = output.getvalue().encode('utf-8')
        self.assertEqual(receipt['result_sha256'], hashlib.sha256(delivered).hexdigest())
        self.assertEqual(receipt['result_bytes'], len(delivered))

    def test_failed_stdout_delivery_never_emits_complete_receipt(self):
        from ci.record_fingerprint import main
        receipts = io.StringIO()

        class Output(io.StringIO):
            def flush(self):
                raise OSError('synthetic delivery failure')

        with patch('sys.stdout', Output()), patch('sys.stderr', receipts):
            status = main(['--harness', str(Path(__file__).resolve().parents[1]), '--workspace', str(self.root)])
        self.assertEqual(status, 2)
        self.assertNotIn('"status": "complete"', receipts.getvalue())

    def test_snapshot_resource_refusal_is_explicitly_incomplete(self):
        from research_harness.record_check import check_record
        from research_harness.storage import _bounded_resource
        with patch('research_harness.record_check.check_snapshot',
                   side_effect=_bounded_resource('synthetic snapshot limit')):
            report = check_record(self.root, isolate=False)
        self.assertFalse(report['ready'])
        self.assertEqual(report['steps'][0]['status'], 'incomplete')
        self.assertEqual(report['steps'][0]['error']['code'], 'record_resource_incomplete')

    def test_resource_incompleteness_escapes_authentication_and_state_readers(self):
        from test_research_record_check import RecordCheckTests
        from research_harness import review_protocol as protocol
        from research_harness.record_check import run_timed_check
        from research_harness.storage import BoundedStore, BoundedArtifacts, _bounded_resource
        case = RecordCheckTests()
        self.addCleanup(case.doCleanups)
        case.setUp()
        case.observe()
        with BoundedStore(case.case.root).bounded_snapshot() as snapshot:
            records = snapshot['records']
            assignment = records['review_assignment'][case.assignment['id']]
            attempt = records['review_attempt']['observed']
            artifacts = BoundedArtifacts(case.case.root)
            self.assertTrue(protocol.authenticate_attempt(records, artifacts, assignment, attempt))
            with patch('research_harness.storage._BOUNDED_VALUE_BYTES', 1):
                row = run_timed_check('authentication', lambda: protocol.authenticate_attempt(
                    records, artifacts, assignment, attempt))
            self.assertEqual(row['status'], 'incomplete', row)
            self.assertEqual(row['error']['code'], 'record_resource_incomplete')
            for reader in (protocol.authenticate_attempt, protocol.authenticate_provenance):
                with self.subTest(reader=reader.__name__), patch.object(
                        BoundedArtifacts, 'read', side_effect=_bounded_resource('synthetic oversized artifact')):
                    row = run_timed_check('authentication', lambda: reader(records, artifacts, assignment, attempt))
                    self.assertEqual(row['status'], 'incomplete', row)
                    self.assertEqual(row['error']['code'], 'record_resource_incomplete')
                    self.assertNotIn('result', row)
            with patch.object(BoundedArtifacts, 'read', side_effect=_bounded_resource('synthetic oversized artifact')):
                for name, check in (
                        ('state', lambda: protocol.assignment_state(records, artifacts, assignment['id'])),
                        ('fingerprint', lambda: fingerprint_snapshot(case.case.root))):
                    row = run_timed_check(name, check)
                    self.assertEqual(row['status'], 'incomplete', row)
                    self.assertEqual(row['error']['code'], 'record_resource_incomplete')
            path = case.case.root / attempt['request']['path']
            path.chmod(0o600)
            path.write_bytes(b'tampered')
            self.assertFalse(protocol.authenticate_attempt(records, artifacts, assignment, attempt))
            self.assertFalse(protocol.authenticate_provenance(records, artifacts, assignment, attempt))

    def test_historical_eager_consumers_refuse_superseded_changes_and_payloads(self):
        from test_research_record_check import RecordCheckTests
        from research_harness.record_check import OfflineStore, check_integrity, check_continuation, run_timed_check
        for column in ('changes', 'payload'):
            with self.subTest(column=column):
                case = RecordCheckTests()
                self.addCleanup(case.doCleanups)
                case.setUp()
                case.observe()
                store = case.case.store
                large = {'text': 'x' * (9 * 1024 * 1024)}
                store.mutate('synthetic', large if column == 'payload' else {},
                             lambda tx: tx.put('sample', 'old', large if column == 'changes' else {}),
                             expected_revision=store.revision, request_id='large-history')
                store.mutate('synthetic', {}, lambda tx: tx.put('sample', 'old', {}),
                             expected_revision=store.revision, request_id='small-current')
                offline = OfflineStore(case.case.root)
                with patch('research_harness.storage._verify_without_lock',
                           side_effect=AssertionError('Unbounded native replay was entered')):
                    row = run_timed_check('continuation', lambda: check_continuation(offline))
                self.assertEqual(row['status'], 'incomplete', row)
                self.assertEqual(row['error']['code'], 'record_resource_incomplete')
                store.mutate('synthetic', {}, lambda tx: tx.put('problem_objection_carry', 'carry', {}),
                             expected_revision=store.revision, request_id='carry')
                with patch('research_harness.problem_objection_provenance.source_identity',
                           side_effect=AssertionError('Unbounded source identity was entered')):
                    row = run_timed_check('integrity', lambda: check_integrity(offline))
                self.assertEqual(row['status'], 'incomplete', row)
                self.assertEqual(row['error']['code'], 'record_resource_incomplete')

    def test_raw_column_cleanup_closes_suspended_blobs_before_connection(self):
        from research_harness.storage import _RawSQLiteColumns, _JSONSpool
        raw = _RawSQLiteColumns(self.store._path, 'UTF-8')
        self.addCleanup(raw.close)
        with tempfile.TemporaryDirectory() as directory:
            spool = _JSONSpool(Path(directory))
            self.addCleanup(spool.close)
            self.store.mutate('synthetic', {}, lambda tx: None, expected_revision=0, request_id='one')
            stream = raw.chunks('events', 'payload', 1)
            caught = None
            try:
                with patch.object(spool.data, 'write', side_effect=OSError('synthetic spool failure')):
                    spool.append(stream)
            except OSError as error:
                caught = error
            self.assertIsNotNone(caught)
            codes = []
            close = raw.api.sqlite3_close

            def checked_close(connection):
                code = close(connection)
                codes.append(code)
                return code

            with patch.object(raw.api, 'sqlite3_close', side_effect=checked_close):
                raw.close()
            self.assertEqual(codes, [0])  # SQLITE_OK, including Python 3.9.
            self.assertIsNone(raw.connection)
            self.assertEqual(list(stream), [])

    def test_raw_connection_pointer_survives_busy_close_for_retry(self):
        from research_harness.storage import _RawSQLiteColumns
        raw = _RawSQLiteColumns(self.store._path, 'UTF-8')
        self.addCleanup(raw.close)
        with patch.object(raw.api, 'sqlite3_close', return_value=5):
            try:
                raw.close()
            except Exception as error:
                self.assertEqual(error.code, 'record_resource_incomplete')
            else:
                self.fail('A busy SQLite close was silently discarded')
        self.assertTrue(raw.connection)
        raw.close()
        self.assertIsNone(raw.connection)

    def test_spool_initialization_unwinds_resources_on_connection_or_schema_failure(self):
        from research_harness.storage import _JSONSpool
        for stage in ('connection', 'schema'):
            with self.subTest(stage=stage), tempfile.TemporaryDirectory() as directory:
                opened = []
                native_open, native_connect = open, sqlite3.connect

                def value_file(*args, **kwargs):
                    stream = native_open(*args, **kwargs)
                    opened.append(stream)
                    return stream

                class FailingSchema(sqlite3.Connection):
                    def executescript(self, sql):
                        raise KeyboardInterrupt('synthetic schema failure')

                def connect(*args, **kwargs):
                    if stage == 'connection':
                        raise sqlite3.OperationalError('synthetic connection failure')
                    connection = native_connect(*args, factory=FailingSchema, **kwargs)
                    opened.append(connection)
                    return connection

                with patch('builtins.open', side_effect=value_file), patch(
                        'research_harness.storage.sqlite3.connect', side_effect=connect):
                    with self.assertRaises((sqlite3.OperationalError, KeyboardInterrupt)):
                        _JSONSpool(Path(directory))
                self.assertTrue(opened[0].closed)
                if stage == 'schema':
                    with self.assertRaises(sqlite3.ProgrammingError):
                        opened[1].execute('SELECT 1')

    def test_relationship_index_preserves_storage_acceptance_of_missing_dependency_key(self):
        from research_harness.storage import BoundedStore
        for key in (None, 3, {}, 'assignment'):
            dependency = {'kind': 'review_assignment'}
            if key is not None:
                dependency['key'] = key
            value = {'dependencies': [dependency]}
            for kind in ('review_task_dispatch', 'review_execution_plan'):
                with self.subTest(kind=kind, key=key):
                    self.store.mutate('synthetic', {}, lambda tx: tx.put(kind, 'item', value),
                                      expected_revision=self.store.revision, request_id=kind + str(key))
                    native = self.store.snapshot()['records'][kind]['item']
                    with BoundedStore(self.root).bounded_snapshot() as snapshot:
                        self.assertEqual(snapshot['records'][kind]['item'], native)

    def test_qualification_reports_oversized_reader_output_as_incomplete(self):
        from research_harness.record_check import check_math_roots
        from research_harness.storage import _BoundedResourceIncomplete
        attack = self.root / 'attack'
        (attack / '.search').mkdir(parents=True)
        (attack / '.search/tree.json').write_text('{}')
        harness = self.root / 'synthetic-harness'
        (harness / 'bin').mkdir(parents=True)
        (harness / 'bin/exactory-math').write_text(
            "import sys\nsys.stdout.write(' ' * (9 * 1024 * 1024) + '{}')\n")
        with self.assertRaises(_BoundedResourceIncomplete) as caught:
            check_math_roots(self.root, harness)
        self.assertEqual(caught.exception.code, 'record_resource_incomplete')

    def test_fingerprint_digest_matches_full_load_with_revisions_and_observations(self):
        from test_research_record_check import RecordCheckTests
        for failed in (False, True):
            with self.subTest(failed=failed):
                case = RecordCheckTests()
                self.addCleanup(case.doCleanups)
                case.setUp()
                case.observe(failure=failed)
                for revision in range(3):
                    case.case.store.mutate('synthetic', {'large': 'λ' * 100000},
                                           lambda transaction: transaction.put('unused', 'p', {'v': revision}),
                                           expected_revision=case.case.store.revision,
                                           request_id='synthetic-' + str(revision))
                legacy = _legacy_fingerprint_snapshot(case.case.root)
                bounded = fingerprint_snapshot(case.case.root)
                encode = lambda value: json.dumps(value, sort_keys=True, ensure_ascii=False).encode()
                self.assertEqual(hashlib.sha256(encode(bounded)).digest(), hashlib.sha256(encode(legacy)).digest())
                self.assertEqual(bounded, legacy)

    def test_streaming_json_matches_native_diagnostics(self):
        from research_harness.storage import _JSONSpool, _load
        values = ['{"a":"λ\\n","b":[1,1.5,true,null]}',
                  '{"b":1,"a":2}', '{"a":1,"a":2}', '{"a": 1}',
                  '{"a": "\\u03bb"}', '{"a":"\\ud800"}',
                  '{"a":1,', '{"a":[1,]}', '[01]', '[-0]', '[NaN]',
                  '[1.000]', '[1e999]', '[trué]', '["\\u000b"]',
                  '[' + '1' * 80 + 'x]', '[' + '1' * 80 + '.0]',
                  '[' + '0.' + '0' * 80 + '1]', '[' + '1.' + '1' * 80 + 'e999]',
                  '[' * 200 + '0' + ']' * 200,
                  '{"a":NaN,"a":0}', '{"a":"\\ud800","a":0}', '{"a":1e999,"a":0}',
                  '{"a":{"nested":NaN},"a":0}', '{"a":["\\ud800"],"a":0}',
                  '{"a":0,"a":NaN}', '{"a":1e999,"a":0,"b":NaN}',
                  '{"a":' + '1' * 80 + '.0e999,"a":0}']
        with tempfile.TemporaryDirectory() as directory:
            spool = _JSONSpool(Path(directory))
            self.addCleanup(spool.close)
            for value in values:
                with self.subTest(value=value[:60]):
                    try:
                        expected = _load(value)
                    except ResearchError as native:
                        with self.assertRaises(ResearchError) as bounded:
                            spool.parse(spool.append([value.encode()]))
                        self.assertEqual(bounded.exception.as_dict(), native.as_dict())
                    else:
                        node = spool.parse(spool.append([value.encode()]))
                        self.assertEqual(spool.decode(node), expected)

    def test_json_blob_diagnostics_match_native_for_unicode_encodings(self):
        from research_harness.storage import BoundedStore, _JSONSpool, _load, _SCHEMA
        self.store.mutate('synthetic', {}, lambda tx: None, expected_revision=0, request_id='one')
        with tempfile.TemporaryDirectory() as directory:
            spool = _JSONSpool(Path(directory))
            self.addCleanup(spool.close)
            for encoding in ('utf-8', 'utf-8-sig', 'utf-16', 'utf-16-le', 'utf-16-be', 'utf-32'):
                for text in ('{}', '{"a":NaN,"a":0}', '{"a":NaN}', '{"a":'):
                    with self.subTest(encoding=encoding, text=text):
                        raw = text.encode(encoding)
                        with self.assertRaises(ResearchError) as native:
                            _load(raw, dict)
                        with self.assertRaises(ResearchError) as bounded:
                            spool.parse(spool.append([raw]), 'object', binary=True)
                        self.assertEqual(bounded.exception.as_dict(), native.exception.as_dict())
                        with sqlite3.connect(self.store._path) as connection:
                            connection.execute('DROP TRIGGER events_no_update')
                            connection.execute('UPDATE events SET payload=?', (raw,))
                            connection.execute(_SCHEMA[('trigger', 'events_no_update')])
                        with self.assertRaises(ResearchError) as native_store:
                            self.store.snapshot()
                        with self.assertRaises(ResearchError) as bounded_store:
                            with BoundedStore(self.root).bounded_snapshot():
                                self.fail('A JSON BLOB was accepted')
                        self.assertEqual(bounded_store.exception.as_dict(), native_store.exception.as_dict())

    def test_reference_walking_preserves_citation_and_result_metadata_rules(self):
        from research_harness.storage import _JSONSpool, _canonical
        from research_harness.review_protocol import collect_references
        reference = {'path': 'data/file', 'sha256': 'a' * 64, 'media_type': 'text/plain'}
        value = {'citation': reference, 'minimum': {'schema_version': 2, 'results': [1]},
                 'described': {'condition': 'result_described', 'artifact': reference},
                 'delivered': reference}
        with tempfile.TemporaryDirectory() as directory:
            spool = _JSONSpool(Path(directory))
            self.addCleanup(spool.close)
            node = spool.parse(spool.append([_canonical(value).encode()]))
            self.assertEqual(list(spool.collect_references(node['id'])), list(collect_references(value)))

    def test_native_rss_and_traced_memory_stay_bounded_for_oversized_text(self):
        self.store.mutate('synthetic', {'text': 'λ' * (16 * 1024 * 1024)}, lambda transaction: None,
                          expected_revision=0, request_id='oversized')
        program = '''
import json, resource, sys, tracemalloc
from pathlib import Path
from ci.record_fingerprint import fingerprint_snapshot
from research_harness.storage import BoundedStore, Store
import tempfile
# Load optional domain modules before measuring the scanner.
from research_harness.evaluation import Evaluation
from research_harness.review_state_evaluation import runtime_scope
with tempfile.TemporaryDirectory() as empty:
    Store(Path(empty), create=True)
    fingerprint_snapshot(Path(empty))
before = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
tracemalloc.start()
value = fingerprint_snapshot(Path(sys.argv[1]))
peak = tracemalloc.get_traced_memory()[1]
after = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
factor = 1 if sys.platform == 'darwin' else 1024
print(json.dumps(dict(value=value, traced=peak, rss_growth=(after-before)*factor)))
'''
        result = subprocess.run([sys.executable, '-c', program, str(self.root)], capture_output=True,
                                text=True, check=True)
        measurement = json.loads(result.stdout)
        self.assertEqual(measurement['value'], {'assignments': {}})
        self.assertLess(measurement['traced'], 4 * 1024 * 1024)
        self.assertLess(measurement['rss_growth'], 16 * 1024 * 1024, measurement)


# Retain the full-load algorithm from 41f07f68 as an independent output oracle.
def _legacy_fingerprint_snapshot(workspace):
    from research_harness.artifacts import ArtifactStore
    from research_harness.errors import ResearchError
    from research_harness.evaluation import Evaluation
    from research_harness import review_protocol as protocol, review_transport as transport
    from research_harness.storage import Store, _RecordHistory, _RecordedSnapshot, _validate

    store = Store(workspace)
    snapshot = store.snapshot()
    records = snapshot['records']
    if records.get('review_output_correction_invocation') and not hasattr(records, 'read_snapshot'):
        history = _RecordHistory()
        with store._connection() as connection:
            _validate(connection, history=history)
        records = _RecordedSnapshot(records, history=history, revision=snapshot['revision'])
    artifacts = Evaluation(records, ArtifactStore(workspace))
    from research_harness.review_state_evaluation import runtime_scope
    with runtime_scope(records, artifacts):
        result = {}
        for identifier, assignment in sorted(records.get('review_assignment', {}).items()):
            entry = {'authentication': {}, 'rebuilt_requests': {}}
            result[identifier] = entry
            try:
                request = protocol.build_assignment_request(records, artifacts, assignment)
                rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                entry['assignment_request'] = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
            except (ResearchError, json.JSONDecodeError) as error:
                entry['assignment_request'] = {'error': error.code if isinstance(error, ResearchError)
                                               else 'record_json_invalid'}
            try:
                state = protocol.assignment_state(records, artifacts, identifier)
                entry['assignment_state'] = {
                    'ready': state['ready'], 'attempt_id': state.get('attempt_id'),
                    'refusal_codes': sorted({row['code'] for row in state['obligations']}
                                            | {row['code'] for row in state.get('refused_attempts', [])}),
                }
            except (ResearchError, json.JSONDecodeError) as error:
                entry['assignment_state'] = {'error': error.code if isinstance(error, ResearchError)
                                            else 'record_json_invalid'}
            for attempt_id, attempt in sorted(records.get('review_attempt', {}).items()):
                if attempt['assignment_id'] == identifier:
                    entry['authentication'][attempt_id] = protocol.authenticate_attempt(
                        records, artifacts, assignment, attempt)
            for invocation_id, invocation in sorted(records.get('review_invocation', {}).items()):
                if invocation['assignment_id'] != identifier:
                    continue
                try:
                    raw = artifacts.read(invocation['request'])
                    packet = protocol._read_json(artifacts, assignment['packet'])
                    route = records['review_route'][assignment['route_id']]
                    if assignment.get('staged_review'):
                        from research_harness.review_staged_protocol import build_assigned_request
                        candidates = (build_assigned_request(artifacts, route, assignment, packet),)
                    elif assignment.get('request_policy') is None:
                        candidates = transport.list_built_requests(
                            route, assignment['prompt']['text'], packet, protocol.read_history(artifacts, assignment))
                    else:
                        # Only a 0.75.0 or later harness records a request policy, so only such a tree imports it.
                        from research_harness.review_request_restoration import list_pinned_requests
                        candidates = list_pinned_requests(
                            route, assignment['prompt']['text'], packet, protocol.read_history(artifacts, assignment),
                            assignment['request_policy'])
                    for request in candidates:
                        rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                        if raw == rebuilt:
                            entry['rebuilt_requests'][invocation_id] = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
                            break
                    else:
                        entry['rebuilt_requests'][invocation_id] = {'error': 'record_request_changed'}
                except (ResearchError, json.JSONDecodeError) as error:
                    entry['rebuilt_requests'][invocation_id] = {
                        'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}
            for key, invocation in sorted(records.get('review_output_correction_invocation', {}).items()):
                if invocation['assignment_id'] != identifier:
                    continue
                from research_harness import review_output_correction as correction
                try:
                    historical = records.read_snapshot(invocation['recorded_revision'] - 1)
                    packet = correction.prepare_packet(historical, Evaluation(historical, artifacts), identifier)
                    route = historical['review_route'][invocation['route_id']]
                    raw = artifacts.read(invocation['request'])
                    for request in transport.list_built_requests(route, correction.PROMPT, packet, []):
                        rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                        if raw == rebuilt:
                            value = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
                            break
                    else:
                        value = {'error': 'record_request_changed'}
                    entry['rebuilt_requests']['review_output_correction_invocation:' + key] = value
                except (ResearchError, json.JSONDecodeError) as error:
                    entry['rebuilt_requests']['review_output_correction_invocation:' + key] = {
                        'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}
            for kind in ('review_task_dispatch', 'review_execution_plan'):
                for key, record in sorted(records.get(kind, {}).items()):
                    assignment_id = record.get('assignment_id') or next((row['key'] for row in
                        record.get('dependencies', []) if row['kind'] == 'review_assignment'), None)
                    if assignment_id != identifier:
                        continue
                    from research_harness.evidence import digest
                    from research_harness.review_staged_protocol import build_assigned_request
                    try:
                        packet = protocol._read_json(artifacts, assignment['packet'])
                        request = build_assigned_request(artifacts, records['review_route'][assignment['route_id']],
                                                         assignment, packet)
                        rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                        if (digest(request) != record['request_digest'] or record.get('request')
                                and artifacts.read(record['request']) != rebuilt):
                            entry['rebuilt_requests'][kind + ':' + key] = {'error': 'record_request_changed'}
                        else:
                            entry['rebuilt_requests'][kind + ':' + key] = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
                    except (ResearchError, json.JSONDecodeError) as error:
                        entry['rebuilt_requests'][kind + ':' + key] = {
                            'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}
    return {'assignments': result}



if __name__ == '__main__':
    unittest.main()
