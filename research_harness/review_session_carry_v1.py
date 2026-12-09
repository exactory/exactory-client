"""Pure carry planning from protocol-authenticated observations.

Integration contract for T203 and T205
====================================
The ``records`` argument must implement ``authenticate_carry_state(artifacts,
predecessor_id, revision=...)``. It returns assignment, inventory, plan, state,
state_digest, completed and, for results, currency. The state contains selected
turns, verified excerpts, resolved request intervals and interim objections.
Each terminal request supplies its authenticated request_satisfied outcome.
The adapter must authenticate each native assignment, selected attempt, packet,
request, output and acceptance under its recorded protocol at that revision.
An explicit delivery_only acceptance can project a historically authenticated
observed request while granting no credit to its refused answer's context.
It must recursively authenticate inherited carry before returning carried_turns
or inherited requests. Refusal-specific delivery treatment belongs there.
These functions never treat a stored output as proof of acceptance.

Each native turn supplies assignment and attempt bindings, packet/request/output
artifact references, packet/inventory/plan/state digests, acceptance and resolved
deliveries. Deliveries use inventory-local unit handles and Unicode offsets.
The adapter retains protocol-specific validation of those delivery projections.
This module independently checks artifact bytes, binding agreement and ranges.

The successor's pinned plan contains ``carry`` with transition_protocol,
admission_revision, predecessor_assignment_id and successor (id and identity).
Its targets have handle, key and meaning. Its allocation pins notes and each
target's excerpts budget in native serialized characters, using the pinned
route_class and limits.output_tokens. Inventories use the
stable-unit contract, with explicit representation on each unit. Optional
carry_mappings identify v4 children by old_unit, new_unit and typed old_path.
The authenticated predecessor inventory must bind each structural_occurrences
entry by unit, path, stable_key and source_identity. A successor mapping cannot
declare that correspondence. Optional predecessor carry_aliases authenticate
transfers between both stable keys and both source identities.

T203 publishes generated artifacts, binds inventory and plan through the existing
session_chain and capacity_plan references, dispatches the recorded transition,
and applies the returned state. No runtime integration or historical reader is
changed here. A missing adapter is an explicit refusal, never a fallback.
"""

from __future__ import annotations

import copy
import hashlib
import json
import math

from .evidence import digest
from .errors import ResearchError
from .problem_openness import serialize_record
from .review_route_capacity import measure_capacity_value


PROTOCOL = 'review-session-carry-v1'
TRANSITIONS = ('result-review-refresh-v1', 'bar-source-completion-v1')
NATIVE_PROTOCOLS = ('exactory-independent-review-sources-v4', 'exactory-independent-review-sources-v5')
IDENTITY_FIELDS = ('subject', 'role', 'reviewer_id', 'author_id', 'slot_id')


def require(condition, reason):
    if not condition:
        raise ResearchError('review_carry_unverified', 'Carried material could not be authenticated.',
                            {'reason': reason})


def fields(value, names, reason):
    require(isinstance(value, dict) and all(name in value for name in names), reason)
    return value


def rows(value, reason):
    require(isinstance(value, list), reason)
    return value


def text_value(value, reason):
    require(isinstance(value, str) and bool(value.strip()), reason)
    return value


def _require_canonical_json(value, reason):
    """Reject values that cannot retain their identity in canonical UTF-8 JSON."""
    active = set()

    def reject(cause):
        raise ResearchError('review_carry_unverified', 'Invalid carry input.',
                            {'reason': reason, 'json_reason': cause})

    def visit(item):
        kind = type(item)
        if item is None or kind in (bool, int):
            return
        if kind is float:
            if not math.isfinite(item):
                reject('nonfinite_float')
            return
        if kind is str:
            try:
                item.encode('utf-8')
            except UnicodeError:
                reject('invalid_unicode')
            return
        if kind not in (list, dict):
            reject('unsupported_type')
        identity = id(item)
        if identity in active:
            reject('circular_reference')
        active.add(identity)
        try:
            if kind is dict:
                for key, child in item.items():
                    if type(key) is not str:
                        reject('non_string_key')
                    visit(key)
                    visit(child)
            else:
                for child in item:
                    visit(child)
        finally:
            active.remove(identity)

    try:
        visit(value)
    except RecursionError:
        reject('nesting_too_deep')


def json_value(value, reason):
    _require_canonical_json(value, reason)
    try:
        json.dumps(value, sort_keys=True, allow_nan=False)
    except (TypeError, ValueError, RecursionError) as error:
        raise ResearchError('review_carry_unverified', 'Invalid carry input.',
                            {'reason': reason, 'json_reason': 'serialization_failed'}) from error


def validate_reference(reference):
    fields(reference, ('sha256', 'size', 'media_type'), 'invalid_artifact_reference')
    for name in ('sha256', 'media_type'):
        text_value(reference[name], 'invalid_artifact_reference')
    require(type(reference['size']) is int and reference['size'] >= 0, 'invalid_artifact_reference')


def validate_descriptor(body):
    fields(body, ('sha256', 'representation', 'media_type', 'bytes', 'characters'), 'invalid_body_descriptor')
    for name in ('sha256', 'representation', 'media_type'):
        text_value(body[name], 'invalid_body_descriptor')
    for name in ('bytes', 'characters'):
        require(type(body[name]) is int and body[name] >= 0, 'invalid_body_descriptor')


def unit_descriptor(unit):
    fields(unit, ('artifact', 'sha256', 'characters', 'representation'), 'invalid_unit_descriptor')
    validate_reference(unit['artifact'])
    body = dict(sha256=unit['sha256'], representation=unit['representation'],
                media_type=unit['artifact']['media_type'], bytes=unit['artifact']['size'],
                characters=unit['characters'])
    validate_descriptor(body)
    require(unit['sha256'] == unit['artifact']['sha256'], 'unit_body_mismatch')
    return body


def validate_path(path):
    require(isinstance(path, (list, tuple)), 'invalid_structural_path')
    require(all(type(key) is str or (type(key) is int and key >= 0) for key in path),
            'invalid_structural_path')


def validate_inventory(inventory):
    fields(inventory, ('units',), 'invalid_inventory')
    json_value(inventory, 'invalid_inventory')
    handles, keys = set(), set()
    for unit in rows(inventory['units'], 'invalid_inventory_units'):
        fields(unit, ('handle', 'key', 'identity', 'required', 'phase'), 'invalid_inventory_unit')
        text_value(unit['handle'], 'invalid_unit_handle')
        require(unit['key'] is not None and unit['identity'] is not None
                and _source(unit) is not None, 'invalid_unit_identity')
        require(type(unit['required']) is bool, 'invalid_required_flag')
        text_value(unit['phase'], 'invalid_unit_phase')
        unit_descriptor(unit)
        if 'required_intervals' in unit:
            normalize_intervals(unit['required_intervals'])
        key = digest(unit['key'])
        require(unit['handle'] not in handles and key not in keys, 'duplicate_unit_identity')
        handles.add(unit['handle'])
        keys.add(key)
    selectors = inventory.get('selectors', {})
    require(isinstance(selectors, dict) and all(isinstance(key, str) and isinstance(value, str)
            for key, value in selectors.items()), 'invalid_inventory_selectors')
    for mapping in rows(inventory.get('carry_mappings', []), 'invalid_structural_mappings'):
        fields(mapping, ('old_unit', 'new_unit', 'old_path'), 'invalid_structural_mapping')
        text_value(mapping['old_unit'], 'invalid_structural_mapping')
        text_value(mapping['new_unit'], 'invalid_structural_mapping')
        validate_path(mapping['old_path'])
    occurrences = set()
    for entry in rows(inventory.get('structural_occurrences', []), 'invalid_structural_occurrences'):
        fields(entry, ('unit', 'path', 'stable_key', 'source_identity'), 'invalid_structural_occurrence')
        text_value(entry['unit'], 'invalid_structural_occurrence')
        validate_path(entry['path'])
        require(entry['unit'] in handles and entry['stable_key'] is not None
                and entry['source_identity'] is not None, 'invalid_structural_occurrence')
        key = (entry['unit'], tuple(entry['path']))
        require(key not in occurrences, 'duplicate_structural_occurrence')
        occurrences.add(key)
    for alias in rows(inventory.get('carry_aliases', []), 'invalid_carry_aliases'):
        names = ('old_stable_key', 'new_stable_key', 'old_source_identity', 'new_source_identity')
        fields(alias, names, 'invalid_carry_alias')
        require(all(alias[name] is not None for name in names), 'invalid_carry_alias')


def validate_targets(targets):
    json_value(targets, 'invalid_targets')
    for target in rows(targets, 'invalid_targets'):
        fields(target, ('handle', 'key', 'meaning'), 'invalid_target')
        text_value(target['handle'], 'invalid_target_handle')


def validate_plan(plan):
    fields(plan, ('targets', 'route_class', 'limits', 'allocation'), 'invalid_plan')
    json_value(plan, 'invalid_plan')
    read_plan_binding(plan)
    validate_targets(plan['targets'])
    route = fields(plan['route_class'], ('adapter', 'model', 'effort'), 'invalid_route_class')
    text_value(route['adapter'], 'invalid_route_adapter')
    text_value(route['model'], 'invalid_route_model')
    require(route['effort'] is None or isinstance(route['effort'], str), 'invalid_route_effort')
    limits = fields(plan['limits'], ('output_tokens',), 'invalid_limits')
    tokens = fields(limits['output_tokens'], ('value',), 'invalid_output_limit')['value']
    require(type(tokens) is int and tokens > 0, 'invalid_output_limit')
    allocation = fields(plan['allocation'], ('notes', 'targets'), 'invalid_allocation')
    require(type(allocation['notes']) is int and allocation['notes'] >= 0, 'invalid_notes_allocation')
    for target in rows(allocation['targets'], 'invalid_target_allocation'):
        fields(target, ('handle', 'excerpts'), 'invalid_target_allocation')
        text_value(target['handle'], 'invalid_target_allocation')
        require(type(target['excerpts']) is int and target['excerpts'] >= 0, 'invalid_target_allocation')


def validate_delivery(row):
    fields(row, ('unit', 'start', 'end'), 'invalid_delivery')
    text_value(row['unit'], 'invalid_delivery_unit')
    normalize_intervals([[row['start'], row['end']]])


def validate_range(row):
    fields(row, ('old_unit', 'old_body', 'old_stable_key', 'old_path', 'old_start', 'old_end',
                 'new_unit', 'new_body', 'new_stable_key', 'source_identity', 'new_start', 'new_end',
                 'span_sha256'), 'invalid_range_receipt')
    text_value(row['old_unit'], 'invalid_range_receipt')
    text_value(row['new_unit'], 'invalid_range_receipt')
    validate_descriptor(row['old_body'])
    validate_descriptor(row['new_body'])
    validate_path(row['old_path'])
    normalize_intervals([[row['old_start'], row['old_end']]])
    normalize_intervals([[row['new_start'], row['new_end']]])
    text_value(row['span_sha256'], 'invalid_range_receipt')


def validate_request_mapping(mapping):
    fields(mapping, ('unit', 'stable_key', 'body', 'source_identity', 'intervals'), 'invalid_request_mapping')
    json_value(mapping, 'invalid_request_mapping')
    text_value(mapping['unit'], 'invalid_request_mapping')
    validate_descriptor(mapping['body'])
    normalize_intervals(mapping['intervals'])


def verify_request_mapping(mapping, unit):
    validate_request_mapping(mapping)
    fields(unit, ('key', 'identity'), 'invalid_inventory_unit')
    require(mapping['body'] == unit_descriptor(unit), 'request_mapping_body_mismatch')
    require(mapping['stable_key'] == unit['key'] and mapping['source_identity'] == _source(unit),
            'request_mapping_identity_mismatch')
    require(all(end <= unit['characters'] for _, end in normalize_intervals(mapping['intervals'])),
            'request_range_mismatch')


def validate_mapped_request(row):
    fields(row, ('original_request_id', 'request_uid', 'original_request', 'origin_assignment_id',
                 'origin_attempt_id', 'current_mapping', 'remaining_intervals', 'processing_status',
                 'status', 'request_satisfied', 'request_complete', 'settlement_provenance'),
           'invalid_request_receipt')
    json_value(row, 'invalid_request_receipt')
    for name in ('original_request_id', 'request_uid', 'origin_assignment_id', 'origin_attempt_id'):
        text_value(row[name], 'invalid_request_receipt')
    fields(row['original_request'], ('id', 'kind'), 'invalid_original_request')
    text_value(row['original_request']['id'], 'invalid_original_request')
    text_value(row['original_request']['kind'], 'invalid_original_request')
    require(row['processing_status'] in ('pending', 'terminal'), 'unknown_request_processing_status')
    require(type(row['request_satisfied']) is bool and type(row['request_complete']) is bool,
            'invalid_request_outcome')
    normalize_intervals(row['remaining_intervals'])
    if row['current_mapping'] is not None:
        validate_request_mapping(row['current_mapping'])


def validate_manifest(manifest):
    fields(manifest, ('protocol', 'inventory_digest', 'turns', 'request_mappings'), 'invalid_carry_manifest')
    json_value(manifest, 'invalid_carry_manifest')
    for turn in rows(manifest['turns'], 'invalid_carried_turns'):
        fields(turn, ('ranges',), 'invalid_carried_turn')
        for row in rows(turn['ranges'], 'invalid_carried_ranges'):
            validate_range(row)
    for row in rows(manifest['request_mappings'], 'invalid_request_mappings'):
        validate_mapped_request(row)


def validate_state(state):
    fields(state, (), 'invalid_state')
    json_value(state, 'invalid_state')
    for row in rows(state.get('deliveries', []), 'invalid_deliveries'):
        validate_delivery(row)
    for row in rows(state.get('requests', []), 'invalid_requests'):
        if isinstance(row, dict) and 'original_request' in row:
            validate_mapped_request(row)
        else:
            fields(row, ('assignment_id', 'attempt_id', 'request', 'processing_status',
                         'settlement_provenance'), 'invalid_native_request')
            text_value(row['assignment_id'], 'invalid_native_request')
            text_value(row['attempt_id'], 'invalid_native_request')
            fields(row['request'], ('id', 'kind'), 'invalid_native_request')
            text_value(row['request']['id'], 'invalid_native_request')
            text_value(row['request']['kind'], 'invalid_native_request')
            require(row.get('unit') is None or isinstance(row['unit'], str), 'invalid_request_unit')
            normalize_intervals(row.get('intervals', []))
    for name in ('carried_notes', 'interim_objections', 'historical_excerpt_map'):
        for row in rows(state.get(name, []), 'invalid_' + name):
            fields(row, (), 'invalid_' + name)
    for turn in rows(state.get('carried_turns', []), 'invalid_carried_turns'):
        fields(turn, ('assignment_id', 'attempt_id', 'request_digest', 'output_digest', 'scope', 'ranges'),
               'invalid_carried_turn')
        for row in rows(turn['ranges'], 'invalid_carried_ranges'):
            validate_range(row)
    for entry in rows(state.get('excerpts', []), 'invalid_excerpts'):
        fields(entry, ('handle', 'unit', 'status', 'start', 'end', 'text', 'targets'), 'invalid_excerpt')
        for name in ('handle', 'unit', 'status'):
            text_value(entry[name], 'invalid_excerpt')
        for name in ('assignment_id', 'attempt_id'):
            if name in entry:
                text_value(entry[name], 'invalid_excerpt_origin')
        require(isinstance(entry['text'], str), 'invalid_excerpt')
        normalize_intervals([[entry['start'], entry['end']]])
        for handle in rows(entry['targets'], 'invalid_excerpt_targets'):
            text_value(handle, 'invalid_excerpt_target')
    for turn in rows(state.get('turns', []), 'invalid_turns'):
        fields(turn, ('acceptance',), 'invalid_turn')
        require(turn['acceptance'] in ('accepted', 'delivery_only', 'refused', 'unanswered'), 'unknown_acceptance')
        if turn['acceptance'] in ('refused', 'unanswered'):
            continue
        names = ('packet_digest', 'inventory_digest', 'plan_digest', 'state_digest')
        fields(turn, ('assignment', 'attempt', 'packet', 'request', 'output', 'deliveries') + names, 'invalid_turn')
        assignment_binding(turn['assignment'])
        fields(turn['assignment'], ('protocol',) + names, 'invalid_turn_assignment')
        attempt = fields(turn['attempt'], ('id', 'assignment_id', 'request_digest', 'output_digest'),
                         'invalid_turn_attempt')
        for name in ('id', 'assignment_id'):
            text_value(attempt[name], 'invalid_turn_attempt')
        for name in ('packet', 'request', 'output'):
            validate_reference(turn[name])
        for row in rows(turn['deliveries'], 'invalid_deliveries'):
            validate_delivery(row)


def call_adapter(records, name, *args, **kwargs):
    callback = getattr(records, name, None)
    require(callable(callback), 'missing_required_adapter:' + name)
    return callback(*args, **kwargs)


def assignment_binding(assignment):
    fields(assignment, ('id',) + IDENTITY_FIELDS, 'assignment_identity_missing')
    json_value(assignment, 'invalid_assignment')
    text_value(assignment['id'], 'assignment_identity_missing')
    result = {field: copy.deepcopy(assignment[field]) for field in ('id',) + IDENTITY_FIELDS}
    require(isinstance(result['reviewer_id'], str) and result['reviewer_id'].strip(), 'reviewer_identity_missing')
    result['reviewer_id'] = ' '.join(result['reviewer_id'].split()).casefold()
    return result


def same_identity(left, right):
    left, right = assignment_binding(left), assignment_binding(right)
    return all(left[field] == right[field] for field in IDENTITY_FIELDS)


def normalize_intervals(intervals):
    require(isinstance(intervals, (list, tuple)), 'invalid_intervals')
    nonempty = []
    for interval in intervals:
        require(isinstance(interval, (list, tuple)) and len(interval) == 2, 'invalid_interval')
        start, end = interval
        require(type(start) is int and type(end) is int and 0 <= start <= end, 'invalid_interval')
        if start != end:
            nonempty.append([start, end])
    result = []
    for start, end in sorted(nonempty):
        if result and start <= result[-1][1]:
            result[-1][1] = max(result[-1][1], end)
        else:
            result.append([start, end])
    return result


def subtract_intervals(required, covered):
    covered = normalize_intervals(covered)
    result = []
    for start, end in normalize_intervals(required):
        cursor = start
        for left, right in covered:
            if right <= cursor or left >= end:
                continue
            if cursor < left:
                result.append([cursor, left])
            cursor = max(cursor, min(right, end))
        if cursor < end:
            result.append([cursor, end])
    return result


def _intersections(intervals, start, end):
    return [[max(left, start), min(right, end)] for left, right in normalize_intervals(intervals)
            if left < end and right > start]


def read_bytes(artifacts, reference):
    validate_reference(reference)
    try:
        body = call_adapter(artifacts, 'read', reference)
    except (KeyError, OSError) as error:
        raise ResearchError('review_carry_unverified', 'The bound artifact is unavailable.',
                            {'reason': 'artifact_unavailable'}) from error
    require(type(reference['size']) is int and isinstance(body, bytes)
            and hashlib.sha256(body).hexdigest() == reference['sha256']
            and len(body) == reference['size'], 'artifact_body_mismatch')
    return body


def read_json(artifacts, reference):
    try:
        value = json.loads(read_bytes(artifacts, reference).decode('utf-8'))
    except (UnicodeError, ValueError, RecursionError) as error:
        raise ResearchError('review_carry_unverified', 'A bound carry artifact is not valid JSON.',
                            {'reason': 'invalid_artifact_json'}) from error
    json_value(value, 'invalid_artifact_json')
    return value


def body_descriptor(artifacts, unit):
    descriptor = unit_descriptor(unit)
    body = read_bytes(artifacts, unit['artifact'])
    try:
        text = body.decode('utf-8')
    except UnicodeError as error:
        raise ResearchError('review_carry_unverified', 'Carry text must have a verified UTF-8 representation.',
                            {'reason': 'invalid_unit_utf8'}) from error
    require(type(unit['characters']) is int and unit['sha256'] == unit['artifact']['sha256']
            and unit['characters'] == len(text), 'unit_body_mismatch')
    require(isinstance(unit.get('representation'), str) and unit['representation'], 'representation_missing')
    return descriptor, text


def _units(artifacts, inventory):
    validate_inventory(inventory)
    result, keys = {}, set()
    for unit in inventory['units']:
        require(unit['handle'] not in result and digest(unit['key']) not in keys, 'duplicate_unit_identity')
        descriptor, text = body_descriptor(artifacts, unit)
        result[unit['handle']] = dict(unit=unit, body=descriptor, text=text)
        keys.add(digest(unit['key']))
    return result


def locate_structural_span(text, path):
    """Locate a canonical JSON child by object keys and array indices, never text search."""
    require(isinstance(text, str), 'invalid_structural_text')
    validate_path(path)
    try:
        value = json.loads(text)
        json_value(value, 'invalid_structural_text')
        require(serialize_record(value).decode('utf-8') == text, 'noncanonical_frame')
        require(isinstance(path, (list, tuple)), 'invalid_structural_path')
        start = 0
        for key in path:
            if isinstance(value, dict):
                require(type(key) is str and key in value, 'invalid_object_key')
                before = {name: value[name] for name in sorted(value) if name < key}
                prefix = serialize_record(before).decode('utf-8')[:-1] + (',' if before else '')
                start += len(prefix) + len(serialize_record(key).decode('utf-8')) + 1
            else:
                require(isinstance(value, list) and type(key) is int and 0 <= key < len(value),
                        'invalid_array_index')
                start += 1 + sum(len(serialize_record(row).decode('utf-8')) + 1 for row in value[:key])
            value = value[key]
        return start, start + len(serialize_record(value).decode('utf-8'))
    except (ValueError, TypeError, RecursionError) as error:
        raise ResearchError('review_carry_unverified', 'The structural carry path is invalid.',
                            {'reason': 'invalid_structural_path'}) from error


def read_snapshot(records, artifacts, predecessor, revision):
    text_value(predecessor, 'invalid_predecessor_id')
    require(type(revision) is int and revision >= 0, 'admission_revision_missing')
    snapshot = call_adapter(records, 'authenticate_carry_state', artifacts, predecessor, revision=revision)
    fields(snapshot, ('assignment', 'state', 'state_digest', 'inventory', 'plan', 'completed'), 'invalid_snapshot')
    json_value(snapshot, 'invalid_snapshot')
    assignment_binding(snapshot['assignment'])
    validate_inventory(snapshot['inventory'])
    fields(snapshot['plan'], ('targets',), 'invalid_predecessor_plan')
    validate_targets(snapshot['plan']['targets'])
    fields(snapshot['state'], ('turns', 'excerpts', 'requests'), 'invalid_predecessor_state')
    validate_state(snapshot['state'])
    require(type(snapshot['completed']) is bool, 'invalid_completed_flag')
    require(snapshot['assignment']['id'] == predecessor, 'predecessor_assignment_mismatch')
    require(snapshot['state_digest'] == digest(snapshot['state']), 'predecessor_state_mismatch')
    return snapshot


def read_plan_binding(plan):
    fields(plan, (), 'invalid_plan')
    json_value(plan, 'invalid_plan')
    binding = plan.get('carry')
    require(isinstance(binding, dict) and binding.get('transition_protocol') in TRANSITIONS,
            'missing_or_unknown_transition_protocol')
    require(all(key in binding for key in ('admission_revision', 'predecessor_assignment_id', 'successor')),
            'transition_binding_missing')
    require(type(binding['admission_revision']) is int and binding['admission_revision'] >= 0,
            'admission_revision_missing')
    text_value(binding['predecessor_assignment_id'], 'invalid_predecessor_id')
    assignment_binding(binding['successor'])
    return binding


def read_successor(artifacts, assignment):
    assignment_binding(assignment)
    fields(assignment, ('session_chain', 'capacity_plan'), 'invalid_successor')
    fields(assignment['session_chain'], ('inventory',), 'invalid_successor_inventory')
    fields(assignment['capacity_plan'], ('artifact', 'digest'), 'invalid_successor_plan')
    inventory = read_json(artifacts, assignment['session_chain']['inventory'])
    plan = read_json(artifacts, assignment['capacity_plan']['artifact'])
    validate_inventory(inventory)
    validate_plan(plan)
    require(digest(plan) == assignment['capacity_plan']['digest'], 'successor_plan_mismatch')
    binding = read_plan_binding(plan)
    require(assignment_binding(assignment) == assignment_binding(binding['successor']),
            'successor_assignment_mismatch')
    return inventory, plan


def _native_turns(artifacts, snapshot, units):
    result = []
    for turn in snapshot['state']['turns']:
        require(turn['acceptance'] in ('accepted', 'delivery_only', 'refused', 'unanswered'), 'unknown_acceptance')
        if turn['acceptance'] in ('refused', 'unanswered'):
            continue
        assignment, attempt = turn['assignment'], turn['attempt']
        require(assignment['protocol'] in NATIVE_PROTOCOLS, 'unknown_predecessor_protocol')
        require(same_identity(assignment, snapshot['assignment']), 'turn_identity_mismatch')
        require(attempt['assignment_id'] == assignment['id'], 'attempt_assignment_mismatch')
        for key in ('packet_digest', 'inventory_digest', 'plan_digest', 'state_digest'):
            require(assignment[key] == turn[key], 'turn_' + key + '_mismatch')
        require(turn['inventory_digest'] == digest(snapshot['inventory']), 'turn_inventory_mismatch')
        read_bytes(artifacts, turn['packet'])
        require(turn['packet']['sha256'] == turn['packet_digest'], 'packet_digest_mismatch')
        for name in ('request', 'output'):
            read_bytes(artifacts, turn[name])
            require(turn[name]['sha256'] == attempt[name + '_digest'], name + '_digest_mismatch')
        deliveries = copy.deepcopy(turn['deliveries'])
        for row in deliveries:
            require(row['unit'] in units, 'unknown_delivered_unit')
            normalize_intervals([[row['start'], row['end']]])
            require(row['end'] <= units[row['unit']]['body']['characters'], 'delivery_range_mismatch')
            span = units[row['unit']]['text'][row['start']:row['end']]
            if 'span_sha256' in row:
                require(row['span_sha256'] == hashlib.sha256(span.encode('utf-8')).hexdigest(), 'delivery_span_mismatch')
        output = read_json(artifacts, turn['output']) if turn['acceptance'] == 'accepted' else {}
        fields(output, (), 'invalid_turn_output')
        for request in rows(output.get('requests', []), 'invalid_output_requests'):
            fields(request, ('id', 'kind'), 'invalid_output_request')
        if 'notes' in output:
            require(isinstance(output['notes'], str), 'invalid_output_notes')
        result.append(dict(assignment_id=assignment['id'], attempt_id=attempt['id'],
            request_digest=attempt['request_digest'], output_digest=attempt['output_digest'],
            protocol=assignment['protocol'], deliveries=deliveries,
            output=output, scope='whole'))
    return result


def _inherited_turns(snapshot, units):
    # The adapter recursively authenticates the earlier transition and these receipts.
    result = []
    for turn in snapshot['state'].get('carried_turns', []):
        deliveries = []
        for row in turn['ranges']:
            require(row['new_unit'] in units, 'inherited_unit_missing')
            unit = units[row['new_unit']]
            require(row['new_body'] == unit['body'] and row['new_stable_key'] == unit['unit']['key']
                    and row['source_identity'] == _source(unit['unit']),
                    'inherited_body_mismatch')
            start, end = row['new_start'], row['new_end']
            normalize_intervals([[start, end]])
            require(end <= len(unit['text']) and row['span_sha256'] ==
                    hashlib.sha256(unit['text'][start:end].encode('utf-8')).hexdigest(), 'inherited_span_mismatch')
            deliveries.append(dict(unit=row['new_unit'], start=start, end=end))
        result.append(dict(turn, deliveries=deliveries, protocol='exactory-independent-review-sources-v5', output={}))
    return result


def _source(unit):
    return unit['source_identity'] if 'source_identity' in unit else unit['identity']


def _mapping_candidates(old, new, inventory, predecessor_inventory, coverage, protocols):
    candidates = []
    # Only the authenticated predecessor can authorize an identity transfer.
    aliases = predecessor_inventory.get('carry_aliases', [])
    for new_handle, current in new.items():
        for old_handle, prior in old.items():
            same = prior['unit']['key'] == current['unit']['key'] and _source(prior['unit']) == _source(current['unit'])
            alias = dict(old_stable_key=prior['unit']['key'], new_stable_key=current['unit']['key'],
                         old_source_identity=_source(prior['unit']), new_source_identity=_source(current['unit']))
            if (same or alias in aliases) and prior['body'] == current['body']:
                candidates.append(dict(old_unit=old_handle, new_unit=new_handle, old_path=[],
                                       start=0, end=len(prior['text']), shift=0))
    for mapping in inventory.get('carry_mappings', []):
        require(mapping['old_unit'] in old and mapping['new_unit'] in new, 'structural_unit_missing')
        prior, current = old[mapping['old_unit']], new[mapping['new_unit']]
        require('exactory-independent-review-sources-v4' in protocols, 'structural_mapping_requires_v4')
        start, end = locate_structural_span(prior['text'], mapping['old_path'])
        require(prior['text'][start:end] == current['text'], 'structural_child_body_mismatch')
        require(prior['body']['representation'] == current['body']['representation']
                and prior['body']['media_type'] == current['body']['media_type'], 'structural_representation_mismatch')
        occurrence = next((entry for entry in predecessor_inventory.get('structural_occurrences', [])
                           if entry['unit'] == mapping['old_unit'] and entry['path'] == mapping['old_path']), None)
        if occurrence is None:
            continue
        alias = dict(old_stable_key=occurrence['stable_key'], new_stable_key=current['unit']['key'],
                     old_source_identity=occurrence['source_identity'],
                     new_source_identity=_source(current['unit']))
        same = (occurrence['stable_key'] == current['unit']['key']
                and occurrence['source_identity'] == _source(current['unit']))
        if not same and alias not in aliases:
            continue
        for key, value in (('old_start', start), ('old_end', end), ('new_start', 0), ('new_end', len(current['text']))):
            require(key not in mapping or mapping[key] == value, 'structural_offset_mismatch')
        if not subtract_intervals([[start, end]], coverage.get(mapping['old_unit'], [])):
            candidates.append(dict(old_unit=mapping['old_unit'], new_unit=mapping['new_unit'],
                old_path=copy.deepcopy(mapping['old_path']), start=start, end=end, shift=-start))
    return candidates


def _range_row(old, new, mapping, start, end):
    prior, current = old[mapping['old_unit']], new[mapping['new_unit']]
    return dict(old_unit=mapping['old_unit'], new_unit=mapping['new_unit'],
        old_stable_key=copy.deepcopy(prior['unit']['key']), new_stable_key=copy.deepcopy(current['unit']['key']),
        old_body=prior['body'], new_body=current['body'], old_path=mapping['old_path'],
        old_start=start, old_end=end, new_start=start + mapping['shift'], new_end=end + mapping['shift'],
        span_sha256=hashlib.sha256(prior['text'][start:end].encode('utf-8')).hexdigest(),
        source_identity=copy.deepcopy(_source(current['unit'])))


def _targets(snapshot, plan):
    new_targets = {digest(row['key']): row for row in plan['targets']}
    require(len(new_targets) == len(plan['targets']), 'duplicate_target_identity')
    result = []
    for old in snapshot['plan']['targets']:
        current = new_targets.get(digest(old['key']))
        active = current is not None and old['meaning'] == current['meaning']
        result.append(dict(old_handle=old['handle'], new_handle=current['handle'] if active else None,
                           key=old['key'], status='active' if active else 'historical_only',
                           reason=None if active else 'target_removed_or_changed'))
    return result


def _excerpts(snapshot, old, ranges, targets, accepted):
    target_map = {row['old_handle']: row for row in targets}
    excerpts, mapping = [], []
    inherited = bool(snapshot['state'].get('carried_turns'))
    for entry in snapshot['state']['excerpts']:
        origin = entry.get('assignment_id'), entry.get('attempt_id')
        if not inherited and origin not in accepted:
            continue
        require(entry['unit'] in old and entry['status'] == 'verified', 'excerpt_source_mismatch')
        normalize_intervals([[entry['start'], entry['end']]])
        require(old[entry['unit']]['text'][entry['start']:entry['end']] == entry['text'], 'excerpt_text_mismatch')
        matches = []
        for row in ranges:
            if row['old_unit'] == entry['unit']:
                shift = row['new_start'] - row['old_start']
                matching = [other for other in ranges if other['old_unit'] == entry['unit']
                            and other['new_unit'] == row['new_unit']
                            and other['new_start'] - other['old_start'] == shift]
                if not subtract_intervals([[entry['start'], entry['end']]],
                                          [[other['old_start'], other['old_end']] for other in matching]):
                    matches.append(row)
        require(len(set(entry['targets'])) == len(entry['targets']), 'duplicate_excerpt_target')
        active = [target_map[handle]['new_handle'] for handle in entry['targets']
                  if handle in target_map and target_map[handle]['status'] == 'active']
        status = 'active' if matches and active else 'historical_only'
        mapped = dict(old_handle=entry['handle'], new_handle=None, status=status,
                      reason=None if status == 'active' else 'source_or_target_unavailable', historical=copy.deepcopy(entry))
        if status == 'active':
            row = matches[0]
            handle = 'ce:' + digest([snapshot['assignment']['id'], entry['handle'], row['new_unit'], active])
            shift = row['new_start'] - row['old_start']
            value = dict(copy.deepcopy(entry), handle=handle, unit=row['new_unit'],
                         start=entry['start'] + shift, end=entry['end'] + shift, targets=active)
            mapped['new_handle'] = handle
            excerpts.append(value)
        mapping.append(mapped)
    require(len({row['handle'] for row in excerpts}) == len(excerpts), 'excerpt_handle_collision')
    return excerpts, mapping


def classify_request(request, protocol):
    fields(request, ('id', 'kind'), 'invalid_original_request')
    json_value(request, 'invalid_original_request')
    require(protocol in NATIVE_PROTOCOLS, 'unknown_request_protocol')
    kind = text_value(request['kind'], 'invalid_request_kind')
    released = ('source', 'artifact', 'unit', 'passage', 'inventory_page', 'list_page')
    allowed = released if protocol == NATIVE_PROTOCOLS[0] else released + ('inventory', 'list', 'source_need')
    require(kind in allowed, 'unknown_request_kind')
    if kind == 'inventory_page':
        require(type(request.get('page')) is int and request['page'] >= 0, 'invalid_inventory_page_request')
    elif kind in ('list_page', 'list'):
        fields(request, ('list', 'after'), 'invalid_list_page_request')
        text_value(request['list'], 'invalid_list_page_request')
        require(request['after'] is None or isinstance(request['after'], str), 'invalid_list_page_request')
    elif kind == 'source':
        fields(request, ('version_id', 'depth'), 'invalid_source_request')
        text_value(request['version_id'], 'invalid_source_request')
        require(request['depth'] in ('abstract', 'fulltext'), 'invalid_source_request')
    return {'inventory_page': 'inventory', 'list_page': 'list', 'source_need': 'source'}.get(kind, kind)


def _requests(snapshot, old, new, turns, ranges, inventory):
    origins = {(row['assignment_id'], row['attempt_id']): row for row in turns if row['output']}
    by_key = {digest(row['unit']['key']): row for row in new.values()}
    mappings, dispositions, seen, reserved = [], [], set(), {}
    for raw in snapshot['state']['requests']:
        inherited = 'original_request' in raw
        origin = ((raw['origin_assignment_id'], raw['origin_attempt_id']) if inherited
                  else (raw['assignment_id'], raw['attempt_id']))
        turn = origins.get(origin)
        if turn is None and not inherited:
            continue
        request = copy.deepcopy(raw['original_request'] if inherited else raw['request'])
        uid = digest([origin[0], origin[1], request['id']])
        require(uid not in seen, 'duplicate_request_uid')
        seen.add(uid)
        require(request['id'] not in reserved or reserved[request['id']] == uid, 'inherited_request_id_reused')
        reserved[request['id']] = uid
        if inherited:
            require(raw['request_uid'] == uid, 'inherited_request_uid_mismatch')
            row = copy.deepcopy(raw)
            target = raw['current_mapping']
            old_handle = target['unit'] if target else None
            intervals = target['intervals'] if target else []
        else:
            require(request in turn['output'].get('requests', []), 'request_output_binding_mismatch')
            old_handle, intervals = raw.get('unit'), raw.get('intervals', [])
            prior = old.get(old_handle)
            row = dict(request_uid=uid, original_request_id=request['id'], original_request=request,
                origin_assignment_id=origin[0], origin_attempt_id=origin[1], origin_output_digest=turn['output_digest'],
                original_inventory_digest=digest(snapshot['inventory']),
                original_target=(dict(unit=old_handle, stable_key=prior['unit']['key'], body=prior['body'],
                    source_identity=_source(prior['unit']), intervals=copy.deepcopy(intervals)) if prior else None),
                processing_status=raw['processing_status'], settlement_provenance=raw['settlement_provenance'],
                delivery_receipts=copy.deepcopy(raw.get('delivery_receipts', [])),
                selector_digest=raw.get('selector_digest'), origin_protocol=turn['protocol'])
        kind = classify_request(request, row.get('origin_protocol'))
        row['request_classification'] = kind
        if row['processing_status'] == 'terminal':
            # The immutable historical outcome is not remapped into a new obligation.
            if not inherited:
                require('request_satisfied' in raw, 'terminal_request_outcome_missing')
                row['request_satisfied'] = raw['request_satisfied']
            require(type(row['request_satisfied']) is bool, 'invalid_request_outcome')
            if row.get('current_mapping') is not None:
                row['historical_mapping'] = copy.deepcopy(row['current_mapping'])
            row.update(current_mapping=None, remaining_intervals=[], status='terminal', request_complete=True)
            mappings.append(row)
            continue
        require(row['processing_status'] == 'pending', 'unknown_request_processing_status')
        prior = old.get(old_handle)
        if inherited and target is not None:
            require(prior is not None, 'request_mapping_unit_missing')
            verify_request_mapping(target, prior['unit'])
        current = by_key.get(digest(prior['unit']['key'])) if prior else None
        reason = None
        if kind in ('inventory', 'list'):
            selector = row.get('selector_digest')
            selector_key = request.get('list', kind)
            text_value(selector_key, 'invalid_inventory_selector')
            selectors = inventory.get('selectors', {})
            keys = (selector_key, request['kind']) if kind == 'inventory' else (selector_key,)
            values = [selectors[key] for key in keys if key in selectors]
            valid = selector is not None and bool(values) and all(value == selector for value in values)
            reason = None if valid else 'inventory_selector_or_cursor_invalidated'
        elif kind == 'source' and prior is None:
            reason = None
        elif current is None:
            reason = 'target_removed'
        elif kind != 'unit' and (prior['body'] != current['body'] or _source(prior['unit']) != _source(current['unit'])):
            reason = 'exact_or_passage_target_changed'
        if kind == 'unit' and current is not None:
            intervals = [[0, current['body']['characters']]]
        else:
            intervals = normalize_intervals(intervals)
        mapping = None
        covered = []
        if current is not None and reason is None:
            require(all(end <= current['body']['characters'] for _, end in intervals), 'request_range_mismatch')
            mapping = dict(unit=current['unit']['handle'], stable_key=current['unit']['key'], body=current['body'],
                           source_identity=_source(current['unit']), intervals=intervals)
            covered = [[value['new_start'], value['new_end']] for value in ranges
                       if value['new_unit'] == current['unit']['handle']]
        remaining = subtract_intervals(intervals, covered)
        row.update(current_mapping=mapping, remaining_intervals=remaining,
                   status='needs_disposition' if reason else 'pending',
                   request_complete=False, request_satisfied=mapping is not None and not remaining)
        if reason:
            dispositions.append(dict(request_uid=uid, reason=reason, status='needs_disposition'))
        mappings.append(row)
    return mappings, dispositions


def plan_carried_material(records, artifacts, predecessor, new_inventory, new_plan):
    """Authenticate and map coverage without imposing any transition eligibility."""
    validate_inventory(new_inventory)
    validate_plan(new_plan)
    binding = read_plan_binding(new_plan)
    require(binding['predecessor_assignment_id'] == predecessor, 'predecessor_binding_mismatch')
    snapshot = read_snapshot(records, artifacts, predecessor, binding['admission_revision'])
    require(same_identity(snapshot['assignment'], binding['successor']), 'review_identity_mismatch')
    old, new = _units(artifacts, snapshot['inventory']), _units(artifacts, new_inventory)
    native = _native_turns(artifacts, snapshot, old)
    turns = _inherited_turns(snapshot, old) + native
    coverage = {}
    for turn in turns:
        for row in turn['deliveries']:
            coverage.setdefault(row['unit'], []).append([row['start'], row['end']])
    candidates = _mapping_candidates(old, new, new_inventory, snapshot['inventory'], coverage,
                                    {row['protocol'] for row in turns})
    credited = []
    for turn in turns:
        ranges, whole = [], turn['scope'] == 'whole'
        for delivery in turn['deliveries']:
            transferred = []
            for mapping in candidates:
                if mapping['old_unit'] != delivery['unit']:
                    continue
                for start, end in _intersections([[delivery['start'], delivery['end']]], mapping['start'], mapping['end']):
                    value = _range_row(old, new, mapping, start, end)
                    if value not in ranges:
                        ranges.append(value)
                    transferred.append([start, end])
            whole = whole and not subtract_intervals([[delivery['start'], delivery['end']]], transferred)
        if ranges:
            credited.append(dict(assignment_id=turn['assignment_id'], attempt_id=turn['attempt_id'],
                request_digest=turn['request_digest'], output_digest=turn['output_digest'],
                scope='whole' if whole else 'partial', ranges=ranges))
    ranges = [row for turn in credited for row in turn['ranges']]
    targets = _targets(snapshot, new_plan)
    accepted = {(row['assignment_id'], row['attempt_id']) for row in native if row['output']}
    excerpts, excerpt_map = _excerpts(snapshot, old, ranges, targets, accepted)
    requests, dispositions = _requests(snapshot, old, new, turns, ranges, new_inventory)
    notes = copy.deepcopy(snapshot['state'].get('carried_notes', []))
    latest = next((row for row in reversed(native) if row['output'].get('notes')), None)
    if latest is not None:
        notes.append(dict(text=latest['output']['notes'], currency=snapshot.get('currency'),
                          assignment_id=latest['assignment_id'], attempt_id=latest['attempt_id']))
    route_class = new_plan['route_class']
    route = dict(adapter=route_class['adapter'], model=route_class['model'], endpoint='',
                 configuration=dict(max_output_tokens=new_plan['limits']['output_tokens']['value'],
                                    effort=route_class['effort']))
    charges = dict(notes=measure_capacity_value(route, notes) if notes else 0, targets={})
    require(charges['notes'] <= new_plan['allocation']['notes'], 'carried_notes_exceed_pinned_plan')
    limits = {row['handle']: row['excerpts'] for row in new_plan['allocation']['targets']}
    for excerpt in excerpts:
        charge = measure_capacity_value(route, excerpt)
        for handle in excerpt['targets']:
            require(handle in limits, 'excerpt_target_not_in_pinned_plan')
            charges['targets'][handle] = charges['targets'].get(handle, 0) + charge
            require(charges['targets'][handle] <= limits[handle], 'carried_excerpts_exceed_pinned_plan')
    physical = {}
    for row in ranges:
        physical.setdefault(digest(row['new_body']), []).append([row['new_start'], row['new_end']])
    handles = [dict(old_unit=row['old_unit'], new_unit=row['new_unit'], old_path=row['old_path']) for row in candidates]
    return dict(protocol=PROTOCOL, transition_protocol=binding['transition_protocol'],
        admission_revision=binding['admission_revision'], predecessor_assignment_id=predecessor,
        predecessor_state_digest=snapshot['state_digest'], predecessor_inventory_digest=digest(snapshot['inventory']),
        inventory_digest=digest(new_inventory), plan_digest=digest(new_plan),
        successor_assignment_binding=digest(assignment_binding(binding['successor'])), turns=credited,
        source_handle_map=handles, target_handle_map=targets, excerpt_map=excerpt_map, excerpts=excerpts,
        request_mappings=requests, request_dispositions=dispositions, notes=notes, charges=charges,
        counts=dict(turns=len(credited), logical_rows=len({digest(row['new_stable_key']) for row in ranges}),
                    physical_characters=sum(end - start for spans in physical.values()
                                            for start, end in normalize_intervals(spans)), excerpts=len(excerpts)))


def authenticate_carried_material(records, artifacts, assignment, carry_manifest):
    """Reconstruct the immutable transition revision, independent of today's head."""
    validate_manifest(carry_manifest)
    inventory, plan = read_successor(artifacts, assignment)
    require(carry_manifest.get('protocol') == PROTOCOL, 'unknown_carry_protocol')
    expected = plan_carried_material(records, artifacts, plan['carry']['predecessor_assignment_id'], inventory, plan)
    require(carry_manifest == expected, 'carry_manifest_mismatch')
    return copy.deepcopy(expected)
