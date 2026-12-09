"""Result-refresh eligibility, immutable reconstruction and remaining delivery.

T203 must supply the authenticated-state adapter specified in
review_session_carry_v1 and ``read_carry_context(artifacts, predecessor_id,
revision=None)``. A context contains revision, head_assignment_id, currency,
settled, route_eligible, context_eligible and successor_assignment_id. With an
explicit revision it reconstructs that historical admission state. Without one
it reads the authoritative current state inside the assignment transaction.

Call prepare_result_refresh before ordinary result continuation selection.
Publish its delta, carry and initial_state only after preflight. Immediately
before committing the successor, call recheck_result_refresh in the same
transaction that enforces the single-successor constraint. At replay, dispatch
result-review-refresh-v1 to authenticate_result_refresh, using recorded revision
and bindings, never current-head predicates. T205 supplies its separate bar
eligibility wrapper; common carry intentionally has no currency requirement.

The session runtime authenticates successor observations before adding
deliveries or processing outcomes to state. It records refresh_delta_delivered,
objection_accepted, required_display_satisfied and final_targets_complete only
after the corresponding native validations. The delta is a mandatory first
delivery. The final runtime calls require_final_admission independently of its
phase selection. These are required integration hooks, not implemented runtime
wiring. No released prompt or reader is changed.
"""

from __future__ import annotations

import copy

from . import review_session_carry_v1 as carry
from .evidence import digest


PROTOCOL = 'result-review-refresh-v1'


def _context(records, artifacts, predecessor, revision=None):
    carry.text_value(predecessor, 'invalid_predecessor_id')
    context = carry.call_adapter(records, 'read_carry_context', artifacts, predecessor, revision=revision)
    carry.fields(context, ('revision', 'head_assignment_id', 'currency', 'settled', 'route_eligible',
                           'context_eligible', 'successor_assignment_id'), 'invalid_carry_context')
    carry.json_value(context, 'invalid_carry_context')
    carry.require(type(context['revision']) is int and context['revision'] >= 0, 'invalid_context_revision')
    return context


def _require_eligible(snapshot, context, binding):
    carry.require(binding.get('transition_protocol') == PROTOCOL, 'wrong_result_transition_protocol')
    carry.require(snapshot['assignment']['role'] == 'result', 'result_predecessor_required')
    carry.require(carry.same_identity(snapshot['assignment'], binding['successor']), 'refresh_identity_mismatch')
    carry.require(context['head_assignment_id'] == snapshot['assignment']['id'], 'refresh_head_changed')
    carry.require(context['settled'] is True, 'predecessor_invocation_unsettled')
    carry.require(context['route_eligible'] is True and context['context_eligible'] is True,
                  'refresh_route_or_context_ineligible')
    carry.require(context['successor_assignment_id'] is None, 'competing_successor')
    carry.require('previous_currency' in binding and 'currency' in binding and 'currency' in snapshot,
                  'result_currency_missing')
    carry.require(snapshot['currency'] == binding['previous_currency'], 'predecessor_currency_mismatch')
    carry.require(context['currency'] == binding['currency'], 'current_currency_mismatch')
    carry.require(binding['previous_currency'] != binding['currency'], 'result_currency_unchanged')


def build_refresh_delta(artifacts, snapshot, inventory, binding):
    """Compare stable logical units independently of coverage or delivery."""
    carry.fields(snapshot, ('assignment', 'inventory'), 'invalid_snapshot')
    carry.json_value(snapshot, 'invalid_snapshot')
    carry.assignment_binding(snapshot['assignment'])
    carry.validate_inventory(snapshot['inventory'])
    carry.validate_inventory(inventory)
    carry.fields(snapshot['inventory'], ('problem_evidence_digest',), 'missing_problem_evidence_digest')
    carry.fields(inventory, ('problem_evidence_digest',), 'missing_problem_evidence_digest')
    carry.fields(binding, ('previous_currency', 'currency'), 'result_currency_missing')
    carry.json_value(binding, 'invalid_refresh_binding')
    old = {digest(row['key']): row for row in snapshot['inventory']['units']}
    new = {digest(row['key']): row for row in inventory['units']}
    delta = dict(protocol=PROTOCOL, predecessor_assignment_id=snapshot['assignment']['id'],
        previous_problem_evidence_digest=snapshot['inventory']['problem_evidence_digest'],
        problem_evidence_digest=inventory['problem_evidence_digest'],
        previous_currency=binding['previous_currency'], currency=binding['currency'],
        added=[], changed=[], removed=[], unchanged=[])
    for key in sorted(set(old) | set(new)):
        prior, current = old.get(key), new.get(key)
        old_body = carry.body_descriptor(artifacts, prior)[0] if prior else None
        new_body = carry.body_descriptor(artifacts, current)[0] if current else None
        row = dict(key=(current or prior)['key'], old_body=old_body, new_body=new_body)
        if prior is None:
            kind = 'added'
        elif current is None:
            kind = 'removed'
        else:
            equal = (old_body == new_body and prior['identity'] == current['identity']
                     and prior.get('source_identity') == current.get('source_identity'))
            kind = 'unchanged' if equal else 'changed'
        delta[kind].append(row)
    return delta


def _value_only(snapshot, plan):
    fields = ('statement_identity', 'statement_sha256', 'bar_standard_identities', 'rubric_meaning')
    return all(field in snapshot['plan'] and field in plan and snapshot['plan'][field] == plan[field]
               for field in fields)


def _coverage(inventory, manifest, state):
    carry.validate_inventory(inventory)
    carry.validate_manifest(manifest)
    carry.validate_state(state)
    carry.require(manifest['inventory_digest'] == digest(inventory), 'remaining_inventory_mismatch')
    units = {row['handle']: row for row in inventory['units']}
    coverage = {handle: [] for handle in units}
    for turn in manifest['turns']:
        for row in turn['ranges']:
            carry.require(row['new_unit'] in units, 'remaining_carried_unit_missing')
            unit = units[row['new_unit']]
            carry.require(row['new_body'] == carry.unit_descriptor(unit), 'remaining_carried_body_mismatch')
            carry.require(row['new_stable_key'] == unit['key'] and row['source_identity'] == carry._source(unit),
                          'remaining_carried_identity_mismatch')
            coverage[row['new_unit']].append([row['new_start'], row['new_end']])
    for row in state.get('deliveries', []):
        carry.require(row['unit'] in units, 'successor_delivery_unit_missing')
        coverage[row['unit']].append([row['start'], row['end']])
    for handle, intervals in coverage.items():
        coverage[handle] = carry.normalize_intervals(intervals)
        carry.require(all(end <= units[handle]['characters'] for _, end in coverage[handle]),
                      'successor_delivery_range_mismatch')
    return coverage


def remaining_delivery(inventory, manifest, state):
    """Return R minus union(C, D), requests and dispositions in phase order.

State must be authenticated by the v5 runtime. Equality and change categories
are deliberately absent from this calculation. A terminal optional request
does not waive any independently required body or display obligation.
"""
    coverage = _coverage(inventory, manifest, state)
    required = []
    for unit in inventory['units']:
        if unit['required']:
            intervals = unit.get('required_intervals', [[0, unit['characters']]])
            carry.require(all(end <= unit['characters'] for _, end in carry.normalize_intervals(intervals)),
                          'required_interval_out_of_bounds')
            remaining = carry.subtract_intervals(intervals, coverage[unit['handle']])
            if remaining:
                required.append(dict(unit=unit['handle'], representation=unit['representation'],
                                     intervals=remaining, phase=unit['phase']))
    requests = copy.deepcopy(state.get('requests', manifest['request_mappings']))
    units = {row['handle']: row for row in inventory['units']}
    reserved = {}
    for row in requests:
        carry.validate_mapped_request(row)
        identifier = row['original_request_id']
        carry.require(identifier not in reserved or reserved[identifier] == row['request_uid'],
                      'inherited_request_id_reused')
        reserved[identifier] = row['request_uid']
        if row['processing_status'] == 'terminal':
            # Settlement is an authenticated outcome, independent of later delivery.
            continue
        mapping = row['current_mapping']
        if mapping is not None:
            carry.require(mapping['unit'] in coverage, 'request_mapping_unit_missing')
            unit = units[mapping['unit']]
            carry.verify_request_mapping(mapping, unit)
            row['remaining_intervals'] = carry.subtract_intervals(mapping['intervals'], coverage[mapping['unit']])
            row['request_satisfied'] = not row['remaining_intervals']
    schedule = []
    if not state.get('refresh_delta_delivered', False):
        schedule.append(dict(kind='refresh_delta'))
    schedule.extend(dict(row, kind='required') for row in required if row['phase'] == 'core')
    if not state.get('objection_accepted', False):
        schedule.append(dict(kind='objection'))
    schedule.extend(dict(kind='disposition' if row['status'] == 'needs_disposition' else 'request',
                         request_uid=row['request_uid'], intervals=row['remaining_intervals'])
                    for row in requests if row['processing_status'] != 'terminal')
    schedule.extend(dict(row, kind='required') for row in required if row['phase'] != 'core')
    schedule.append(dict(kind='final'))
    return dict(required=required, requests=requests, schedule=schedule)


def require_final_admission(inventory, manifest, state):
    """Recompute current coverage and all independent final obligations."""
    remaining = remaining_delivery(inventory, manifest, state)
    carry.require(not remaining['required'], 'current_required_delivery_incomplete')
    carry.require(all(row['processing_status'] == 'terminal' and row['status'] != 'needs_disposition'
                      for row in remaining['requests']), 'pending_request_or_disposition')
    for flag in ('refresh_delta_delivered', 'required_display_satisfied', 'objection_accepted', 'final_targets_complete'):
        carry.require(state.get(flag) is True, 'final_obligation_incomplete:' + flag)
    return remaining


def _prepare(records, artifacts, predecessor, inventory, plan, context):
    binding = carry.read_plan_binding(plan)
    snapshot = carry.read_snapshot(records, artifacts, predecessor, binding['admission_revision'])
    _require_eligible(snapshot, context, binding)
    manifest = carry.plan_carried_material(records, artifacts, predecessor, inventory, plan)
    delta = build_refresh_delta(artifacts, snapshot, inventory, binding)
    # This ledger is already authenticated by the adapter. Its provenance does
    # not depend on whether any supporting body remains eligible for carry.
    history = snapshot['state'].get('interim_objections', [])
    historical_excerpts = copy.deepcopy(snapshot['state'].get('historical_excerpt_map', []))
    seen = {digest(row) for row in historical_excerpts}
    for row in manifest['excerpt_map']:
        if digest(row) not in seen:
            historical_excerpts.append(copy.deepcopy(row))
            seen.add(digest(row))
    initial = dict(turns=[], carried_turns=copy.deepcopy(manifest['turns']), deliveries=[],
        excerpts=copy.deepcopy(manifest['excerpts']), notes=copy.deepcopy(manifest['notes']),
        carried_notes=copy.deepcopy(manifest['notes']), requests=copy.deepcopy(manifest['request_mappings']),
        request_dispositions=copy.deepcopy(manifest['request_dispositions']),
        interim_objections=copy.deepcopy(history), historical_excerpt_map=historical_excerpts,
        historical_final=copy.deepcopy(snapshot['state'].get('final_assessment')) if snapshot['completed'] else None,
        refresh_delta_delivered=False, objection_accepted=False,
        required_display_satisfied=False, final_targets_complete=False)
    return dict(protocol=PROTOCOL, delta=delta, carry=manifest, initial_state=initial,
                value_only_eligible=_value_only(snapshot, plan), remaining=remaining_delivery(inventory, manifest, initial))


def prepare_result_refresh(records, artifacts, predecessor, new_inventory, new_plan):
    """Prepare a refresh only for the currently eligible, settled result head."""
    binding = carry.read_plan_binding(new_plan)
    current = _context(records, artifacts, predecessor)
    carry.require(current['revision'] == binding['admission_revision'], 'admission_revision_changed')
    return _prepare(records, artifacts, predecessor, new_inventory, new_plan, current)


def authenticate_result_refresh(records, artifacts, assignment, refresh):
    """Authenticate historical eligibility at its own recorded revision."""
    carry.fields(refresh, ('protocol', 'carry', 'delta', 'initial_state', 'remaining'), 'invalid_result_refresh')
    carry.json_value(refresh, 'invalid_result_refresh')
    carry.validate_manifest(refresh['carry'])
    carry.validate_state(refresh['initial_state'])
    inventory, plan = carry.read_successor(artifacts, assignment)
    binding = plan['carry']
    carry.require(refresh.get('protocol') == PROTOCOL, 'unknown_result_refresh_protocol')
    predecessor = binding['predecessor_assignment_id']
    context = _context(records, artifacts, predecessor, binding['admission_revision'])
    carry.require(context['revision'] == binding['admission_revision'], 'historical_revision_mismatch')
    expected = _prepare(records, artifacts, predecessor, inventory, plan, context)
    carry.require(refresh == expected, 'result_refresh_mismatch')
    return copy.deepcopy(expected)


def recheck_result_refresh(records, artifacts, assignment, refresh):
    """Recheck live eligibility immediately before the caller's atomic commit."""
    authenticate_result_refresh(records, artifacts, assignment, refresh)
    _, plan = carry.read_successor(artifacts, assignment)
    binding = plan['carry']
    predecessor = binding['predecessor_assignment_id']
    current = _context(records, artifacts, predecessor)
    snapshot = carry.read_snapshot(records, artifacts, predecessor, current['revision'])
    _require_eligible(snapshot, current, binding)
    carry.require(snapshot['state_digest'] == refresh['carry']['predecessor_state_digest'], 'predecessor_state_changed')
    return copy.deepcopy(refresh)
