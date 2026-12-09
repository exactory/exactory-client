"""Explicit same-reviewer restart of a capacity-stopped legacy result chain."""

from __future__ import annotations

import copy

from .errors import ResearchError
from .operations import fields, normalized_text, text

PROTOCOL = 'result-review-restart-v1'
CAPACITY_CODES = ('review_input_too_large', 'review_route_capacity_below_floor', 'review_route_capacity_plan_violated',
                  'review_parts_inventory_too_large', 'review_parts_frame_too_large', 'review_parts_final_too_large')
ACTION = 'Start a result session with the same reviewer'
CONDITION = ("The stored parts chain has no recorded final and its next turn exceeds the route's admitted capacity. "
             'This assignment starts exactory-independent-review-sources-v5 in the same reviewer slot. '
             'Earlier parts turns remain in history and provide no carried reading credit. '
             'The attached forecast states the planned calls and request assumptions.')


def _refuse(reason):
    raise ResearchError('invalid_review_context', 'The legacy result restart is ineligible: ' + reason)


def _eligible(records, artifacts, predecessor, *, stop_id=None, capacity_evidence=None):
    from . import review_parts, review_protocol as protocol
    header = predecessor.get(review_parts.KEY, {})
    if (predecessor.get('role') != 'result' or predecessor.get('subject', {}).get('kind') != 'problem'
            or header.get('protocol') not in ('exactory-review-parts-v2', 'exactory-review-parts-v3')):
        _refuse('name a problem result parts v2 or v3 head')
    logical = review_parts.read_logical_packet(artifacts, protocol._read_json(artifacts, predecessor['packet'])[review_parts.KEY])
    protocol.require_result_media(records, artifacts, predecessor,
        records['review_route'][predecessor['route_id']], logical,
        slot_id=predecessor.get('slot_id', predecessor['id']))
    slot = predecessor.get('slot_id', predecessor['id'])
    members = [row for row in records.get('review_assignment', {}).values()
               if row.get('slot_id', row['id']) == slot and row['role'] == 'result']
    if any(row['recorded_revision'] > predecessor['recorded_revision']
           and not protocol.has_ended_without_output(records, row['id']) for row in members):
        _refuse('the predecessor is no longer the uncontested head')
    member_ids = {row['id'] for row in members}
    if any(row['assignment_id'] in member_ids for row in records.get('value_review', {}).values()):
        _refuse('the chain already recorded its final')
    if any(protocol.has_pending_invocation(records, row['id']) for row in members):
        _refuse('an invocation is unsettled')
    if header['protocol'] == 'exactory-review-parts-v3':
        from .review_parts_v3 import observe_series
    else:
        from .review_parts import observe_series
    observations = observe_series(records, artifacts, predecessor['id'])
    if not observations or observations[-1]['receipt']['assignment_id'] != predecessor['id']:
        _refuse('the predecessor has no accepted authenticated observation')
    if observations[-1]['packet'][review_parts.KEY]['kind'] == 'final':
        _refuse('the predecessor already answered its final')
    stops = [row for row in records.get('review_stop', {}).values()
             if row.get('scope', {}).get('slot_id') == slot
             and any(row.get('reason', '').startswith(code + ':') for code in CAPACITY_CODES)
             and (stop_id is None or row['id'] == stop_id)]
    if not stops:
        _refuse('no bound capacity stop exists')
    stop = max(stops, key=lambda row: row['requested_revision'])
    # The stop's prose is only its identity. Reproduce the stopped next write.
    payload = {key: copy.deepcopy(predecessor[key]) for key in
               ('route_id', 'dossier_id', 'role', 'reviewer_id', 'author_id')}
    payload.update(id='restart-capacity-check', context=dict(prior_assignment_id=predecessor['id']))
    try:
        protocol.preview_parts_successor(records, artifacts, payload)
    except ResearchError as error:
        if error.code not in CAPACITY_CODES:
            raise
        if capacity_evidence is not None:
            capacity_evidence.update(copy.deepcopy(error.as_dict()))
    else:
        _refuse('the next legacy turn is not capacity-stopped')
    return stop


def plan_legacy_result_restart(records, artifacts, predecessor, *, capacity_evidence=None):
    stop = _eligible(records, artifacts, predecessor, capacity_evidence=capacity_evidence)
    return dict(result_session_restart=dict(protocol=PROTOCOL, assignment_id=predecessor['id'], stop_id=stop['id']))


def validate_legacy_result_restart(records, artifacts, value):
    binding = value.get('context', {}).get('result_session_restart')
    fields(binding, ('protocol', 'assignment_id', 'stop_id'), code='invalid_review_context')
    if binding['protocol'] != PROTOCOL:
        _refuse('unknown transition protocol')
    if set(value.get('context', {})) != {'result_session_restart'}:
        _refuse('a restart cannot be mixed with another transition')
    for key in ('assignment_id', 'stop_id'):
        text(binding[key], key, code='invalid_review_context')
    predecessor = records.get('review_assignment', {}).get(binding['assignment_id'])
    if predecessor is None:
        _refuse('the predecessor does not exist')
    for key in ('reviewer_id', 'author_id'):
        if normalized_text(value[key]) != normalized_text(predecessor[key]):
            _refuse('retain the original ' + key)
    if any(value[key] != predecessor[key] for key in ('route_id', 'role', 'dossier_id')):
        _refuse('retain the original route and subject boundary')
    if value.get('subject', predecessor['subject']) != predecessor['subject']:
        _refuse('retain the original subject')
    _eligible(records, artifacts, predecessor, stop_id=binding['stop_id'])
    return predecessor


def preview_legacy_result_restart(records, artifacts, predecessor, context):
    """Preflight the listed assignment on disposable artifacts and return its forecast."""
    from . import review_protocol as protocol
    from .evidence import digest
    from .review_staged_protocol import ControllerArtifacts
    payload = dict({key: predecessor[key] for key in
        ('route_id', 'dossier_id', 'role', 'reviewer_id', 'author_id')},
        id='result-session:' + digest(predecessor['id'])[:24], context=copy.deepcopy(context))
    revision = (records.read_revision() if hasattr(records, 'read_revision') else
                max((row.get('recorded_revision', 0) for rows in records.values() if isinstance(rows, dict)
                     for row in rows.values() if isinstance(row, dict)), default=0))
    _, receipt = protocol._prepare_assignment(artifacts, revision, None)(records, payload,
        trial=dict(artifacts=ControllerArtifacts(artifacts), explain=False))
    if receipt.get('prompt', {}).get('parameters', {}).get('source_rules') != 'exactory-independent-review-sources-v5':
        _refuse('the prospective assignment did not admit v5')
    return payload, receipt['capacity_forecast']
