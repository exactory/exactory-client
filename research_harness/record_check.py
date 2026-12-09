"""Qualify a filesystem snapshot through explicitly offline record readers.

The only executable mutations are review-assignment, value-review,
review-adjudication and problem-openness. They write only the disposable clone.
review-run is never executed, including capture recovery and reconciliation.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import ctypes
import errno
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import resource
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import uuid

from .artifacts import (
    ArtifactStore, _CheckEffectRequired, _OBJECT_DIRECTORY, _SEALED_DIRECTORY,
    is_sealed_artifact,
)
from .errors import ResearchError, describe_tool_timeout
from .evaluation import Evaluation
from .evidence import digest
from . import review_preflight, review_protocol as protocol, review_transport as transport
from .review_continuation import list_chain_heads, plan_next, validate_context_bindings
from .review_failure_class import classify_attempt
from .review_series import EXECUTABLE_COMMANDS
from .storage import (Store, BoundedStore, BoundedArtifacts, _RecordHistory, _RecordedSnapshot, _validate,
                      _bounded_resource, _BOUNDED_SPOOL_DIRECTORY, _bounded_memory_check,
                      _BoundedResourceIncomplete, _BOUNDED_VALUE_BYTES)
from .stop_classes import (EXPECTED_STOP_CODES as EXPECTED_STOP_CODES, STOP_REGISTRY,
                           classify_stop, describe_terminal)


LOCAL_OPERATIONS = EXECUTABLE_COMMANDS - {'review-run'}
DEFAULT_TIME_BUDGET_SECONDS = 10800
# A limit of the harness inside the range that macOS accepts for an interval timer (setitimer refuses 100000001 s).
MAXIMUM_TIME_BUDGET_SECONDS = 100_000_000
SNAPSHOT_ATTEMPTS = 3
STORE_ENDINGS_NOT_READ_MESSAGE = ('The snapshot step failed, so the endings that the store retains were not read. '
                                  'This list holds only the endings of the workspace files.')
# Arms the processor-time interval timer of a math-solver reader, then replaces itself with the reader
# command. Arguments: the budget in seconds, then the reader command. The timer survives execv, and the
# default action of SIGPROF ends the reader.
CPU_TIMER_LAUNCHER_SOURCE = (
    'import os, signal, sys\n'
    'signal.signal(signal.SIGPROF, signal.SIG_DFL)\n'
    'signal.setitimer(signal.ITIMER_PROF, float(sys.argv[1]))\n'
    'os.execv(sys.argv[2], sys.argv[2:])\n')


class _CommandDeadline(BaseException):
    pass


def raise_tree_error(error):
    """Make an unreadable subtree fail qualification instead of omitting it."""
    raise error


class OfflineArtifacts(BoundedArtifacts):
    """Permit clone artifacts and audited local reads, refusing external effects."""

    problem_objection_offline = True

    def __init__(self, root, local_reads, *, step=None):
        super().__init__(root)
        self.local_reads = local_reads
        self.step = step

    def require_external_effect(self):
        raise _CheckEffectRequired('External effects are unavailable during record qualification')

    def require_local_read(self, kind):
        row = {'kind': kind}
        if self.step is not None:
            row['step'] = self.step
        if kind.startswith('route_runtime:'):
            adapter = kind.split(':', 1)[1]
            row['executable'] = (shutil.which('codex') if adapter.startswith('codex_') else None)
        if kind == 'pdf_render':
            row.update(executable=shutil.which('pdftoppm'), directory=tempfile.tempdir)
        self.local_reads.append(row)
        if (kind == 'route_runtime:openai_responses_v1'
                and (False, False) not in getattr(platform, '_platform_cache', {})):
            raise _CheckEffectRequired('The cold platform runtime reader may launch uname -p; '
                                       'only Codex --version is allowed offline')

    def read_runtime_fingerprint(self, route):
        if route['adapter'] != transport.ADAPTER:
            return super().read_runtime_fingerprint(route)
        # Cloud host metadata cannot change within this command. Its current
        # implementation bytes suffice for optional memo identity; scientific
        # authentication still uses the ordinary runtime reader and bindings.
        self.require_local_read('route_runtime_fingerprint:' + route['adapter'])
        return {'adapter': route['adapter'], 'implementation_sha256': hashlib.sha256(
            Path(transport.__file__).read_bytes()).hexdigest()}


class OfflineStore(BoundedStore):
    """Use the normal clone mutation validators with effect denial underneath."""

    def __init__(self, root, local_reads=None):
        self.local_reads = [] if local_reads is None else local_reads
        self.current_step = None
        super().__init__(root)

    def build_artifact_store(self):
        return OfflineArtifacts(self.root, self.local_reads, step=self.current_step)

    def describe_runtime(self):
        """Describe the harness without the Git processes, which qualification refuses."""
        root = Path(__file__).resolve().parents[1]
        version = json.loads((root / '.claude-plugin/plugin.json').read_text(encoding='utf-8'))['version']
        return {'harness_version': version, 'harness_root': str(root),
                'python_executable': sys.executable, 'python_version': platform.python_version()}


def copy_snapshot(source, destination):
    """Copy without SQLite or a subprocess; try APFS clonefile for each file."""
    clonefile = None
    if sys.platform == 'darwin':
        clonefile = ctypes.CDLL(None, use_errno=True).clonefile
        clonefile.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int)
        clonefile.restype = ctypes.c_int

    def copy_file(source_path, destination_path):
        if clonefile is not None:
            result = clonefile(os.fsencode(source_path), os.fsencode(destination_path), 0)
            if result == 0:
                return shutil.copystat(source_path, destination_path)
            number = ctypes.get_errno()
            if number not in (errno.ENOTSUP, errno.EXDEV, errno.EINVAL, errno.ENOSYS):
                raise OSError(number, os.strerror(number), source_path)
        return shutil.copy2(source_path, destination_path)

    shutil.copytree(source, destination, symlinks=True, copy_function=copy_file)
    # Copies supplied for release qualification can be read-only. Never follow
    # their symlinks when granting writes in the disposable tree.
    for directory, directories, files in os.walk(destination, followlinks=False, onerror=raise_tree_error):
        for path in [Path(directory), *(Path(directory) / name for name in files)]:
            info = path.lstat()
            if not stat.S_ISLNK(info.st_mode):
                path.chmod(stat.S_IMODE(info.st_mode) | stat.S_IWUSR)


def check_snapshot(clone):
    """Require both SQLite integrity and the store's full history validation."""
    store = OfflineStore(clone)
    with store._connection() as connection:
        rows = [row[0] for row in connection.execute('PRAGMA integrity_check')]
        if rows != ['ok']:
            raise ResearchError('corrupt_state', 'SQLite integrity check failed', {'results': rows})
    snapshot = store.snapshot()
    return {'revision': snapshot['revision']}


def check_integrity(store):
    """Verify artifacts of every historical event, including superseded records."""
    snapshot = store.snapshot() if isinstance(store, BoundedStore) else BoundedStore(store.root).snapshot()
    records = snapshot['records']
    from .overrides import read_unrecorded_overrides, verify_override_instructions
    override_instructions = verify_override_instructions(records, store.build_artifact_store(),
                                                        read_unrecorded_overrides(store.root) or [])
    if not records.get('problem_objection_carry') and not records.get('problem_forming_import'):
        records = None
    artifacts = store.build_artifact_store()
    artifact_prefixes = (_OBJECT_DIRECTORY + '/', _SEALED_DIRECTORY + '/')
    # This operation owns its authenticated history spool.
    spool = snapshot['records']._history.spool
    for category in ('artifact', 'workspace'):
        spool.index.execute('DELETE FROM identities WHERE category=?', (category,))
    roots = spool.index.execute('SELECT * FROM nodes WHERE parent IS NULL ORDER BY id')
    for document in roots:
        for reference in spool.collect_references(document['id']):
            identity = digest(reference)
            path = reference['path']
            category = 'artifact' if isinstance(path, str) and path.startswith(artifact_prefixes) else 'workspace'
            if spool.index.execute('SELECT 1 FROM identities WHERE category=? AND identity=?',
                                   (category, identity)).fetchone():
                continue
            if category == 'artifact':
                if is_sealed_artifact(reference):
                    artifacts.verify_sealed(reference)
                else:
                    artifacts.verify(reference)
            spool.index.execute('INSERT INTO identities VALUES (?,?)', (category, identity))
    result = {'artifacts': spool.index.execute("SELECT count(*) FROM identities WHERE category='artifact'").fetchone()[0],
              'workspace_descriptors': spool.index.execute(
                  "SELECT count(*) FROM identities WHERE category='workspace'").fetchone()[0]}
    if override_instructions:
        result['override_instructions'] = override_instructions
    if records is not None:
        from .problem_objection_provenance import verify_carries, source_identity
        _admit_eager_history(snapshot['records'])
        with store._connection() as connection:
            origin = source_identity(connection, records)
        result['problem_objection_carries'] = verify_carries(records, artifacts, expected_origin=origin)
        if records.get('problem_forming_import'):
            from .problem_forming_import import verify_imports
            result['problem_forming_imports'] = verify_imports(records, artifacts, expected_origin=origin)
    return result


@contextmanager
def confine_local_reads(root):
    """Keep the pinned renderer's stdlib temporary files inside the clone."""
    with tempfile.TemporaryDirectory(prefix='.record-check-render-', dir=root) as directory:
        previous = tempfile.tempdir
        previous_environment = os.environ.get('TMPDIR')
        tempfile.tempdir = directory
        os.environ['TMPDIR'] = directory
        try:
            yield directory
        finally:
            tempfile.tempdir = previous
            if previous_environment is None:
                os.environ.pop('TMPDIR', None)
            else:
                os.environ['TMPDIR'] = previous_environment


def rebuild_invocation(records, artifacts, invocation, *, kind='review_invocation'):
    route_id = invocation.get('route_id')
    if route_id is None:
        route_id = records['review_assignment'][invocation['assignment_id']]['route_id']
    if records['review_route'][route_id]['adapter'] == 'codex_cli_visual_v1':
        with confine_local_reads(artifacts.root):
            store = artifacts.store if isinstance(artifacts, Evaluation) else artifacts
            store.require_local_read('pdf_render')
            return _rebuild_invocation(records, artifacts, invocation, kind=kind)
    return _rebuild_invocation(records, artifacts, invocation, kind=kind)


def _rebuild_invocation(records, artifacts, invocation, *, kind):
    """Match exact retained JSON bytes to a request built under a supported order."""
    raw = artifacts.read(invocation['request'])
    recorded = json.loads(raw)
    if kind == 'review_probe_invocation':
        route = records['review_route'][invocation['route_id']]
        prompt, packet, history = recorded['instructions'], invocation['positive_controls'], []
        if digest(prompt) != invocation['input_manifest']['instructions']:
            raise ResearchError('record_request_changed', 'Probe instructions no longer match their manifest')
    else:
        assignment = records['review_assignment'][invocation['assignment_id']]
        route = records['review_route'][invocation.get('route_id', assignment['route_id'])]
        packet = protocol._read_json(artifacts, assignment['packet'])
        prompt = assignment['prompt']['text']
        history = protocol.read_history(artifacts, assignment)
        if kind == 'review_output_correction_invocation':
            from . import review_output_correction as correction
            historical = records.read_snapshot(invocation['recorded_revision'] - 1) if hasattr(
                records, 'read_snapshot') else records
            packet = correction.prepare_packet(historical, artifacts, assignment['id'],
                protocol=correction.read_protocol(invocation), invocation_id=invocation['id'],
                as_of_revision=invocation['recorded_revision'])
            prompt, history = correction.prompt_for_protocol(correction.read_protocol(invocation)), []
    from ci.record_fingerprint import bounded_requests
    from .storage import _BoundedRecords
    from .review_request_restoration import list_pinned_requests
    build_candidates = bounded_requests if isinstance(records, _BoundedRecords) else list_pinned_requests
    candidates = build_candidates(route, prompt, packet, history,
                                      assignment.get('request_policy') if kind == 'review_invocation' else None)
    if kind == 'review_invocation' and assignment.get('staged_review'):
        from .review_staged_protocol import build_assigned_request
        candidates = (build_assigned_request(artifacts, route, assignment, packet),)
    for request in candidates:
        rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
        if raw == rebuilt:
            return {'sha256': hashlib.sha256(rebuilt).hexdigest(), 'request_digest': digest(request)}
    from .review_failed_request_history import find_historical_request
    historical = find_historical_request(records, artifacts, invocation, kind=kind)
    if historical is not None:
        return historical
    raise ResearchError('record_request_changed', 'The recorded invocation request no longer rebuilds byte for byte',
                        {'kind': kind, 'invocation_id': invocation['id']})


def check_reconstruction(store):
    snapshot = store.snapshot()
    records = snapshot['records']
    if records.get('review_output_correction_invocation') and not hasattr(records, 'read_snapshot'):
        history = _RecordHistory()
        with store._connection() as connection:
            _validate(connection, history=history)
        records = _RecordedSnapshot(records, history=history, revision=snapshot['revision'])
    artifacts = Evaluation(records, store.build_artifact_store())
    result = {}
    for kind in ('review_probe_invocation', 'review_invocation', 'review_output_correction_invocation'):
        for identifier in sorted(records.get(kind, {})):
            invocation = records[kind][identifier]
            result[kind + ':' + identifier] = rebuild_invocation(records, artifacts, invocation, kind=kind)
    for kind in ('review_task_dispatch', 'review_execution_plan'):
        for identifier in sorted(records.get(kind, {})):
            record = records[kind][identifier]
            assignment_id = record.get('assignment_id')
            if assignment_id is None:
                assignment_id = next((row['key'] for row in record['dependencies']
                                      if row['kind'] == 'review_assignment'), None)
            if assignment_id is None:
                raise ResearchError('qualification_unavailable', 'A frozen request lacks its assignment',
                                    {'step': 'reconstruction', 'reason': kind + ':' + identifier})
            assignment = records['review_assignment'][assignment_id]
            result[kind + ':' + identifier] = rebuild_staged_request(records, artifacts, assignment, record)
    return {'invocations': result}


def rebuild_staged_request(records, artifacts, assignment, record):
    """Rebuild an immutable dispatch or plan, including unaccepted calls."""
    from .review_staged_protocol import build_assigned_request
    route = records['review_route'][assignment['route_id']]
    packet = protocol._read_json(artifacts, assignment['packet'])
    request = build_assigned_request(artifacts, route, assignment, packet)
    rebuilt = json.dumps(request, sort_keys=True, ensure_ascii=False, allow_nan=False).encode()
    if (digest(request) != record['request_digest']
            or record.get('request') and artifacts.read(record['request']) != rebuilt):
        raise ResearchError('record_request_changed', 'A frozen staged request no longer rebuilds byte for byte',
                            {'assignment_id': assignment['id'], 'id': record['id']})
    return {'sha256': hashlib.sha256(rebuilt).hexdigest(), 'request_digest': digest(request)}


def check_authentication(store):
    snapshot = store.snapshot()
    records = snapshot['records']
    from .literature import check_search_completion_pins
    completions = check_search_completion_pins(records)
    artifacts = Evaluation(records, store.build_artifact_store())
    from .literature import check_search_row_dispositions
    row_dispositions = check_search_row_dispositions(records, artifacts)
    from .review_state_evaluation import runtime_scope
    with runtime_scope(records, artifacts):
        for assignment in records.get('review_assignment', {}).values():
            validate_context_bindings(records, artifacts, assignment)
        attempts = {}
        for identifier, attempt in sorted(records.get('review_attempt', {}).items()):
            assignment = records['review_assignment'][attempt['assignment_id']]
            # Failed/imported observations legitimately return False. That is the
            # authentication result, never a requirement to manufacture readiness.
            attempts[identifier] = describe_observation(records, artifacts, assignment, attempt)
        probes = {}
        for identifier, probe in sorted(records.get('review_route_probe', {}).items()):
            probes[identifier] = describe_probe_observation(records, artifacts, probe)
        corrections = {}
        for identifier, observation in sorted(records.get('review_output_correction', {}).items()):
            invocation = records['review_output_correction_invocation'][identifier]
            corrections[identifier] = describe_correction_observation(records, artifacts, invocation, observation)
        captures = {}
        from .review_call_capture import read_call_observation
        from .review_task_execution import read_call_kinds, rebuild_call_payload
        for identifier, captured in sorted(records.get('review_call_observation', {}).items()):
            invocation_kind, _ = read_call_kinds(captured['operation'])
            payload = rebuild_call_payload(captured['operation'],
                                           records[invocation_kind][captured['invocation_id']])
            invocation, observation = read_call_observation(
                records, artifacts, captured['operation'], payload, captured['request_id'])
            if captured['operation'] == 'review.invoke':
                assignment = records['review_assignment'][invocation['assignment_id']]
                attempt = dict(observation, id=invocation['id'], assignment_id=assignment['id'],
                               origin=captured['origin'], packet_digest=invocation['packet_digest'],
                               prompt_hash=invocation['prompt_hash'], recorded_revision=captured['recorded_revision'])
                captures[identifier] = describe_observation(records, artifacts, assignment, attempt)
            elif captured['operation'] == 'review.route_probe':
                captures[identifier] = describe_probe_observation(records, artifacts, dict(invocation, **observation))
            else:
                captures[identifier] = describe_correction_observation(records, artifacts, invocation, observation)
        for identifier, captured in sorted(records.get('review_observation', {}).items()):
            plan = records['review_execution_plan'][captured['plan_id']]
            assignment_id = next((row['key'] for row in plan['dependencies']
                                  if row['kind'] == 'review_assignment'), None)
            if assignment_id is None:
                captures[identifier] = {'authenticated': False, 'status': captured['observation']['status']}
                continue
            assignment = records['review_assignment'][assignment_id]
            attempt = dict(captured['observation'], id=identifier, assignment_id=assignment_id,
                           origin=captured['origin'], reservation_id=identifier,
                           recorded_revision=captured['recorded_revision'])
            captures[identifier] = describe_observation(records, artifacts, assignment, attempt)
        assignments = {}
        for identifier in sorted(records.get('review_assignment', {})):
            state = protocol.assignment_state(records, artifacts, identifier)
            assignments[identifier] = {'ready': state['ready'], 'attempt_id': state.get('attempt_id'),
                                       'refusal_codes': sorted(row['code'] for row in state['obligations'])}
        links = check_acceptance_reviews(records, artifacts)
        findings = check_openness_findings(records, artifacts)
    result = {'attempts': attempts, 'assignments': assignments, 'probes': probes,
              'captures': captures, 'corrections': corrections}
    if links:
        result['acceptance_reviews'] = links
    if findings:
        result['openness_findings'] = findings
    from .acquisition import check_supplied_sources
    supplied_texts = check_supplied_sources(records)
    if completions:
        result['search_completions'] = completions
    if row_dispositions:
        result['search_row_dispositions'] = row_dispositions
    if supplied_texts:
        result['supplied_texts'] = supplied_texts
    return result


def check_openness_findings(records, artifacts):
    """Validate each stored minimum under its version and read that finding's obligations."""
    from .openness_minimum import validate_minimum
    from .problem_openness import assess_openness
    findings = {}
    for identifier, finding in sorted(records.get('problem_openness', {}).items()):
        minimum = finding.get('minimum')
        if minimum is not None:
            validate_minimum(minimum)
        # The ordinary reader selects the latest finding. Qualify older findings
        # too, against today's statement and evidence, without rewriting them.
        selected = records.copy()
        selected['problem_openness'] = {identifier: finding}
        findings[identifier] = dict(
            minimum_version=None if minimum is None else minimum['schema_version'],
            obligations=assess_openness(selected, artifacts))
    return findings


def check_acceptance_reviews(records, artifacts):
    """Qualify each acceptance link against its attested series and observed final."""
    from . import openness_reading, review_parts, review_parts_native
    from .native_review import ATTESTATION_PREFIX
    verified = {}
    for identifier, link in sorted(records.get('native_acceptance_review', {}).items()):
        review = link['review']
        assignment_id = review['assignment_id']
        assignment = records.get('review_assignment', {}).get(assignment_id)
        final = assignment
        if assignment is not None:
            if 'reading_chain' in assignment:
                final = openness_reading.find_final_assignment(records, artifacts, assignment_id)
            elif (review_parts.KEY in assignment
                  or (protocol.find_replacement(records, assignment) or {}).get('capacity_replacement_of') == assignment_id):
                final = review_parts_native.find_final_assignment(records, artifacts, assignment_id)
        observed = protocol.assignment_state(records, artifacts, final['id']) if final is not None else {}
        if final is not None and final.get('review_parts', {}).get('protocol') == 'exactory-review-parts-v3':
            from .review_composite import read_final_output
            output, composite = read_final_output(records, artifacts, final)
            if composite is not None:
                binding = dict(id=composite['id'], digest=digest(composite))
                if review.get('composite') != binding:
                    raise ResearchError('record_acceptance_review_changed',
                                        'The composite binding of a native_acceptance_review record does not '
                                        'match the store. The record links an accepted result of a math-solver '
                                        'objective to the review that accepted it, and the final of that review '
                                        'was written in pages and composed by the harness. review.composite of '
                                        'the record is absent, or its id or digest differs from the composite of '
                                        'the final turn. record-check changed nothing. Report link_id and '
                                        'acceptance_id of the details with the failed step.',
                                        {'link_id': identifier, 'acceptance_id': link['acceptance_id']})
                observed = dict(observed, output=output, output_digest=digest(output))
        key = {name: link[name] for name in ('attack_root', 'objective_id', 'acceptance_digest')}
        if (identifier != digest(key) or final is None or final['role'] != 'native_math'
                or final['id'] != review['final_assignment_id'] or not observed.get('ready')
                or observed.get('attempt_id') != review['attempt_id']
                or observed.get('output_digest') != review['output_digest']
                or observed['output'].get('reviewer', {}).get('attestation_id') != ATTESTATION_PREFIX + assignment_id):
            raise ResearchError('record_acceptance_review_changed',
                                'A native_acceptance_review record does not match the review that it links. The '
                                'record links an accepted result of a math-solver objective to the final turn of '
                                'the review that accepted it. In this store, at least one of three things is wrong. '
                                '(1) That turn is missing, is not a native mathematical review, or is not ready. '
                                '(2) Its id, attempt, output digest or reviewer attestation differs from the '
                                'record. (3) The key of the record is not the digest of its attack_root, '
                                'objective_id and acceptance_digest. record-check changed nothing. Report link_id '
                                'and acceptance_id of the details with the failed step.',
                                {'link_id': identifier, 'acceptance_id': link['acceptance_id']})
        verified[identifier] = review
    from .problem_openness_reviews import validate_bound_results
    for finding in records.get('problem_openness', {}).values():
        validate_bound_results(finding.get('minimum', {}), records, artifacts)
    return verified


def describe_observation(records, artifacts, assignment, attempt):
    return {'authenticated': protocol.authenticate_attempt(records, artifacts, assignment, attempt),
            'status': attempt['status'], 'origin': attempt.get('origin'),
            'classification': classify_attempt(records, artifacts, attempt)}


def describe_probe_observation(records, artifacts, probe):
    selected = dict(records, review_route_probe={probe['id']: probe})
    state = protocol.route_state(selected, Evaluation(selected, artifacts), probe['route_id'])
    return {'authenticated': state['context_status'] == 'verified_for_route', 'status': probe['status']}


def describe_correction_observation(records, artifacts, invocation, observation):
    from .review_output_correction import _authenticate_observation
    result = {'authenticated': False, 'status': observation['status']}
    if observation['status'] == 'completed':
        try:
            origin = protocol.read_origin(records, artifacts, invocation['recorded_revision'])
            _authenticate_observation(origin.records, origin, invocation, observation)
        except (ResearchError, json.JSONDecodeError) as error:
            if isinstance(error, ResearchError) and error.code == 'record_resource_incomplete':
                raise
            result['error_code'] = error.code if isinstance(error, ResearchError) else 'record_json_invalid'
        else:
            result['authenticated'] = True
    return result


def check_prospective_request(records, artifacts, plan):
    """Validate delivery and preflight only, with no admission or dispatch path."""
    identifier = plan.get('payload', {}).get('assignment_id', plan['head_id'])
    assignment = records['review_assignment'][identifier]
    if assignment.get('staged_review', {}).get('kind') == 'controller':
        task_id = plan.get('payload', {}).get('task_id')
        child = next((row for row in records.get('review_assignment', {}).values()
                      if row.get('staged_review', {}).get('task_id') == task_id), None)
        if child is None:
            raise ResearchError('qualification_unavailable', 'No frozen child request can be checked',
                                {'step': 'continuation', 'reason': 'staged child not assigned'})
        assignment = child
    request = protocol.build_assignment_request(records, artifacts, assignment)
    packet = protocol._read_json(artifacts, assignment['packet'])
    from .review_source_complete import validate
    validate(records, artifacts, assignment, packet)
    protocol.validate_assignment_inventories(records, artifacts, assignment['id'])
    report = review_preflight.build_assignment_report(records, artifacts, assignment, request)
    review_preflight.check_request(report, request, packet=packet, artifacts=artifacts)
    return {'assignment_id': assignment['id'], 'request_digest': digest(request), 'preflight': report}


def describe_capacity_decision(error, plan):
    """Recognize material that cannot finish on the selected route."""
    if (error.code in ('review_parts_frame_too_large', 'review_parts_inventory_too_large',
                       'review_parts_final_too_large', 'review_chain_projection_over_limit')
            or (error.code == 'review_input_too_large'
                and (error.details or {}).get('phase') == 'final_preflight')):
        return {'head_id': plan['head_id'], 'command': plan['command'],
                'code': error.code, 'details': error.details}
    return None


def require_listed_stop(plan):
    """Name the live boundary that still needs a reviewed registry row."""
    if plan.get('code') not in STOP_REGISTRY:
        raise ResearchError('record_unlisted_stop',
            'The code of this stop or handoff has no row in the stop registry, so the harness names no reviewed '
            'next step for it. Report the code and the refused action as a harness defect.', plan)


def _admit_eager_history(records):
    """Refuse large historical columns before a legacy reader can materialize them.

    Root JSON nodes include every original payload, change list and result,
    including values superseded in the current projection. Bound their aggregate
    too, since eager replay and source identity retain multiple decoded values.
    """
    total, largest = records._history.spool.index.execute(
        'SELECT coalesce(sum(end-start),0),coalesce(max(end-start),0) FROM nodes WHERE parent IS NULL'
    ).fetchone()
    if total > 128 * 1024 * 1024 or largest > _BOUNDED_VALUE_BYTES:
        raise _bounded_resource('A legacy consumer requires unsupported eager history')


def check_continuation(store):
    from .cli import OPERATIONS
    snapshot = store.snapshot()
    heads = list_chain_heads(snapshot['records'], store.build_artifact_store())
    chains, decision_stops = [], []
    for head_id in heads:
        actions, executed = [], set()
        chain = {'head_id': head_id, 'actions': actions}
        chains.append(chain)
        while True:
            snapshot = store.snapshot()
            records = snapshot['records']
            artifacts = Evaluation(records, store.build_artifact_store())
            plan = plan_next(records, artifacts, head_id)
            actions.append(plan)
            assignment = records['review_assignment'][head_id]
            if plan['state'] in ('handoff', 'stop'):
                require_listed_stop(plan)
            if assignment['role'] == 'native_math':
                from .native_review import load_packet
                from .openness_reading import is_openness_packet
                native = load_packet(artifacts, assignment['context']['native_packet'], assignment['reviewer_id'])
                if not is_openness_packet(native):
                    chain['boundary'] = 'controller'
                    break
            state = plan['state']
            if state == 'done':
                chain['boundary'] = 'done'
                break
            if state in ('handoff', 'stop'):
                if classify_stop(plan.get('code')) == 'harness_defect':
                    raise ResearchError(plan.get('code') or 'record_unknown_stop',
                                        'Continuation reached an unqualified stop', plan)
                chain['boundary'] = state
                break
            if state in ('run', 'wait', 'resume'):
                if plan.get('command') != 'review-run':
                    raise ResearchError('qualification_unavailable', 'The offline executor refuses this action',
                                        {'step': 'continuation', 'reason': 'Operation outside allowlist: '
                                         + str(plan.get('command'))})
                pending = (state == 'resume' or plan.get('code') in (
                    'review_invocation_pending', 'review_capacity_wait')
                    or plan.get('payload', {}).get('action') in ('accept', 'reconcile'))
                try:
                    chain['request'] = check_prospective_request(records, artifacts, plan)
                except ResearchError as error:
                    if error.code == 'record_resource_incomplete':
                        raise
                    decision = describe_capacity_decision(error, plan)
                    if decision is None:
                        require_listed_stop(dict(plan, code=error.code, error=error.as_dict(),
                            refused_action={key: plan[key] for key in ('command', 'state', 'payload') if key in plan}))
                        raise
                    decision_stops.append(decision)
                    chain['boundary'] = 'decision'
                    break
                chain['boundary'] = 'pending' if pending else state
                break
            if state not in ('continue', 'replace', 'plan', 'record'):
                raise ResearchError('record_unknown_action', 'The planner returned an unknown continuation state', plan)
            command = plan.get('command')
            if command not in LOCAL_OPERATIONS:
                raise ResearchError('qualification_unavailable', 'The offline executor refuses this action',
                                    {'step': 'continuation', 'reason': 'Operation outside allowlist: ' + str(command)})
            position = digest([command, plan['payload'], plan['progress']])
            if position in executed:
                raise ResearchError('review_series_no_progress', 'Offline continuation repeated an unchanged action', plan)
            executed.add(position)
            try:
                if isinstance(store, BoundedStore):
                    _admit_eager_history(records)
                    spool = records._history.spool
                    total, largest = spool.index.execute(
                        'SELECT coalesce(sum(n.end-n.start),0),coalesce(max(n.end-n.start),0) '
                        'FROM current c JOIN nodes n ON n.id=c.node').fetchone()
                    if total > 128 * 1024 * 1024 or largest > 8 * 1024 * 1024:
                        raise _bounded_resource('Offline mutation requires an unsupported eager projection')
                OPERATIONS[command](store, plan['payload'], expected_revision=snapshot['revision'],
                                    request_id='record-check:' + uuid.uuid4().hex)
            except ResearchError as error:
                if error.code == 'record_resource_incomplete':
                    raise
                decision = describe_capacity_decision(error, plan)
                if decision is not None:
                    decision_stops.append(decision)
                    chain['boundary'] = 'decision'
                    break
                current = store.snapshot()['records']
                if current.get('review_output_refusal', {}) != records.get('review_output_refusal', {}):
                    plan['refusal'] = error.as_dict()
                    continue
                require_listed_stop(dict(plan, code=error.code, error=error.as_dict(),
                    refused_action={key: plan[key] for key in ('command', 'state', 'payload') if key in plan}))
                if classify_stop(error.code) != 'harness_defect':
                    from .review_plan_steps import complete_plan
                    terminal = describe_terminal(error.code)
                    terminal['details'].update(error.details or {})
                    assignment = current['review_assignment'][plan['head_id']]
                    terminal = complete_plan(current, artifacts, assignment, terminal)
                    actions.append(terminal)
                    chain['boundary'] = terminal['state']
                    break
                raise
    return {'chains': chains, 'decision_stops': decision_stops}


def read_processor_seconds():
    """Return the processor time of this process plus that of its ended and waited-for child processes."""
    children = resource.getrusage(resource.RUSAGE_CHILDREN)
    return time.process_time() + children.ru_utime + children.ru_stime


def build_reader_timeout_error(reader, budget, details):
    return ResearchError(
        'record_command_timeout',
        f'The {reader} reader did not finish within its budget of {budget:g} seconds of processor time. '
        'record-check decided nothing about the record. Run record-check again with a larger --time-budget.',
        dict(details, budget_seconds=budget))


def run_timed_check(name, check, *, budget=None):
    """Report known record refusals; let implementation defects surface.

    The budget bounds processor time. The time that a reader waits for the machine is not its cost."""
    started, processor_started = time.monotonic(), read_processor_seconds()
    timed = budget is not None and hasattr(signal, 'setitimer')
    stopped = False

    def expire(signum, frame):
        raise _CommandDeadline()

    row = {'step': name, 'status': 'passed'}
    if timed:
        previous_timer = signal.getitimer(signal.ITIMER_PROF)
        previous_handler = signal.signal(signal.SIGPROF, expire)
    try:
        # The timer is disarmed inside the block that catches the deadline, so a SIGPROF that
        # arrives after the reader returns counts as its timeout.
        try:
            if timed:
                signal.setitimer(signal.ITIMER_PROF, budget)
            with describe_tool_timeout():
                _bounded_memory_check()
                row['result'] = check()
                _bounded_memory_check()
        finally:
            if timed:
                signal.setitimer(signal.ITIMER_PROF, 0)
    except _CommandDeadline:
        stopped = True
    except (MemoryError, RecursionError) as error:
        row.update(status='incomplete', error=_bounded_resource(type(error).__name__).as_dict())
    except _CheckEffectRequired as error:
        row.update(status='failed', error={
            'code': 'qualification_unavailable', 'message': 'An external effect is required',
            'details': {'step': name, 'reason': str(error) or 'External tool effect refused'}})
    except (ResearchError, _BoundedResourceIncomplete, json.JSONDecodeError) as error:
        description = (error.as_dict() if isinstance(error, (ResearchError, _BoundedResourceIncomplete)) else
                       {'code': 'record_json_invalid', 'message': str(error)})
        row.update(status='incomplete' if description['code'] == 'record_resource_incomplete' else 'failed',
                   error=description)
    finally:
        if timed:
            signal.signal(signal.SIGPROF, previous_handler)
            signal.setitimer(signal.ITIMER_PROF, *previous_timer)
    row['seconds'] = time.monotonic() - started
    row['processor_seconds'] = read_processor_seconds() - processor_started
    if budget is not None and (stopped or row['processor_seconds'] > budget):
        row.update(status='failed', error=build_reader_timeout_error(name, budget, {
            'command': name, 'processor_seconds': row['processor_seconds'], 'seconds': row['seconds']}).as_dict())
    return row


def build_sandbox_profile(clone, report_directory, source):
    """Deny network, live-record reads and writes outside the two destinations."""
    return '\n'.join((
        '(version 1)', '(allow default)', '(deny network-outbound)',
        '(deny file-read* (subpath ' + json.dumps(str(source.resolve())) + '))',
        '(deny file-write* (require-all (require-not (subpath ' + json.dumps(str(clone.resolve()))
        + ')) (require-not (subpath ' + json.dumps(str(report_directory.resolve()))
        + ')) (require-not (literal "/dev/null"))))',
    ))


def _run_bounded_reader(arguments, *, cwd, env, directory=None):
    """Spool subprocess output before admitting text to qualification readers."""
    from .storage import _BOUNDED_VALUE_BYTES
    directory = directory or _BOUNDED_SPOOL_DIRECTORY.get() or (
        '/private/tmp' if Path('/private/tmp').is_dir() else '/tmp')
    _bounded_memory_check()
    with tempfile.TemporaryFile(dir=directory) as output, tempfile.TemporaryFile(dir=directory) as errors:
        completed = subprocess.run(arguments, cwd=cwd, env=env, stdout=output, stderr=errors)
        values = []
        for source, supplied in ((output, completed.stdout), (errors, completed.stderr)):
            if supplied is not None:
                # Explicit providers can return captured output themselves.
                if len(supplied) > _BOUNDED_VALUE_BYTES:
                    raise _bounded_resource('A qualification subprocess returned oversized output')
                values.append(supplied.decode('utf-8') if isinstance(supplied, bytes) else supplied)
                continue
            if source.seek(0, 2) > _BOUNDED_VALUE_BYTES:
                raise _bounded_resource('A qualification subprocess returned oversized output')
            source.seek(0)
            values.append(source.read().decode('utf-8'))
        return subprocess.CompletedProcess(completed.args, completed.returncode, *values)


def check_math_roots(clone, harness_root, *, time_budget=DEFAULT_TIME_BUDGET_SECONDS):
    """Discover roots on disk, never read or follow the absolute-path registry."""
    results = []
    for directory, directories, files in os.walk(clone, followlinks=False, onerror=raise_tree_error):
        directories[:] = [name for name in directories if not (Path(directory) / name).is_symlink()]
        if Path(directory).name != '.search' or 'tree.json' not in files:
            continue
        root = Path(directory).parent.resolve()
        root.relative_to(clone.resolve())
        for command in ('status', 'next'):
            # The actual search CLI accepts no positional slug. The explicit
            # attack root identifies its one controller, including its slug.
            arguments = [sys.executable, str(harness_root / 'bin/exactory-math'),
                         '--attack-root', str(root), 'search', command, '--json']
            started, processor_started = time.monotonic(), read_processor_seconds()
            # The launcher arms the processor-time timer in place of preexec_fn, which is not safe
            # in a process with threads.
            completed = _run_bounded_reader(
                [sys.executable, '-I', '-c', CPU_TIMER_LAUNCHER_SOURCE, str(time_budget)] + arguments,
                cwd=harness_root,
                env=dict(os.environ, PYTHONDONTWRITEBYTECODE='1'))
            result = {'attack_root': str(root), 'command': arguments, 'returncode': completed.returncode,
                      'seconds': time.monotonic() - started,
                      'processor_seconds': read_processor_seconds() - processor_started}
            if completed.returncode == -signal.SIGPROF or result['processor_seconds'] > time_budget:
                raise build_reader_timeout_error('exactory-math search ' + command, time_budget, {
                    key: result[key] for key in ('attack_root', 'command', 'processor_seconds', 'seconds')})
            if completed.returncode:
                raise ResearchError('record_math_read_failed', 'Math reader refused the cloned controller',
                                    dict(result, stderr=completed.stderr, stdout=completed.stdout))
            result['result'] = json.loads(completed.stdout)
            results.append(result)
    return results


def check_report(store, *, time_budget=DEFAULT_TIME_BUDGET_SECONDS):
    from .cli import status_report
    from .report_views import next_summary, obligations_page
    commands = {}
    for command in ('status', 'next', 'obligations'):
        def read_command():
            report = status_report(store)
            if command == 'next':
                return next_summary(report)
            if command == 'obligations':
                codes = sorted({row['code'] for row in report['obligations']}) or ['review_output_pending']
                return [obligations_page(report, code, limit=50, cursor=None) for code in codes]
            return report
        result = run_timed_check(command, read_command, budget=time_budget)
        # Keep reports bounded without dropping their timing or refusal.
        result.pop('result', None)
        commands[command] = result
    math = run_timed_check('math', lambda: check_math_roots(
        store.root, Path(__file__).resolve().parents[1], time_budget=time_budget))
    return {'commands': commands, 'math': math,
            'ready': math['status'] == 'passed' and all(row['status'] == 'passed' for row in commands.values())}


def read_ending_files(workspace):
    """Read workspace receipts even when the database cannot be qualified."""
    from .artifacts import _Workspace
    from .workspace import read_file, strict_json
    from .review_series import ENDING_RECEIPTS_DIRECTORY, classify_series_ending
    result = []
    try:
        with _Workspace(workspace).directory(ENDING_RECEIPTS_DIRECTORY) as directory:
            names = sorted(name for name in os.listdir(directory) if name.endswith('.json'))
    except FileNotFoundError:
        return result
    except BaseException as error:
        return [dict(place='workspace', path=ENDING_RECEIPTS_DIRECTORY, finding='record_json_invalid',
                     error=error.as_dict() if isinstance(error, ResearchError) else dict(message=str(error)))]
    for name in names:
        path = ENDING_RECEIPTS_DIRECTORY + '/' + name
        try:
            line = strict_json(read_file(workspace, path))
            if (not isinstance(line, dict) or not isinstance(line.get('code'), str) or not line['code']
                    or not isinstance(line.get('head_id'), str) or not line['head_id']
                    or line.get('state') not in ('done', 'stop', 'handoff', 'wait')
                    or not isinstance(line.get('details', {}), dict)
                    or (line.get('revision') is not None and type(line['revision']) is not int)):
                raise ValueError('This file does not have the shape of a retained series ending. Inspect the '
                                 'file. head_id and code are nonempty strings, and state is done, stop, handoff '
                                 'or wait. details is an object when present, and revision is absent, null or '
                                 'an integer.')
            retained_at = line.get('details', {}).get('receipt', {}).get('retained_at')
            if retained_at is None:
                retained_at = os.stat(Path(workspace) / path, follow_symlinks=False).st_mtime_ns
            if type(retained_at) is not int or retained_at < 0:
                raise ValueError('The retention time of this ending is not a non-negative integer. Inspect '
                                 'details.receipt.retained_at when it is set, and the modification time of the '
                                 'file when it is absent or null.')
            result.append(dict(place='workspace', path=path, id=None, assignment_id=line['head_id'],
                state=line['state'], code=line['code'], stop_class=classify_series_ending(line),
                listed=line['code'] in STOP_REGISTRY, refused_action=line.get('details', {}).get('refused_action'),
                recorded_revision=line.get('revision'),
                _retained_at=retained_at))
        except BaseException as error:
            result.append(dict(place='workspace', path=path, finding='record_json_invalid',
                error=error.as_dict() if isinstance(error, ResearchError) else dict(message=str(error))))
    return result


def describe_series_stops(records, files=()):
    """List retained endings independently of whether continuation repeats them."""
    from .review_series import classify_series_ending
    result = []
    for row in records.get('review_series_stop', {}).values():
        result.append(dict(place='store', id=row['id'], path=None, assignment_id=row['assignment_id'],
            state=row['plan']['state'], code=row['code'], stop_class=classify_series_ending(row['plan']),
            listed=row['code'] in STOP_REGISTRY,
            refused_action=row['plan'].get('details', {}).get('refused_action'),
            recorded_revision=row['recorded_revision'],
            _retained_at=row['plan'].get('details', {}).get('receipt', {}).get('retained_at', 0)))
    result.extend(dict(row) for row in files)
    endings = sorted((row for row in result if 'code' in row),
                     key=lambda row: (row.get('_retained_at', 0), row.get('recorded_revision') or -1,
                                      row.get('path') or row.get('id')))
    latest = {row['assignment_id']: row for row in endings}
    retained = [row for row in endings if row is latest[row['assignment_id']] or not row['listed']]
    retained.extend(row for row in result if 'code' not in row)
    for row in retained:
        row.pop('_retained_at', None)
        if row.get('listed') is False:
            row['finding'] = 'record_unlisted_stop'
        elif 'code' in row:
            row.pop('finding', None)
    return retained


def qualify_snapshot(clone, report, *, spool_directory=None):
    # The worker's TMPDIR is its allowed report directory. Direct checks use the
    # system temporary area. Neither stores derived state inside the source.
    directory = spool_directory or (os.environ.get('TMPDIR') if 'workspace' not in report else None)
    if directory is None:
        directory = '/private/tmp' if Path('/private/tmp').is_dir() else '/tmp'
    source = Path(report['workspace']).resolve() if 'workspace' in report else None
    selected = Path(directory).resolve()
    if source is not None and (selected == source or source in selected.parents):
        raise ResearchError('unsafe_path', 'Bounded reader storage must be outside the source workspace')
    token = _BOUNDED_SPOOL_DIRECTORY.set(selected)
    try:
        return _qualify_snapshot(clone, report)
    finally:
        _BOUNDED_SPOOL_DIRECTORY.reset(token)


def _qualify_snapshot(clone, report):
    store = OfflineStore(clone, report['local_reads'])
    if 'series_stops' not in report:
        report['series_stops'] = describe_series_stops(store.read_kinds(('review_series_stop',))[2])
    with confine_local_reads(clone):
        for name, check in (('integrity', check_integrity), ('reconstruction', check_reconstruction),
                            ('authentication', check_authentication), ('continuation', check_continuation),
                            ('report', lambda store: check_report(
                                store, time_budget=report.get('time_budget_seconds', DEFAULT_TIME_BUDGET_SECONDS)))):
            store.current_step = name
            row = run_timed_check(name, lambda: check(store))
            if name == 'report' and row['status'] == 'passed' and not row['result']['ready']:
                row.update(status='failed', error={
                    'code': 'record_report_failed', 'message': 'One or more record readers failed qualification'})
            report['steps'].append(row)
            if row['status'] != 'passed':
                break
    report['ready'] = (len(report['steps']) == 6
                       and all(row['status'] == 'passed' for row in report['steps'])
                       and report['steps'][-1]['result']['ready']
                       and not any(row.get('finding') or row.get('status') == 'not_read' for row in report['series_stops']))
    return report


def check_isolated_snapshot(clone, source, report, report_directory):
    """Apply the macOS profile before running any qualification readers."""
    executable = Path('/usr/bin/sandbox-exec')
    if sys.platform != 'darwin':
        report['isolation_reason'] = 'sandbox-exec is available only on macOS'
        return qualify_snapshot(clone, report, spool_directory=report_directory)
    try:
        executable.stat()
    except OSError as error:
        report['isolation_reason'] = 'sandbox-exec is unavailable: ' + str(error)
        return qualify_snapshot(clone, report, spool_directory=report_directory)
    profile = build_sandbox_profile(clone, report_directory, source)
    try:
        probe = subprocess.run([str(executable), '-p', profile, '/usr/bin/true'],
                               capture_output=True, text=True, timeout=15,
                               cwd=Path(__file__).resolve().parents[1])
    except (OSError, subprocess.TimeoutExpired) as error:
        report['isolation_reason'] = 'sandbox-exec could not apply its profile: ' + str(error)
        return qualify_snapshot(clone, report, spool_directory=report_directory)
    if probe.returncode:
        report['isolation_reason'] = probe.stderr.strip() or 'sandbox-exec could not apply its profile'
        return qualify_snapshot(clone, report, spool_directory=report_directory)
    report['isolation'] = 'sandbox-exec'
    report_path = report_directory / 'report.json'
    report_path.write_text(json.dumps(report), encoding='utf-8')
    harness_root = Path(__file__).resolve().parents[1]
    completed = _run_bounded_reader([
        str(executable), '-p', profile, sys.executable, '-m', 'research_harness.record_check',
        '--snapshot', str(clone), '--report', str(report_path)], cwd=harness_root,
        directory=report_directory,
        env=dict(os.environ, PYTHONPATH=str(harness_root), PYTHONDONTWRITEBYTECODE='1',
                 TMPDIR=str(report_directory)))
    if completed.returncode:
        raise RuntimeError('Isolated record check failed: ' + completed.stderr)
    if report_path.stat().st_size > 8 * 1024 * 1024:
        raise _bounded_resource('The isolated qualification report requires an oversized decoded value')
    return json.loads(report_path.read_text(encoding='utf-8'))


def check_record(workspace, *, keep_clone=None, isolate=True, time_budget=DEFAULT_TIME_BUDGET_SECONDS):
    """Clone W before opening any SQLite connection; always remove temporary work."""
    if (not isinstance(time_budget, (int, float)) or not math.isfinite(time_budget) or time_budget <= 0
            or time_budget > MAXIMUM_TIME_BUDGET_SECONDS):
        raise ResearchError('invalid_input', 'The time budget must be a finite positive number of seconds, '
                            'at most ' + str(MAXIMUM_TIME_BUDGET_SECONDS))
    source = Path(workspace).resolve(strict=True)
    harness_root = Path(__file__).resolve().parents[1]
    version = json.loads((harness_root / '.claude-plugin/plugin.json').read_text(encoding='utf-8'))['version']
    ending_files = read_ending_files(source)
    report = {'ready': False, 'workspace': str(source), 'steps': [], 'local_reads': [],
              'series_stops': describe_series_stops({}, ending_files),
              'time_budget_seconds': time_budget,
              'isolation': 'unavailable', 'runtime': {
                  'harness_version': version, 'harness_root': str(harness_root),
                  'python_executable': sys.executable, 'python_version': platform.python_version()}}
    # gettempdir probes candidates by creating a file. Validate the paths before
    # choosing one, so a TMPDIR inside W receives no probe or transient write.
    candidates = [Path(value).resolve() for value in
                  (os.environ.get('TMPDIR'), os.environ.get('TEMP'), os.environ.get('TMP')) if value]
    candidates.append(Path('/tmp').resolve())
    temporary_parent = None
    for parent in candidates:
        if parent == source or source in parent.parents:
            continue
        try:
            info = parent.stat()
        except (FileNotFoundError, NotADirectoryError):
            continue
        if stat.S_ISDIR(info.st_mode):
            temporary_parent = parent
            break
    if temporary_parent is None:
        raise ResearchError('unsafe_path', 'No temporary directory is outside the source workspace')
    with tempfile.TemporaryDirectory(prefix='exactory-record-check-', dir=temporary_parent) as temporary:
        report_directory = Path(temporary).resolve()
        clone = Path(keep_clone).resolve() if keep_clone is not None else report_directory / 'workspace'
        if clone == source or source in clone.parents:
            raise ResearchError('unsafe_path', 'The clone must be outside the source workspace')
        try:
            clone.lstat()
        except FileNotFoundError:
            pass
        else:
            raise ResearchError('unsafe_path', 'The clone destination must not exist')
        report['clone'] = str(clone)
        failures = []
        started, processor_started = time.monotonic(), read_processor_seconds()
        for attempt in range(SNAPSHOT_ATTEMPTS):
            try:
                copy_snapshot(source, clone)
                result = check_snapshot(clone)
            except FileExistsError as error:
                raise ResearchError('unsafe_path', 'The clone destination appeared before copying; '
                                    'its existing content was preserved') from error
            except (ResearchError, _BoundedResourceIncomplete, json.JSONDecodeError, OSError, shutil.Error) as error:
                if isinstance(error, (ResearchError, _BoundedResourceIncomplete)) and error.code == 'record_resource_incomplete':
                    report['steps'].append({'step': 'snapshot', 'status': 'incomplete',
                                            'seconds': time.monotonic() - started,
                                            'processor_seconds': read_processor_seconds() - processor_started,
                                            'error': error.as_dict()})
                    report['series_stops'].append(dict(place='store', status='not_read',
                        error=error.as_dict(), message=STORE_ENDINGS_NOT_READ_MESSAGE))
                    return report
                failures.append(error.as_dict() if isinstance(error, ResearchError) else
                                {'code': type(error).__name__, 'message': str(error)})
                try:
                    clone.lstat()
                except FileNotFoundError:
                    pass
                else:
                    shutil.rmtree(clone)
            else:
                report['steps'].append({'step': 'snapshot', 'status': 'passed',
                                        'seconds': time.monotonic() - started,
                                        'processor_seconds': read_processor_seconds() - processor_started,
                                        'result': dict(result, attempts=attempt + 1)})
                break
        else:
            report['steps'].append({'step': 'snapshot', 'status': 'failed',
                                    'seconds': time.monotonic() - started,
                                    'processor_seconds': read_processor_seconds() - processor_started, 'error': {
                                        'code': 'record_snapshot_inconsistent',
                                        'message': 'No consistent snapshot after three copies',
                                        'details': {'attempts': failures}}})
            report['series_stops'].append(dict(place='store', status='not_read',
                error=report['steps'][-1]['error'], message=STORE_ENDINGS_NOT_READ_MESSAGE))
            return report
        report['series_stops'] = describe_series_stops(
            OfflineStore(clone).read_kinds(('review_series_stop',))[2], ending_files)
        if isolate:
            return check_isolated_snapshot(clone, source, report, report_directory)
        report['isolation_reason'] = 'Isolation disabled by the in-process caller'
        return qualify_snapshot(clone, report, spool_directory=report_directory)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--snapshot', required=True, type=Path)
    parser.add_argument('--report', required=True, type=Path)
    args = parser.parse_args(argv)
    report = json.loads(args.report.read_text(encoding='utf-8'))
    result = qualify_snapshot(args.snapshot, report, spool_directory=args.report.parent)
    with args.report.open('w', encoding='utf-8') as output:
        json.dump(result, output, ensure_ascii=False, allow_nan=False)


if __name__ == '__main__':
    main()
