#!/usr/bin/env python3
"""Fingerprint a disposable workspace snapshot using one specified harness tree.

The caller must supply a clone, never a live record. Domain readers and request
constructors come from the selected tree. Older trees use the explicitly
disclosed bounded compatibility storage reader. Completion receipts go to
stderr; stdout contains a fingerprint only after the complete scan succeeds.
"""

from __future__ import annotations

import argparse
import resource
import tempfile
import time
import hashlib
import json
from pathlib import Path
import sys


def fingerprint_snapshot(workspace, *, output=None):
    from research_harness.storage import BoundedStore
    with BoundedStore(workspace).bounded_snapshot() as snapshot:
        if output is not None:
            _write_fingerprint(output, _fingerprint_records(workspace, snapshot['records']))
            return None
        from research_harness.storage import _BOUNDED_VALUE_BYTES, _bounded_resource
        with tempfile.TemporaryFile(mode='w+t', encoding='utf-8') as spool:
            _write_fingerprint(spool, _fingerprint_records(workspace, snapshot['records']))
            if spool.tell() > _BOUNDED_VALUE_BYTES:
                raise _bounded_resource('Use the streaming fingerprint interface for this result')
            spool.seek(0)
            return json.load(spool)


def _fingerprint_records(workspace, records):
    from research_harness.errors import ResearchError
    from research_harness.evaluation import Evaluation
    from research_harness import review_protocol as protocol
    from research_harness.storage import BoundedArtifacts

    artifacts = Evaluation(records, BoundedArtifacts(workspace))
    from research_harness.review_state_evaluation import runtime_scope
    with runtime_scope(records, artifacts):
        for identifier in records.get('review_assignment', {}):
            assignment = records['review_assignment'][identifier]
            index = records._history.spool.index
            entry = {'authentication': _FingerprintMap(index, identifier + ':auth'),
                     'rebuilt_requests': _FingerprintMap(index, identifier + ':requests')}
            try:
                request = protocol.build_assignment_request(records, artifacts, assignment)
                rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                entry['assignment_request'] = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
            except (ResearchError, json.JSONDecodeError) as error:
                if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
                    raise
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
                if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
                    raise
                entry['assignment_state'] = {'error': error.code if isinstance(error, ResearchError)
                                            else 'record_json_invalid'}
            for attempt_id, attempt in records.related('review_attempt', identifier):
                if attempt['assignment_id'] == identifier:
                    entry['authentication'][attempt_id] = protocol.authenticate_attempt(
                        records, artifacts, assignment, attempt)
            for invocation_id, invocation in records.related('review_invocation', identifier):
                if invocation['assignment_id'] != identifier:
                    continue
                try:
                    with _request_bytes(artifacts, invocation['request']) as raw:
                        packet = protocol._read_json(artifacts, assignment['packet'])
                        route = records['review_route'][assignment['route_id']]
                        if assignment.get('staged_review'):
                            from research_harness.review_staged_protocol import build_assigned_request
                            candidates = (build_assigned_request(artifacts, route, assignment, packet),)
                        elif assignment.get('request_policy') is None:
                            candidates = bounded_requests(
                                route, assignment['prompt']['text'], packet, protocol.read_history(artifacts, assignment))
                        else:
                            # Only a 0.75.0 or later harness records a request policy, so only such a tree imports it.
                            candidates = bounded_requests(
                                route, assignment['prompt']['text'], packet, protocol.read_history(artifacts, assignment),
                                assignment['request_policy'])
                        for request in candidates:
                            rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                            if _equal_request(raw, rebuilt):
                                entry['rebuilt_requests'][invocation_id] = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
                                break
                        else:
                            entry['rebuilt_requests'][invocation_id] = {'error': 'record_request_changed'}
                except (ResearchError, json.JSONDecodeError) as error:
                    if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
                        raise
                    entry['rebuilt_requests'][invocation_id] = {
                        'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}
            for key, invocation in records.related('review_output_correction_invocation', identifier):
                if invocation['assignment_id'] != identifier:
                    continue
                from research_harness import review_output_correction as correction
                try:
                    historical = records.read_snapshot(invocation['recorded_revision'] - 1)
                    packet = correction.prepare_packet(historical, Evaluation(historical, artifacts), identifier)
                    route = historical['review_route'][invocation['route_id']]
                    with _request_bytes(artifacts, invocation['request']) as raw:
                        for request in bounded_requests(route, correction.PROMPT, packet, []):
                            rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                            if _equal_request(raw, rebuilt):
                                value = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
                                break
                        else:
                            value = {'error': 'record_request_changed'}
                        entry['rebuilt_requests']['review_output_correction_invocation:' + key] = value
                except (ResearchError, json.JSONDecodeError) as error:
                    if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
                        raise
                    entry['rebuilt_requests']['review_output_correction_invocation:' + key] = {
                        'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}
            for kind in ('review_task_dispatch', 'review_execution_plan'):
                for key, record in records.related(kind, identifier):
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
                                and not request_matches(artifacts, record['request'], rebuilt)):
                            entry['rebuilt_requests'][kind + ':' + key] = {'error': 'record_request_changed'}
                        else:
                            entry['rebuilt_requests'][kind + ':' + key] = {'sha256': hashlib.sha256(rebuilt).hexdigest()}
                    except (ResearchError, json.JSONDecodeError) as error:
                        if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
                            raise
                        entry['rebuilt_requests'][kind + ':' + key] = {
                            'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}
            yield identifier, entry


def fingerprint_probe(workspace, identifier):
    """Compare the retained probe request with every supported fit order."""
    from research_harness.storage import BoundedStore, BoundedArtifacts
    with BoundedStore(workspace).bounded_snapshot() as snapshot:
        return _fingerprint_probe(snapshot['records'], BoundedArtifacts(workspace), identifier)


def _fingerprint_probe(records, artifacts, identifier):
    from research_harness.errors import ResearchError
    invocation = records['review_probe_invocation'][identifier]
    try:
        with _request_bytes(artifacts, invocation['request']) as raw:
            from research_harness.storage import _BOUNDED_VALUE_BYTES, _bounded_resource
            if invocation['request']['size'] > _BOUNDED_VALUE_BYTES:
                raise _bounded_resource('Probe instructions require an oversized decoded request')
            route = records['review_route'][invocation['route_id']]
            for request in bounded_requests(
                    route, json.loads(raw.read())['instructions'], invocation['positive_controls'], []):
                rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
                if _equal_request(raw, rebuilt):
                    return {'sha256': hashlib.sha256(rebuilt).hexdigest()}
            return {'error': 'record_request_changed'}
    except (ResearchError, json.JSONDecodeError) as error:
        if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
            raise
        return {'error': error.code if isinstance(error, ResearchError) else 'record_json_invalid'}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--harness', required=True, type=Path)
    parser.add_argument('--workspace', required=True, type=Path, help='A workspace snapshot, never a live record')
    parser.add_argument('--probe-invocation')
    args = parser.parse_args(argv)
    sys.path.insert(0, str(args.harness.resolve(strict=True)))
    workspace = args.workspace.resolve(strict=True)
    started = time.monotonic()
    receipt = {'status': 'incomplete', 'source_tree': str(args.harness.resolve()),
               'reader': 'bounded-compatibility-v1',
               'reader_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
               'resident_limit_bytes': 8000000000}
    print(json.dumps({'receipt': receipt}, sort_keys=True), file=sys.stderr)
    try:
        _install_bounded_reader()
        with tempfile.TemporaryFile(mode='w+t', encoding='utf-8') as output:
            if args.probe_invocation is None:
                fingerprint_snapshot(workspace, output=output)
            else:
                json.dump({'probe_requests': {args.probe_invocation: fingerprint_probe(workspace, args.probe_invocation)}},
                          output, sort_keys=True, ensure_ascii=False, allow_nan=False)
            output.write('\n')
            from research_harness import storage
            receipt['storage_sha256'] = hashlib.sha256(
                Path(sys.modules[storage.BoundedStore.__module__].__file__).read_bytes()).hexdigest()
            from research_harness.storage import _bounded_memory_check
            _bounded_memory_check()
            output.seek(0)
            result_hash = hashlib.sha256()
            result_bytes = 0
            while True:
                chunk = output.read(65536)
                if not chunk:
                    break
                encoded = chunk.encode('utf-8')
                result_hash.update(encoded)
                result_bytes += len(encoded)
            receipt['result_sha256'] = result_hash.hexdigest()
            receipt['result_bytes'] = result_bytes
            receipt['reader_substitution'] = storage.BoundedStore.__module__ != 'research_harness.storage'
            from research_harness import review_protocol, review_transport
            receipt['domain_reader_sha256'] = hashlib.sha256(Path(review_protocol.__file__).read_bytes()).hexdigest()
            receipt['transport_sha256'] = hashlib.sha256(Path(review_transport.__file__).read_bytes()).hexdigest()
            output.seek(0)
            while True:
                chunk = output.read(65536)
                if not chunk:
                    break
                sys.stdout.write(chunk)
            sys.stdout.flush()
            receipt['status'] = 'complete'
            _finish_receipt(receipt, started)
            print(json.dumps({'receipt': receipt}, sort_keys=True), file=sys.stderr, flush=True)
        return 0
    except (MemoryError, RecursionError, OSError, KeyboardInterrupt) as error:
        receipt['reason'] = type(error).__name__
    except Exception as error:
        from research_harness.errors import ResearchError
        from research_harness import storage
        incomplete = getattr(storage, '_BoundedResourceIncomplete', ResearchError)
        if not isinstance(error, (ResearchError, incomplete)):
            raise
        receipt['error'] = error.as_dict()
    receipt['status'] = 'incomplete'
    _finish_receipt(receipt, started)
    print(json.dumps({'receipt': receipt}, sort_keys=True), file=sys.stderr, flush=True)
    return 2


def _finish_receipt(receipt, started):
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    receipt.update(peak_rss_bytes=peak if sys.platform == 'darwin' else peak * 1024,
                   wall_seconds=time.monotonic() - started, processor_seconds=time.process_time())


def bounded_requests(route, prompt, packet, history=(), policy=None):
    """Use the selected tree's constructors, one fit order at a time.

    Duplicates do not affect exact existential matching. Avoiding deduplication
    also avoids trusting a digest as proof of request equality.
    """
    from research_harness import review_transport as transport
    from research_harness.storage import _bounded_resource
    required = ('request_body', 'FITTED_ADAPTERS', 'EARLIER_FIT_ORDERS')
    if not all(hasattr(transport, name) for name in required):
        raise _bounded_resource('The selected baseline request constructor is unsupported')
    orders = (None,)
    if route['adapter'] in transport.FITTED_ADAPTERS + ('claude_cli_v1',):
        orders += tuple(transport.EARLIER_FIT_ORDERS)
    selected_iterator = transport.list_built_requests
    code = getattr(selected_iterator, '__code__', None)
    if code is None or code.co_name != 'list_built_requests':
        # An explicitly supplied provider owns its candidate contract. Preserve
        # its refusals and iteration order instead of replacing its semantics.
        candidates = selected_iterator(route, prompt, packet, history)
    else:
        candidates = (transport.request_body(route, prompt, packet, history) if order is None
                      else transport.request_body(route, prompt, packet, history, order) for order in orders)
    for request in candidates:
        if policy is not None:
            from research_harness.review_request_restoration import restore_request
            request = restore_request(route, packet, request, policy)
        yield request
        del request


def _request_bytes(artifacts, reference):
    # An owned spool outlives this context; no artifact body is retained in RAM.
    from research_harness.evaluation import Evaluation
    while isinstance(artifacts, Evaluation):
        artifacts = artifacts.store
    target = tempfile.TemporaryFile()
    try:
        with artifacts.open_verified(reference) as frozen:
            while True:
                chunk = frozen.stream.read(65536)
                if not chunk:
                    break
                target.write(chunk)
        target.seek(0)
        return target
    except BaseException:
        target.close()
        raise


def request_matches(artifacts, reference, rebuilt):
    with _request_bytes(artifacts, reference) as raw:
        return _equal_request(raw, rebuilt)


def _equal_request(raw, rebuilt):
    try:
        raw.seek(0)
        for offset in range(0, len(rebuilt), 65536):
            if raw.read(65536) != rebuilt[offset:offset + 65536]:
                return False
        return not raw.read(1)
    finally:
        raw.seek(0)


class _FingerprintMap:
    """Disk-backed small result entries, including assignments with many attempts."""
    def __init__(self, connection, scope):
        self.connection, self.scope = connection, scope

    def __setitem__(self, key, value):
        self.connection.execute('INSERT OR REPLACE INTO fingerprints VALUES (?,?,?)',
                                (self.scope, key, json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False)))

    def items(self):
        for key, value in self.connection.execute('SELECT key,value FROM fingerprints WHERE scope=? ORDER BY key',
                                                  (self.scope,)):
            yield key, json.loads(value)


def _write_json(output, value):
    if isinstance(value, (dict, _FingerprintMap)):
        output.write('{')
        first = True
        items = sorted(value.items()) if isinstance(value, dict) else value.items()
        for key, item in items:
            if not first:
                output.write(', ')
            first = False
            output.write(json.dumps(key, ensure_ascii=False) + ': ')
            _write_json(output, item)
        output.write('}')
    else:
        json.dump(value, output, sort_keys=True, ensure_ascii=False, allow_nan=False)


def _write_fingerprint(output, entries):
    output.write('{"assignments": {')
    first = True
    for identifier, entry in entries:
        if not first:
            output.write(', ')
        first = False
        output.write(json.dumps(identifier, ensure_ascii=False) + ': ')
        _write_json(output, entry)
    output.write('}}')


def compare_fingerprints(left, right, left_receipt, right_receipt):
    """Compare completed deterministic byte streams, never treating partial data as equal."""
    if left_receipt.get('status') != 'complete' or right_receipt.get('status') != 'complete':
        return 'incomplete'
    try:
        left.seek(0)
        right.seek(0)
        different = False
        hashes = (hashlib.sha256(), hashlib.sha256())
        sizes = [0, 0]
        while True:
            first, second = left.read(65536), right.read(65536)
            for index, chunk in enumerate((first, second)):
                hashes[index].update(chunk)
                sizes[index] += len(chunk)
            different = different or first != second
            if not first and not second:
                for index, receipt in enumerate((left_receipt, right_receipt)):
                    if (hashes[index].hexdigest() != receipt.get('result_sha256')
                            or 'result_bytes' in receipt and sizes[index] != receipt['result_bytes']):
                        return 'incomplete'
                return 'complete_different' if different else 'complete_equal'
    except (OSError, MemoryError):
        return 'incomplete'


def _install_bounded_reader():
    from research_harness import storage
    from research_harness.errors import ResearchError
    attributes = ('BoundedStore', 'BoundedArtifacts', '_BoundedResourceIncomplete', '_bounded_resource',
                  '_BOUNDED_VALUE_BYTES', '_bounded_memory_check')
    methods = (('BoundedStore', 'bounded_snapshot'), ('BoundedArtifacts', 'read'),
               ('BoundedArtifacts', 'open_verified'), ('_BoundedResourceIncomplete', 'as_dict'))
    incomplete = getattr(storage, '_BoundedResourceIncomplete', None)
    if (all(hasattr(storage, name) for name in attributes)
            and isinstance(incomplete, type) and issubclass(incomplete, Exception)
            and not issubclass(incomplete, ResearchError)
            and all(callable(getattr(storage, name)) for name in ('_bounded_resource', '_bounded_memory_check'))
            and all(callable(getattr(getattr(storage, name), method, None)) for name, method in methods)):
        return
    import importlib.util
    name = 'research_harness._bounded_compatibility'
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parents[1]
                                                / 'research_harness/storage.py')
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    for attribute in attributes:
        setattr(storage, attribute, getattr(module, attribute))


if __name__ == '__main__':
    sys.exit(main())
