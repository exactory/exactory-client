"""Admit a refused position's next turn and verify its immutable origin."""

from __future__ import annotations

import copy
import re
from collections.abc import Mapping

from .errors import ResearchError
from .evidence import digest
from .operations import fields, immutable_record, normalized_text, text
from . import review_refusal_notice as notices
from .storage import overlay_kinds

KEY = 'output_refusal'
RECOVERY_PROTOCOL = 'exactory-review-output-refusal-recovery-v1'
RECOVERY_LINK_KIND = 'output_refusal_recovery'
RECOVERY_BINDING_FIELDS = (
    'assignment_id', 'recovery_protocol', 'assignment_digest',
    'malformed_assignment_id', 'malformed_assignment_digest',
    'stop_id', 'stop_digest', 'replacement_ordinal',
)
RECOVERY_MESSAGE = 'The retained records do not establish an unused missing-slot refusal replacement.'
# Integration adds these equality fields to storage._FILTER_FIELDS['review_assignment'].
REPLACEMENT_ASSIGNMENT_FILTER_FIELDS = frozenset((
    'capacity_replacement_of', 'context.output_refusal.malformed_assignment_id',
))
EXECUTION_PARENT_FILTER_FIELDS = (
    'capacity_replacement_of', 'context.output_refusal.assignment_id',
    'context.output_refusal.malformed_assignment_id',
)

INELIGIBLE_REPLACEMENT_MSG = (
    'This assignment does not admit a replacement that carries a refusal. Such a replacement needs the head of a '
    'turn that is not staged and has a verified context: a reading turn or a final turn of a chain of '
    'exactory-openness-reading-v7, a turn in the role bar, slate, result or adjudicator, or a turn of a series in '
    'parts. A reading chain of an earlier protocol admits none. The head has no pending call and no pending or '
    'accepted correction. It needs at least one completed output with an observed context, and each such output '
    'must authenticate and still be refused. The position holds at most four refusal records. Run review-series on '
    'the head and take the step that it plans.')
REPLACEMENT_IDENTITY_MSG = (
    'The replacement differs from the refused assignment in a value that it must repeat. Repeat the role, dossier, '
    'subject, reviewer, author and context of the refused assignment, and add only context.output_refusal. Repeat '
    'its route_id as well, unless the plan of review-series names another route record for the replacement.')
REPLACEMENT_ROUTE_MSG = (
    'The replacement names another route record than the refused assignment, and the conditions for that do not '
    'hold. A replacement runs on another route record only when three conditions hold. First, the refused assignment '
    'admits it, which details.renewal.admitted states. Second, the route record of the refused assignment pins '
    'another reviewer runtime than the installed one and is not retired. Third, the named route record has the same '
    'adapter, model, endpoint and configuration. It pins the installed runtime, is not retired and is verified by a '
    'probe. details.renewal is what the plan of review-series reads for the refused assignment when its route record '
    'is stale. The named route record does not change it, and it does not say which condition failed. Run '
    'review-series on the head and take the step that it plans.')
REPLACEMENT_ATTEMPT_LIMIT_MSG = (
    'A replacement that carries a refusal has one output, and the output of this replacement was refused. Run '
    'review-series on the head. It plans another replacement that carries the refusal when one is admissible, and '
    'the step of the role of the head otherwise.')
REPLACEMENT_LIMIT_MSG = (
    'This position already holds two replacements that carry a refusal, so it admits no third. Run review-series '
    'on the head and take the step that it plans.')
REPLACEMENT_ORIGIN_MSG = (
    'The stored records do not verify the origin of this replacement. Its notice must list every refusal that the '
    'position held before the replacement, each with the digest of its record and of its completed output. Take '
    'the step that review-series plans for the head.')
NOT_SELECTED_MSG = (
    'A later assignment holds the position or the slot of this assignment, so the harness does not select this '
    'output and does not continue this assignment. Continue with the head of the position, which review-series '
    'resolves from any assignment of the chain.')


def read_position_context(assignment):
    """A refusal notice does not create another initial turn position."""
    return {key: value for key, value in _assignment_context(assignment).items() if key != KEY}


def read_replacement_link(assignment):
    """A capacity link takes precedence over the refusal context it copied."""
    binding = read_recovery_binding(assignment)
    if 'capacity_replacement_of' in assignment:
        _require_identifier(assignment['capacity_replacement_of'])
        return 'capacity', assignment['capacity_replacement_of']
    if binding is not None:
        return RECOVERY_LINK_KIND, binding['malformed_assignment_id']
    refusal = assignment.get('context', {}).get(KEY)
    if refusal is not None:
        fields(refusal, ('assignment_id',), code='invalid_review_context')
        text(refusal['assignment_id'], 'Refused assignment ID', code='invalid_review_context')
    return ('output_refused', refusal['assignment_id']) if refusal else ('capacity', None)


def find_output_successor(records, assignment):
    """Retain a later replacement, repair or new reviewer as the sole candidate."""
    from . import review_protocol as protocol
    replacement = protocol.find_replacement(records, assignment)
    if replacement is not None:
        seen = {assignment['id']}
        current = replacement
        while True:
            nxt = protocol.find_replacement(records, current)
            if nxt is None:
                return current
            if current['id'] in seen or nxt.get('recorded_revision', 0) <= current.get('recorded_revision', 0):
                raise ResearchError('invalid_review_context', 'Replacement ancestry must be acyclic and ordered.')
            seen.add(current['id'])
            current = nxt
    slot = _validated_slot_id(records, assignment)
    from .evaluation import Evaluation
    candidates = (_record_rows(records, 'review_assignment')
                  if getattr(records, 'read_filtered_records', None) is not None else
                  Evaluation.assignment_rows(records, role=assignment['role'], dossier_id=assignment.get('dossier_id')))
    for later in candidates:
        _validate_assignment_record(later)
        if (_keeps_capacity_position(later, assignment)
                and later['recorded_revision'] > assignment['recorded_revision']
                and all(later.get(key) == assignment.get(key) for key in ('role', 'dossier_id'))
                and protocol.context_repair.is_same_subject(later, assignment)
                and _validated_slot_id(records, later) == slot
                and (later.get('context', {}).get('context_repair')
                     or not later.get('context', {}).get('prior_assignment_id')
                     and normalized_text(later['reviewer_id']) != normalized_text(assignment['reviewer_id']))):
            return later
    return None


def require_selected_output(records, assignment):
    """Reject recording or continuing an earlier position after its successor exists."""
    successor = find_output_successor(records, assignment)
    if successor is not None:
        from .review_protocol import find_replacement
        code = 'review_assignment_replaced' if find_replacement(records, assignment) is not None else 'review_assignment_superseded'
        raise ResearchError(code, NOT_SELECTED_MSG, {'assignment_id': successor['id']})


def is_session_turn(artifacts, assignment):
    """A turn of a bar, slate, result or adjudicator session outside a staged review, a reading chain, a session
    chain, a series in parts and the first turn of a context repair, by its stored form."""
    from . import review_protocol as protocol, review_parts
    _validate_assignment_record(assignment)
    return (assignment['role'] in protocol.bar_sources.ROLES + ('adjudicator',)
            and not any(assignment.get(key) for key in ('staged_review', 'reading_chain', 'session_chain',
                                                        'capacity_plan', review_parts.KEY))
            and review_parts.find_kind(_assignment_packet(artifacts, assignment)) is None
            and 'context_repair' not in assignment.get('context', {}))


def admits_route_renewal(records, artifacts, prior):
    """A session turn whose earlier turn is verified as review-run requires it can take its replacement on a renewed
    route record."""
    from . import review_protocol as protocol
    _validate_assignment_record(prior)
    parent = prior.get('history_assignment_id')
    return is_session_turn(artifacts, prior) and (
        parent is None or protocol.has_verified_history(protocol.assignment_state(records, artifacts, parent)))


def read_latest_refusal_revision(records, assignment):
    """The recorded revision of the latest refusal in the turn position of this assignment, or 0 without one."""
    from .review_failure_class import list_turn_assignments
    position = set(list_turn_assignments(records, assignment))
    return max((row['recorded_revision'] for row in _record_rows(records, 'review_output_refusal',
                    identifiers=('assignment_id',), revision=True)
                if row['assignment_id'] in position), default=0)


def describe_route_renewal(records, artifacts, prior):
    """The route record of the same identity on which a replacement of this head can run, or what the store lacks
    for one: a record with the installed runtime, or its probe."""
    from . import review_protocol as protocol
    if not admits_route_renewal(records, artifacts, prior):
        return dict(admitted=False, route_id=None, lacks=None)
    from .review_route_plan import list_current_routes
    candidates = list_current_routes(records, artifacts, _record_at(records, 'review_route', prior['route_id']))
    for row in candidates:
        _validate_record(row, identifiers=('id',))
    if not candidates:
        return dict(admitted=True, route_id=None, lacks='record')
    verified = next((row for row in candidates
                     if protocol.route_state(records, artifacts, row['id'])['context_status'] == 'verified_for_route'),
                    None)
    if verified is not None:
        return dict(admitted=True, route_id=verified['id'], lacks=None)
    latest = candidates[0]
    from .review_probe_reasons import is_non_generating_capacity_refusal
    probe = max((row for row in _record_rows(records, 'review_route_probe',
                    identifiers=('id', 'route_id'), revision=True) if row['route_id'] == latest['id']
                 and not is_non_generating_capacity_refusal(artifacts, latest, row)),
                key=lambda row: row['recorded_revision'], default=None)
    if (probe is not None and 'capacity' in probe
            and probe['recorded_revision'] > read_latest_refusal_revision(records, prior)):
        # The capacity probe of this refusal did not complete; no further probe is offered.
        return dict(admitted=True, route_id=latest['id'], lacks=None,
                    unserved=dict(reason='probes_used', probe_ids=[probe['id']]))
    return dict(admitted=True, route_id=latest['id'], lacks='probe')


def select_renewal_probe(records, artifacts, value, revision, trials):
    """The size of the capacity probe after which the replacement fits on the renewed route record, with the form
    and the tokens of the request that it serves, or the reason why no capacity probe is offered."""
    from . import review_protocol as protocol, review_route_capacity as capacity
    from .review_capacity_evidence import describe_capacity_key
    _validate_record(value, identifiers=('route_id',))
    route = _record_at(records, 'review_route', value['route_id'])
    key = describe_capacity_key(route)
    _require_recovery(isinstance(trials, list))
    short = []
    for trial in trials:
        _validate_record(trial, bindings=('request_measure',))
        measure = trial.get('request_measure', {})
        if type(measure.get('tokens_upper')) is not int:
            continue
        _require_recovery(type(measure.get('token_limit')) is int
                          and type(measure.get('output_reservation_tokens')) is int)
        if measure['tokens_upper'] > measure['token_limit']:
            _require_identifier(trial.get('form'))
            short.append((trial['form'], measure))
    short.sort(key=lambda row: row[1]['tokens_upper'])
    selected = None
    for form, measure in short if key is not None else ():
        needed = measure['tokens_upper'] + measure['output_reservation_tokens']
        # A view with verified evidence of this size under the key; it holds no route digest and no runtime, so the
        # route state does not take it for a probe of the record. The view keeps the history of the store, which the
        # verification of a carried selection reads. Nothing is written.
        evidence = dict(id='renewal-capacity-evidence', route_id=route['id'], capacity=dict(input_tokens=needed),
                        capacity_verified=True, capacity_evidence=dict(key=key, input_tokens=needed),
                        recorded_revision=revision)
        view = overlay_kinds(records, dict(review_route_probe=dict(_record_group(records, 'review_route_probe'),
                                                                   **{evidence['id']: evidence})))
        try:
            prepare_replacement(view, artifacts, value, revision)
        except ResearchError as error:
            if error.code != 'review_input_too_large':
                raise
            continue
        selected = dict(form=form, request_tokens=measure['tokens_upper'], needed=needed, measure=measure)
        break
    if selected is None:
        return dict(reason='limit')
    probes = [row for row in _record_rows(records, 'review_route_probe', identifiers=('id', 'route_id'), revision=True)
              if 'capacity' in row and describe_capacity_key(_record_at(records, 'review_route', row['route_id'])) == key]
    binding = _assignment_context(value).get(KEY)
    _validate_record(binding, identifiers=('assignment_id',))
    refused_at = read_latest_refusal_revision(
        records, _assignment_record(records, binding['assignment_id']))
    later = sorted((row for row in probes if row['recorded_revision'] > refused_at), key=lambda row: row['id'])
    if len(later) >= 2 or any(not row.get('capacity_verified') for row in later):
        return dict(reason='probes_used', probe_ids=[row['id'] for row in later])
    offer = capacity.describe_capacity_probe_offer(records, artifacts, route, selected['measure'])
    if offer['input_tokens'] is None:
        return dict(reason='probe_unavailable' if offer['reason'] == 'probe_unavailable' else 'limit',
                    **{key: offer[key] for key in ('code', 'message') if key in offer})
    return dict(input_tokens=offer['input_tokens'], form=selected['form'],
                request_tokens=selected['request_tokens'], offer=offer)


def prepare_replacement(records, artifacts, value, revision, *, check_context=False):
    """Freeze the replacement, checking v7 context when recording it rather than simulating it."""
    from . import review_protocol as protocol, review_parts, review_prompt_paragraphs as paragraphs
    from . import review_refusal, review_route_capacity as capacity
    from .review_failure_class import (classify_final_capacity_attempt, count_position, identify_paged_chain,
                                       is_math_request_final, list_failure_position_assignments,
                                       math_final_cap_exhausted, MATH_FINAL_CAP_EXHAUSTED)
    _require_revision(revision)
    if read_recovery_binding(value) is not None:
        _require_recovery(False)
    binding = _assignment_context(value).get(KEY)
    fields(binding, ('assignment_id',), code='invalid_review_context')
    text(binding['assignment_id'], 'Refused assignment ID', code='invalid_review_context')
    raw_capacity_prior = value['context'].get('reading_replacement')
    capacity_prior = (_record_group(records, 'review_assignment').get(raw_capacity_prior)
                      if isinstance(raw_capacity_prior, str) else None)
    if capacity_prior is not None:
        _validate_assignment_record(capacity_prior)
    if capacity_prior is not None and capacity_prior.get('context', {}).get(KEY) == binding:
        _validate_assignment_record(value, recorded=False)
        if (any(capacity_prior.get(key) != value.get(key) for key in ('role', 'dossier_id', 'subject', 'route_id'))
                or any(normalized_text(capacity_prior[key]) != normalized_text(value[key])
                       for key in ('reviewer_id', 'author_id'))):
            raise ResearchError('review_refusal_replacement_mismatch', REPLACEMENT_IDENTITY_MSG)
        from .openness_reading_v7 import prepare_notice_capacity_assignment
        return prepare_notice_capacity_assignment(records, artifacts, value, revision, capacity_prior)
    prior = protocol._get(records, 'review_assignment', binding['assignment_id'])
    _validate_assignment_record(value, recorded=False)
    _validate_assignment_record(prior, identifier=binding['assignment_id'])
    math_final = is_math_request_final(prior)
    if math_final and math_final_cap_exhausted(count_position(records, artifacts, prior)):
        raise ResearchError('review_output_over_cap', MATH_FINAL_CAP_EXHAUSTED)
    members = [_assignment_record(records, identifier)
               for identifier in list_failure_position_assignments(records, artifacts, prior)]
    if max(members, key=lambda row: row['recorded_revision'])['id'] != prior['id']:
        raise ResearchError('review_assignment_replaced', NOT_SELECTED_MSG)
    protocol.context_repair.require_current_slot(records, prior)
    if (protocol.describe_assignment_calls(records, prior)['pending']
            or any(row['assignment_id'] == prior['id'] and row['id'] not in _record_group(records, 'review_output_correction')
                   for row in _record_rows(records, 'review_output_correction_invocation', identifiers=('id', 'assignment_id')))):
        raise ResearchError('review_invocation_pending', INELIGIBLE_REPLACEMENT_MSG)
    from .review_output_correction import selected_correction
    if selected_correction(records, artifacts, prior['id']) is not None:
        raise ResearchError('review_refusal_replacement_ineligible', INELIGIBLE_REPLACEMENT_MSG)
    packet = _assignment_packet(artifacts, prior)
    from . import openness_reading_v7 as v7
    is_v7 = protocol.openness_reading.find_protocol(packet) in v7.PROTOCOL_DESCRIPTIONS
    if (prior.get('staged_review') or prior.get('reading_chain') and not is_v7
            or prior['role'] == 'native_math' and review_parts.KEY not in prior and not is_v7
            or prior['role'] not in protocol.bar_sources.ROLES + ('adjudicator',) and review_parts.KEY not in prior and not is_v7
            or prior['context_state']['context_status'] != 'verified_for_route'):
        raise ResearchError('review_refusal_replacement_ineligible', INELIGIBLE_REPLACEMENT_MSG)
    if (any(prior.get(key) != value.get(key) for key in ('role', 'dossier_id', 'subject'))
            or any(normalized_text(prior[key]) != normalized_text(value[key]) for key in ('reviewer_id', 'author_id'))
            or read_position_context(prior) != read_position_context(value)):
        raise ResearchError('review_refusal_replacement_mismatch', REPLACEMENT_IDENTITY_MSG)
    route = _record_at(records, 'review_route', value['route_id'], identifiers=('id',))
    renewed = route['id'] != prior['route_id']
    if renewed:
        stale, retired = _record_at(records, 'review_route', prior['route_id'], identifiers=('id',)), protocol.retired_routes(records)
        if not (admits_route_renewal(records, artifacts, prior) and stale['id'] not in retired
                and route['id'] not in retired and protocol.context_repair.is_same_route(stale, route)
                and protocol.is_route_stale(artifacts, stale) and not protocol.is_route_stale(artifacts, route)
                and protocol.route_state(records, artifacts, route['id'])['context_status'] == 'verified_for_route'):
            raise ResearchError('review_refusal_replacement_mismatch', REPLACEMENT_ROUTE_MSG,
                                dict(renewal=describe_route_renewal(records, artifacts, prior)))
    from .review_size_correction import read_position_allowance
    if read_position_allowance(records, artifacts, prior)['remaining_replacements'] <= 0:
        raise ResearchError('review_slot_exhausted', REPLACEMENT_LIMIT_MSG)
    identifiers = {member['id'] for member in members}
    attempts = sorted((attempt for attempt in _record_rows(records, 'review_attempt',
                        required=('status',), identifiers=('id', 'assignment_id'), revision=True)
                       if attempt['assignment_id'] in identifiers), key=lambda row: row['recorded_revision'])
    refused_ids = [attempt['id'] for attempt in attempts if attempt['id'] in _record_group(records, 'review_output_refusal')]
    diagnoses = {identifier: review_refusal.classify_observed_output(records, artifacts, identifier)
                 for identifier in refused_ids}
    completed = [attempt for attempt in attempts if attempt['assignment_id'] == prior['id']
                 and attempt['status'] == 'completed' and protocol._context_observed(artifacts, attempt)
                 and (not math_final or classify_final_capacity_attempt(records, artifacts, attempt) is None)]
    if (not completed or len(refused_ids) > notices.REFUSED_ATTEMPT_LIMIT
            or any(not protocol._context_observed(artifacts, attempt)
                   or not protocol.authenticate_attempt(records, artifacts, prior, attempt)
                   or diagnoses.get(attempt['id']) is None for attempt in completed)):
        raise ResearchError('review_refusal_replacement_ineligible', INELIGIBLE_REPLACEMENT_MSG)
    require_correctable_refusal(records, artifacts, completed[-1])
    position_binding = notices.PAGED_POSITION_BINDING if identify_paged_chain(prior) is not None else None
    if prior.get('session_chain'):
        from .review_session_dispatch import prepare_refusal_assignment
        return prepare_refusal_assignment(records, artifacts, value, revision, prior, packet, refused_ids, diagnoses,
                                          position_binding=position_binding)
    protocols, recorded = review_parts.select_series_protocols(records, artifacts, value, head=prior)
    if recorded and protocols[0] == 'exactory-review-parts-v3':
        from .review_parts_v3 import prepare_refusal_assignment
        return prepare_refusal_assignment(records, artifacts, value, revision, prior, packet, refused_ids, diagnoses,
                                          position_binding=position_binding)
    if is_v7:
        return v7.prepare_refusal_assignment(records, artifacts, value, revision, prior, packet,
                                             refused_ids, diagnoses, check_context=check_context)
    packet.pop(KEY, None)
    base_prompt = paragraphs.strip_prompt_paragraphs(prior['prompt'], prior['role'])
    parameters = paragraphs.read_paragraph_parameters(prior['prompt'])
    versions = [version for version in parameters.get(paragraphs.PARAMETER, [])
                if version not in paragraphs.ALL_REFUSAL_PARAGRAPH_VERSIONS]
    def render_prompt(form):
        return paragraphs.append_prompt_paragraphs(base_prompt, prior['role'],
            parameters.get(paragraphs.CARRY_PARAMETER), versions + [paragraphs.refusal_paragraph_version(dict(protocol=notices.CURRENT_PROTOCOL, form=form))],
            parameters.get(paragraphs.CAPACITY_PARAMETER))
    latest = completed[-1]
    task = latest.get('task') or capacity.describe_task(prior['role'], packet, route=route,
        request=protocol._read_json(artifacts, latest['request']))
    limit = capacity._find_task_level(task['characters'])
    forms = ('whole', 'bounded')
    from . import review_output_correction as correction
    if any(row['assignment_id'] == prior['id']
           for row in _record_rows(records, 'review_output_correction_invocation', identifiers=('assignment_id',))):
        forms = ('bounded',)
    elif (prior['role'] == 'result' and len(completed) == 2
          and diagnoses[latest['id']]['code'] == 'review_reassessment_mismatch'
          and diagnoses[latest['id']]['check'] == 'review.reassessment'):
        try:
            correction.build_request(records, artifacts, prior['id'], route['id'])
        except ResearchError as error:
            if error.code == 'review_input_too_large':
                forms = ('bounded',)
    selection = notices.select_refusal_notice(records, artifacts, refused_ids, diagnoses=diagnoses,
        route=route, role=prior['role'], prompt=render_prompt, packet=packet,
        task_characters=None, task_limit_characters=limit, forms=forms)
    first_trials = selection['trials']
    if selection['notice'] is None:
        from .review_failure_class import plan_capacity_recovery, plan_output_replacement
        # The smaller task of the refused turn as the route of the replacement sends it.
        sender = dict(prior, route_id=route['id']) if renewed else prior
        recovery = plan_capacity_recovery(records, artifacts, sender, 'input_over_limit')
        if recovery['kind'] == 'replace':
            lower = plan_output_replacement(records, artifacts, sender, include_packet=True,
                                            outcome='input_over_limit', replacement_id=value['id'])
            if lower is not None and lower['state'] == 'replace':
                packet = lower['packet']
                base_prompt = paragraphs.strip_prompt_paragraphs(lower['prompt'], prior['role'])
                parameters = paragraphs.read_paragraph_parameters(lower['prompt'])
                versions = [version for version in parameters.get(paragraphs.PARAMETER, [])
                            if version not in paragraphs.ALL_REFUSAL_PARAGRAPH_VERSIONS]
                selection = notices.select_refusal_notice(records, artifacts, refused_ids, diagnoses=diagnoses,
                    route=route, role=prior['role'], prompt=render_prompt, packet=packet,
                    task_characters=None, task_limit_characters=limit, forms=('bounded',))
        if selection['notice'] is None and renewed:
            # The gate is read for its kind alone here: its recovery names steps for the renewed record, which
            # cannot run for a slot that stands on the stale record.
            trials = first_trials + ([] if selection['trials'] is first_trials else selection['trials'])
            raise ResearchError('review_input_too_large', notices.NOTICE_DELIVERY_MSG, dict(trials=trials))
        if selection['notice'] is None:
            raise ResearchError('review_input_too_large', notices.NOTICE_DELIVERY_MSG,
                                {'trials': selection['trials'], 'recovery': recovery})
    packet[KEY] = selection['notice']
    packet.pop('digest', None)
    packet['digest'] = digest(packet)
    prompt = selection['prompt']
    record = copy.deepcopy(prior)
    record.pop('capacity_replacement_of', None)
    for key in ('history_ref', 'history', 'review_parts_restart'):
        record.pop(key, None)
    record.update(value, packet=protocol._put_json(artifacts, packet), packet_digest=packet['digest'],
        prompt=prompt, prompt_hash=prompt['rendered_prompt_hash'], history=[],
        recorded_revision=revision)
    # Packet identity keeps the original spellings of these normalized identities.
    record.update({key: prior[key] for key in ('reviewer_id', 'author_id')})
    if renewed:
        record.update(route_digest=digest(route), context_state=protocol.route_state(records, artifacts, route['id']))
    # The scientific parent stays the same. The replaced turn is counted separately for citations.
    record['slot_id'] = protocol.context_repair.slot_id(records, prior)
    if review_parts.find_kind(packet) is not None:
        record[review_parts.KEY] = copy.deepcopy(packet[review_parts.KEY])
    return [immutable_record(records, 'review_assignment', value['id'], record)], record


def validate_replacement_origin(records, artifacts, assignment, packet=None):
    """Verify every frozen entry, without a validator or a present-day refusal decision."""
    from . import review_protocol as protocol
    from .review_failure_class import identify_paged_chain, list_failure_position_assignments, list_turn_assignments
    read_recovery_binding(assignment)
    binding = assignment.get('context', {}).get(KEY)
    if binding is None:
        return
    _validate_assignment_record(assignment)
    def require(condition):
        if not condition:
            raise ResearchError('review_refusal_replacement_origin_invalid', REPLACEMENT_ORIGIN_MSG)
    packet = _assignment_packet(artifacts, assignment) if packet is None else packet
    _validate_record(packet, bindings=(KEY,))
    notice = packet.get(KEY, {})
    origin = assignment
    while 'capacity_replacement_of' in origin:
        parent = _assignment_record(records, origin['capacity_replacement_of'])
        require(parent['recorded_revision'] < origin['recorded_revision'])
        # Legacy refusals can carry a copied capacity marker. Only an identical
        # inherited notice keeps its parent's earlier boundary.
        if (parent.get('context', {}).get(KEY) is None
                or _assignment_packet(artifacts, parent).get(KEY) != notice):
            break
        require({key: value for key, value in read_position_context(origin).items() if key != 'reading_replacement'}
                == {key: value for key, value in read_position_context(parent).items() if key != 'reading_replacement'})
        origin = parent
    recovery = read_recovery_binding(origin)
    cutoff = origin['recorded_revision']
    if recovery is not None:
        validate_recovery_origin(records, artifacts, origin)
        cutoff = _assignment_record(records, recovery['malformed_assignment_id'])['recorded_revision']
    prior = _assignment_record(records, binding['assignment_id'])
    require(prior['recorded_revision'] < assignment['recorded_revision'])
    require(read_position_context(prior) == read_position_context(origin))
    require(all(prior.get(key) == assignment.get(key) for key in ('role', 'dossier_id', 'subject')))
    if prior['route_id'] != assignment['route_id']:
        # A renewal, told from stored records alone: two route records of one identity with different runtimes.
        routes = _record_group(records, 'review_route')
        stale, renewed = routes.get(prior['route_id']), routes.get(assignment['route_id'])
        _validate_record(stale, required=('runtime',))
        _validate_record(renewed, required=('runtime',))
        require(stale is not None and renewed is not None
                and protocol.context_repair.is_same_route(stale, renewed) and stale['runtime'] != renewed['runtime']
                and is_session_turn(artifacts, prior))
    require(_validated_slot_id(records, prior) == _validated_slot_id(records, assignment))
    require(all(normalized_text(prior[key]) == normalized_text(assignment[key]) for key in ('reviewer_id', 'author_id')))
    entries = notice.get('refused', [])
    require(notice.get('protocol') in notices.SUPPORTED_PROTOCOLS and notice.get('form') in ('whole', 'bounded')
            and isinstance(entries, list) and 1 <= len(entries) <= notices.REFUSED_ATTEMPT_LIMIT)
    def select_certificates(identifiers):
        position = set(identifiers)
        return sorted((certificate for certificate in _record_rows(records, 'review_output_refusal',
                        required=('output_digest', 'request_digest'),
                        identifiers=('assignment_id', 'attempt_id'), revision=True)
            if certificate['assignment_id'] in position
            and certificate['recorded_revision'] < cutoff),
            key=lambda row: row['recorded_revision'])

    if 'position_binding' in notice:
        require(notice['position_binding'] == notices.PAGED_POSITION_BINDING
                and identify_paged_chain(prior) is not None)
        identifiers = list_failure_position_assignments(records, artifacts, prior)
    else:
        identifiers = list_turn_assignments(records, prior)
    certificates = select_certificates(identifiers)
    for entry in entries:
        _validate_record(entry, identifiers=('attempt_id', 'assignment_id'), required=('status',))
    require([entry.get('attempt_id') for entry in entries] == [row['attempt_id'] for row in certificates])
    for entry, certificate in zip(entries, certificates):
        attempt = _record_group(records, 'review_attempt').get(entry['attempt_id'])
        _validate_record(attempt, required=('status', 'output', 'request_digest'),
                         identifiers=('assignment_id',), revision=True)
        require(entry.get('status') in ('refused', 'not_refused'))
        identity = {'assignment_id', 'attempt_id', 'output_digest', 'refusal_digest', 'status'}
        cap_fields = {'cap_diagnostics_source'} if 'cap_diagnostics_source' in entry else set()
        require(not cap_fields or notice['protocol'] == notices.PROTOCOL_V2)
        require(set(entry) == (identity if entry['status'] == 'not_refused' else
                              identity | {'code', 'check', 'path', 'message', 'details'} | cap_fields))
        if notice['protocol'] == notices.PROTOCOL_V2 and entry['status'] == 'refused':
            notices.validate_cap_notice_entry(records, artifacts, certificate, entry)
        require(attempt is not None and attempt['status'] == 'completed'
                and attempt['recorded_revision'] < certificate['recorded_revision']
                and attempt['assignment_id'] == certificate['assignment_id'] == entry.get('assignment_id')
                and certificate['attempt_id'] == entry['attempt_id']
                and certificate['output_digest'] == entry.get('output_digest')
                and digest(certificate) == entry.get('refusal_digest')
                and digest(protocol._read_json(artifacts, attempt['output'])) == entry['output_digest']
                and attempt['request_digest'] == certificate['request_digest'])
    require(entries[-1]['assignment_id'] == prior['id'] and entries[-1]['status'] == 'refused')
    if notice['protocol'] == notices.PROTOCOL_V2:
        from . import review_prompt_paragraphs as paragraphs
        require(assignment.get('slot_id', protocol.context_repair.slot_id(records, assignment))
                == protocol.context_repair.slot_id(records, prior))
        if 'reading_combine' not in packet:
            require((paragraphs.GAP_BASIS_VERSION in assignment['prompt']['parameters'].get(paragraphs.PARAMETER, []))
                    == (paragraphs.GAP_BASIS_VERSION in prior['prompt']['parameters'].get(paragraphs.PARAMETER, [])))
        else:
            require(paragraphs.GAP_BASIS_VERSION not in assignment['prompt']['parameters'].get(paragraphs.PARAMETER, []))
        if ('guidance' in notice or (certificates[-1].get('check') == 'openness.finding'
                and certificates[-1].get('details', {}).get('rule') == 'gap_basis')):
            require(notice.get('guidance') == notices.build_gap_guidance(records, artifacts, certificates[-1]))
        # Admission freezes its current diagnosis. Authenticate those bytes instead of
        # reconstructing generic details with either the old or the current validator.
        require(packet == _assignment_packet(artifacts, assignment))
    if assignment.get('reading_chain', {}).get('final_page_plan'):
        from .openness_final_pages import describe_composed_refusal
        from .review_route_capacity import measure_capacity_value
        route = _record_at(records, 'review_route', assignment['route_id'])
        context = describe_composed_refusal(records, artifacts, _record_at(records, 'review_attempt', entries[-1]['attempt_id']),
                                           entries[-1]['check'], entries[-1]['path'])
        if context is not None:
            context['closing_answer'] = notices._retain_value(context['closing_answer'], notices.COMPOSED_CLOSING_ANSWER_CHARACTERS,
                lambda value: measure_capacity_value(route, value))
        require(notice.get('composed_finding') == context)
    if assignment.get('review_parts', {}).get('protocol') == 'exactory-review-parts-v3':
        from .review_parts_v3 import describe_composed_refusal
        from .review_route_capacity import measure_capacity_value
        route = _record_at(records, 'review_route', assignment['route_id'])
        context = describe_composed_refusal(records, artifacts, _record_at(records, 'review_attempt', entries[-1]['attempt_id']),
                                           entries[-1]['check'], entries[-1]['path'])
        if context is not None:
            context['closing_answer'] = notices._retain_value(context['closing_answer'], notices.COMPOSED_CLOSING_ANSWER_CHARACTERS,
                lambda value: measure_capacity_value(route, value))
        require(notice.get('composed_finding') == context)


def _require_recovery(condition, code='review_refusal_recovery_invalid'):
    if not condition:
        raise ResearchError(code, RECOVERY_MESSAGE)


def _require_identifier(value):
    _require_recovery(isinstance(value, str) and bool(value.strip()))


def _assignment_context(assignment):
    _require_recovery(isinstance(assignment, dict))
    context = assignment.get('context', {})
    _require_recovery(isinstance(context, dict))
    for key in (KEY, 'staged_upgrade', 'context_repair', 'session_refresh', 'unread'):
        if key in context:
            _require_recovery(isinstance(context[key], dict))
            if 'assignment_id' in context[key]:
                _require_identifier(context[key]['assignment_id'])
    return context


def _require_revision(revision):
    _require_recovery(type(revision) is int and revision > 0)


def _validate_assignment_record(assignment, *, recorded=True, identifier=None):
    _assignment_context(assignment)
    for key in ('id', 'role', 'route_id', 'reviewer_id', 'author_id'):
        _require_identifier(assignment.get(key))
    if identifier is not None:
        _require_recovery(assignment['id'] == identifier)
    if recorded or 'recorded_revision' in assignment:
        _require_revision(assignment.get('recorded_revision'))
    for key in ('review_parts', 'subject', 'staged_review', 'reading_chain', 'session_chain', 'context_state', 'prompt'):
        if key in assignment:
            _require_recovery(isinstance(assignment[key], dict))
    if 'prompt' in assignment:
        parameters = assignment['prompt'].get('parameters')
        _require_recovery(isinstance(parameters, dict))
        if 'review_parts' in parameters:
            _require_recovery(isinstance(parameters['review_parts'], (dict, list)))
        if (assignment.get('review_parts', {}).get('protocol') == 'exactory-review-parts-v3'
                and 'final_form' in parameters.get('review_parts', {})):
            _require_identifier(assignment['review_parts'].get('series_assignment_id'))
    if assignment.get('staged_review', {}).get('kind') == 'controller':
        _require_identifier(assignment['staged_review'].get('epoch_id'))
    for key in ('reading_chain', 'session_chain'):
        if assignment.get(key):
            _require_identifier(assignment[key].get('first_assignment_id'))
    for key in ('slot_id', 'capacity_replacement_of'):
        if key in assignment:
            _require_identifier(assignment[key])
    if assignment.get('history_assignment_id') is not None:
        _require_identifier(assignment['history_assignment_id'])
    for key in ('prior_assignment_id', 'reading_replacement'):
        if key in assignment.get('context', {}):
            if key == 'prior_assignment_id' and assignment['context'][key] in (None, ''):
                continue
            _require_identifier(assignment['context'][key])


def _record_group(records, kind):
    _require_recovery(isinstance(records, Mapping))
    group = records.get(kind, {})
    _require_recovery(isinstance(group, Mapping))
    return group


def _validate_record(row, *, required=(), identifiers=(), revision=False, bindings=()):
    _require_recovery(isinstance(row, dict))
    _require_recovery(all(key in row for key in required))
    for key in identifiers:
        _require_identifier(row.get(key))
    if revision:
        _require_revision(row.get('recorded_revision'))
    for key in bindings:
        if key in row:
            _require_recovery(isinstance(row[key], dict))
    return row


def _record_rows(records, kind, **validation):
    for row in _record_group(records, kind).values():
        yield _validate_record(row, **validation)


def _record_at(records, kind, identifier, **validation):
    _require_identifier(identifier)
    return _validate_record(_record_group(records, kind).get(identifier), **validation)


def _assignment_record(records, identifier):
    _require_identifier(identifier)
    row = _record_group(records, 'review_assignment').get(identifier)
    _validate_assignment_record(row, identifier=identifier)
    return row


def _assignment_packet(artifacts, assignment):
    from . import review_protocol as protocol
    _validate_record(assignment, required=('packet',), bindings=('packet',))
    return _validate_record(protocol._read_json(artifacts, assignment['packet']))


def _validate_recovery_calls(records):
    """Check call rows before passing their groups to shared execution readers."""
    for kind in ('review_invocation', 'review_attempt', 'review_output_correction_invocation', 'review_output_correction'):
        for row in _record_group(records, kind).values():
            _validate_record(row, identifiers=('id', 'assignment_id'), revision=True)


def _validated_slot_id(records, assignment):
    """Validate scientific ancestors before traversing their slot bindings."""
    from .review_supplied_evidence import find_scientific_predecessor
    seen = set()
    while True:
        _validate_assignment_record(assignment)
        _require_recovery(assignment['id'] not in seen)
        seen.add(assignment['id'])
        parent = find_scientific_predecessor(assignment)
        if parent is None:
            return assignment.get('slot_id', assignment['id'])
        _require_identifier(parent)
        assignment = _assignment_record(records, parent)


def read_recovery_binding(assignment):
    """Read an exact administrative binding without accepting an ordinary link as one."""
    binding = _assignment_context(assignment).get(KEY)
    if binding is None:
        return None
    _require_recovery(isinstance(binding, dict))
    if set(binding) == {'assignment_id'}:
        _require_identifier(binding['assignment_id'])
        return None
    _validate_assignment_record(assignment, recorded=False)
    _require_recovery(set(binding) == set(RECOVERY_BINDING_FIELDS)
                      and binding.get('recovery_protocol') == RECOVERY_PROTOCOL)
    for key in ('assignment_id', 'malformed_assignment_id', 'stop_id'):
        _require_identifier(binding[key])
    for key in ('assignment_digest', 'malformed_assignment_digest', 'stop_digest'):
        _require_recovery(isinstance(binding[key], str) and re.fullmatch('[0-9a-f]{64}', binding[key]) is not None)
    ordinal = binding['replacement_ordinal']
    _require_recovery(type(ordinal) is int)
    _require_recovery(ordinal in (1, 2), 'review_slot_exhausted')
    return binding


def _replacement_ordinal(records, assignment):
    """Count ordinary edges on this position's execution path, including the unused edge."""
    seen, ordinal = set(), 0
    while True:
        _validate_assignment_record(assignment)
        _require_recovery(assignment['id'] not in seen)
        seen.add(assignment['id'])
        reason, parent_id = read_replacement_link(assignment)
        if parent_id is None:
            return ordinal
        parent = _record_group(records, 'review_assignment').get(parent_id)
        _validate_assignment_record(parent, identifier=parent_id)
        _require_recovery(parent['recorded_revision'] < assignment['recorded_revision'])
        ordinal += reason == 'output_refused'
        assignment = parent


def _same_recovery_position(records, first, second):
    _validate_assignment_record(first)
    _validate_assignment_record(second)
    return (all(first.get(key) == second.get(key) for key in ('role', 'dossier_id', 'subject', 'route_id', 'route_digest'))
            and all(normalized_text(first[key]) == normalized_text(second[key])
                    for key in ('reviewer_id', 'author_id'))
            and read_position_context(first) == read_position_context(second))


def _keeps_capacity_position(candidate, assignment):
    """Apply the capacity identity rule to every operational successor search."""
    _require_recovery(isinstance(candidate, dict))
    if 'capacity_replacement_of' not in candidate:
        return True
    _validate_assignment_record(candidate)
    _validate_assignment_record(assignment)
    return (candidate.get('slot_id') == assignment.get('slot_id', assignment['id'])
            and all(candidate.get(key) == assignment.get(key)
                    for key in ('role', 'dossier_id', 'subject', 'route_id', 'route_digest'))
            and all(normalized_text(candidate[key]) == normalized_text(assignment[key])
                    for key in ('reviewer_id', 'author_id'))
            and {key: value for key, value in candidate.get('context', {}).items()
                 if key not in ('reading_replacement', KEY)}
                == {key: value for key, value in assignment.get('context', {}).items()
                    if key not in ('reading_replacement', KEY)})


def _execution_children(records, identifier):
    from .evaluation import Evaluation
    from .storage import _FILTER_FIELDS
    _require_identifier(identifier)
    parent = _record_group(records, 'review_assignment').get(identifier)
    _validate_record(parent, identifiers=('id', 'role'))
    _require_recovery(parent['id'] == identifier)
    rows, queries = {}, []
    for key in EXECUTION_PARENT_FILTER_FIELDS:
        # Storage owns its filter registry. Until its new parent predicates are integrated,
        # retain a tracked role/dossier predicate rather than an untracked store scan.
        query = ({key: identifier} if key in _FILTER_FIELDS['review_assignment'] else
                 dict(role=parent['role'], dossier_id=parent.get('dossier_id')))
        if query not in queries:
            queries.append(query)
    for query in queries:
        for row in Evaluation.assignment_rows(records, **query):
            # A fallback group can include unrelated damaged rows. Establish the
            # parent reference without parsing their refusal or recovery bindings.
            if not isinstance(row, dict):
                continue
            context = row.get('context')
            binding = context.get(KEY) if isinstance(context, dict) else None
            if not (row.get('capacity_replacement_of') == identifier
                    or isinstance(binding, dict) and any(binding.get(key) == identifier
                        for key in ('assignment_id', 'malformed_assignment_id'))):
                continue
            if read_replacement_link(row)[1] == identifier:
                _validate_assignment_record(row)
                rows[row['id']] = row
    return list(rows.values())


def validate_recovery_record_binding(records, assignment):
    """Check retained identities and canonical digests without reading artifacts."""
    _validate_assignment_record(assignment)
    binding = read_recovery_binding(assignment)
    _require_recovery(binding is not None and 'capacity_replacement_of' not in assignment)
    assignments = _record_group(records, 'review_assignment')
    prior = assignments.get(binding['assignment_id'])
    malformed = assignments.get(binding['malformed_assignment_id'])
    stop = _record_group(records, 'review_series_stop').get(binding['stop_id'])
    _validate_assignment_record(prior, identifier=binding['assignment_id'])
    _validate_assignment_record(malformed, identifier=binding['malformed_assignment_id'])
    _require_recovery(isinstance(stop, dict))
    _require_identifier(stop.get('id'))
    _require_recovery(stop['id'] == binding['stop_id'] and isinstance(stop.get('plan'), dict))
    _require_revision(stop.get('recorded_revision'))
    _require_recovery(len({prior['id'], malformed['id'], stop['id'], assignment['id']}) == 4)
    _require_recovery(prior['recorded_revision'] < malformed['recorded_revision']
                      < stop['recorded_revision'] < assignment['recorded_revision'])
    _require_recovery(all(digest(row) == binding[key] for row, key in (
        (prior, 'assignment_digest'), (malformed, 'malformed_assignment_digest'), (stop, 'stop_digest'))))
    _require_recovery(malformed.get('review_parts', {}).get('protocol') == 'exactory-review-parts-v3'
                      and malformed.get('context', {}).get(KEY) == {'assignment_id': prior['id']}
                      and 'slot_id' not in malformed and 'capacity_replacement_of' not in malformed)
    _require_recovery(_validated_slot_id(records, malformed) != _validated_slot_id(records, prior))
    _require_recovery(_same_recovery_position(records, prior, malformed)
                      and _same_recovery_position(records, malformed, assignment)
                      and assignment.get('slot_id') == _validated_slot_id(records, prior))
    plan = stop.get('plan', {})
    code = 'review_refusal_replacement_origin_invalid'
    _require_recovery(stop.get('origin') == 'harness' and stop.get('code') == code
                      and stop.get('assignment_id') == malformed['id'] and plan.get('code') == code
                      and plan.get('head_id') == malformed['id'] and plan.get('state') in ('stop', 'handoff')
                      and not stop.get('read_errors'))
    ordinal = _replacement_ordinal(records, malformed)
    _require_recovery(ordinal in (1, 2), 'review_slot_exhausted')
    _require_recovery(ordinal == binding['replacement_ordinal'])
    changed = {'id', 'context', 'slot_id', 'recorded_revision', 'packet', 'packet_digest', 'prompt', 'prompt_hash'}
    _require_recovery({key: value for key, value in malformed.items() if key not in changed}
                      == {key: value for key, value in assignment.items() if key not in changed})
    return prior, malformed, stop


def _historical_recovery_records(records, revision):
    """Exclude later execution from a recovery's historical admission proof."""
    _require_revision(revision)
    _require_recovery(isinstance(records, Mapping))
    read_snapshot = getattr(records, 'read_snapshot', None)
    if callable(read_snapshot):
        read_revision = getattr(records, 'read_revision', None)
        _require_recovery(callable(read_revision))
        current = read_revision()
        _require_recovery(type(current) is int and current >= 0)
        if revision - 1 <= current:
            return read_snapshot(revision - 1)
    kinds = ('review_assignment', 'review_attempt', 'review_output_refusal', 'review_invocation',
             'review_output_correction_invocation', 'review_output_correction', 'review_context_event',
             'review_series_stop', 'review_stop', 'review_reservation', 'review_pool_membership',
             'review_call_observation', 'review_observation', 'review_execution_plan',
             'review_task_execution', 'review_task_acceptance', 'value_review', 'review_adjudication',
             'problem_openness')
    historical = {}
    for kind in kinds:
        rows = {}
        for key, row in _record_group(records, kind).items():
            _validate_record(row)
            # Requested stops have their own revision field rather than recorded_revision.
            recorded = (row.get('requested_revision') if kind == 'review_stop' and 'recorded_revision' not in row
                        else row.get('recorded_revision'))
            _require_revision(recorded)
            if recorded < revision:
                rows[key] = row
        historical[kind] = rows
    return overlay_kinds(records, historical)


def _names_assignment(value, identifiers):
    if isinstance(value, dict):
        if value.get('kind') == 'review_assignment':
            _require_identifier(value.get('key'))
            if value['key'] in identifiers:
                return True
        return any((key in ('assignment_id', 'controller_assignment_id') and item in identifiers)
                   if isinstance(item, str) else _names_assignment(item, identifiers)
                   for key, item in value.items())
    if isinstance(value, list):
        return any(_names_assignment(item, identifiers) for item in value)
    return False


def _require_unused_recovery_position(records, artifacts, prior, malformed):
    from . import review_protocol as protocol
    from .review_failure_class import list_failure_position_assignments
    for row in _record_rows(records, 'review_assignment'):
        _validate_assignment_record(row)
    _validate_recovery_calls(records)
    members = set(list_failure_position_assignments(records, artifacts, prior)) | {malformed['id']}
    for identifier in members:
        member = _assignment_record(records, identifier)
        _require_recovery(not protocol.describe_assignment_calls(records, member)['pending'], 'review_invocation_pending')
        from .review_output_correction import selected_correction
        _require_recovery(selected_correction(records, artifacts, identifier) is None,
                          'review_refusal_recovery_conflict')
        for row in _record_rows(records, 'review_output_correction_invocation', identifiers=('id', 'assignment_id')):
            if row.get('assignment_id') == identifier:
                _require_recovery(row['id'] in _record_group(records, 'review_output_correction'), 'review_invocation_pending')
    for kind in ('review_invocation', 'review_attempt', 'review_output_correction_invocation',
                 'review_output_correction', 'value_review', 'review_adjudication', 'problem_openness',
                 'review_task_acceptance'):
        _require_recovery(not any(_names_assignment(row, {malformed['id']})
                                  for row in _record_rows(records, kind)))
    invocation_ids = {row['id'] for kind in ('review_invocation', 'review_output_correction_invocation')
                      for row in _record_rows(records, kind, identifiers=('id', 'assignment_id'))
                      if row['assignment_id'] in members}
    for row in _record_rows(records, 'review_pool_membership'):
        if 'invocation_id' in row:
            _require_identifier(row['invocation_id'])
        if row.get('invocation_id') in invocation_ids and not row.get('released', False):
            _require_recovery(False, 'review_invocation_pending')
    for kind in ('review_reservation', 'review_pool_membership', 'review_task_execution', 'review_execution_plan'):
        for row in _record_rows(records, kind):
            if _names_assignment(row, members) and not row.get('released', False):
                _require_recovery(False, 'review_refusal_recovery_ambiguous')
    _require_recovery({row['id'] for row in _execution_children(records, prior['id'])} == {malformed['id']},
                      'review_refusal_recovery_conflict')
    _require_recovery(not _execution_children(records, malformed['id']), 'review_refusal_recovery_conflict')
    _require_recovery(all(_assignment_record(records, key)['recorded_revision'] <= malformed['recorded_revision']
                          for key in members), 'review_refusal_recovery_conflict')
    from .evaluation import Evaluation
    slot = _validated_slot_id(records, prior)
    for other in Evaluation.assignment_rows(records, role=prior['role'], slot_id=slot):
        _validate_assignment_record(other)
        _require_recovery(other['id'] in members or other['recorded_revision'] < prior['recorded_revision'],
                          'review_refusal_recovery_conflict')
    _require_recovery(not any(row.get('assignment_id') in members
        and row['recorded_revision'] > malformed['recorded_revision']
        for row in _record_rows(records, 'review_attempt', identifiers=('assignment_id',), revision=True)),
        'review_refusal_recovery_conflict')
    _require_recovery(protocol.find_replacement(records, malformed) is None, 'review_refusal_recovery_conflict')
    successor = find_output_successor(records, malformed)
    _require_recovery(successor is None, 'review_refusal_recovery_conflict')
    # A later scientific turn names an execution member even if its slot differs.
    from .evaluation import Evaluation
    for identifier in members:
        for row in Evaluation.assignment_rows(records, **{'context.prior_assignment_id': identifier}):
            _validate_assignment_record(row)
            _require_recovery(not (row['context'].get('prior_assignment_id') == identifier
                and row['recorded_revision'] > malformed['recorded_revision']), 'review_refusal_recovery_conflict')


def _authenticate_malformed_predecessor(records, artifacts, prior, malformed):
    from . import review_protocol as protocol, review_parts_v3 as parts
    packet = _assignment_packet(artifacts, malformed)
    original = _assignment_packet(artifacts, prior)
    for value in (packet, original):
        _validate_record(value, required=('review_parts',), bindings=('review_parts', KEY))
    _validate_record(malformed, required=('packet_digest', 'prompt', 'prompt_hash'), bindings=('prompt',))
    _validate_record(malformed['prompt'], required=('rendered_prompt_hash',))
    bindings = ('adapter', 'series_assignment_id', 'series_key', 'plan_digest', 'inventory', 'inventory_digest',
                'logical_packet', 'logical_packet_digest', 'state', 'state_digest', 'turn')
    _require_recovery(all(packet['review_parts'].get(key) == original['review_parts'].get(key) for key in bindings))
    construction_fields = {'id', 'context', 'slot_id', 'capacity_replacement_of', 'recorded_revision', 'packet',
                           'packet_digest', 'prompt', 'prompt_hash', 'history', 'review_parts', 'review_parts_plan'}
    _require_recovery({key: value for key, value in prior.items() if key not in construction_fields}
                      == {key: value for key, value in malformed.items() if key not in construction_fields})
    _require_recovery(packet.get('digest') == malformed['packet_digest']
                      == digest({key: value for key, value in packet.items() if key != 'digest'})
                      and malformed['prompt_hash'] == malformed['prompt']['rendered_prompt_hash']
                      and protocol._prompt_matches(malformed, packet=packet))
    projection = dict(copy.deepcopy(malformed), slot_id=_validated_slot_id(records, prior))
    validate_replacement_origin(records, artifacts, projection, packet)
    chain = parts.list_series(records, artifacts, malformed['id'])
    state = parts.build_series_state(parts.observe_series(records, artifacts, prior['id']))
    _require_recovery(digest(state) == packet['review_parts'].get('state_digest'))
    parts._validate_replayed_turn(records, artifacts, malformed, packet, state, chain[:-1])
    entries = packet.get(KEY, {}).get('refused', [])
    _require_recovery(isinstance(entries, list) and bool(entries))
    for entry in entries:
        _validate_record(entry, identifiers=('attempt_id', 'assignment_id'))
        attempt = _record_at(records, 'review_attempt', entry['attempt_id'], revision=True)
        owner = _assignment_record(records, entry['assignment_id'])
        _require_recovery(owner['recorded_revision'] < attempt['recorded_revision']
                          and protocol.authenticate_attempt(records, artifacts, owner, attempt))
    return packet, [entry['attempt_id'] for entry in entries]


def require_correctable_refusal(records, artifacts, attempt):
    """Refuse another closing call when only an immutable page can correct the defect."""
    _validate_record(attempt, identifiers=('id', 'assignment_id'))
    certificate = _record_group(records, 'review_output_refusal').get(attempt['id'])
    if certificate is None:
        return
    _validate_record(certificate, required=('check', 'details'), bindings=('details',))
    from .openness_final_pages import describe_composed_refusal
    from .review_parts_v3 import describe_composed_refusal as describe_parts_refusal
    from .review_session_v4 import describe_composed_refusal as describe_session_refusal
    for describe in (describe_composed_refusal, describe_parts_refusal, describe_session_refusal):
        context = describe(records, artifacts, attempt, certificate['check'], certificate['details'].get('path', ''))
        if context is not None and context.get('decision_row') is not None:
            raise ResearchError('review_slot_exhausted', 'The refused immutable page cannot be corrected by another closing answer.',
                dict(reason='immutable_page_refusal', assignment_id=attempt['assignment_id'], attempt_id=attempt['id'],
                     check=certificate['check'], path=certificate['details'].get('path', ''), decision_row=context['decision_row']))


def _recovery_diagnoses(records, attempt_ids, frozen_notice):
    """Retain revived carried entries without relabeling them as scientific refusals."""
    _validate_record(frozen_notice, required=('refused',))
    _require_recovery(isinstance(frozen_notice['refused'], list))
    entries = {}
    for entry in frozen_notice['refused']:
        _validate_record(entry, required=('status',), identifiers=('attempt_id',))
        entries[entry['attempt_id']] = entry
    diagnoses = {}
    for identifier in attempt_ids:
        _require_identifier(identifier)
        _require_recovery(identifier in entries)
        if entries[identifier]['status'] == 'not_refused':
            diagnoses[identifier] = None
        else:
            certificate = _record_at(records, 'review_output_refusal', identifier,
                                     required=('code', 'check', 'details'), bindings=('details',))
            diagnoses[identifier] = {key: copy.deepcopy(certificate[key]) for key in ('code', 'check', 'details')}
    return diagnoses


def _recovery_prompt_parameters(assignment):
    _validate_record(assignment, required=('prompt',), bindings=('prompt',))
    prompt = _validate_record(assignment['prompt'], required=('parameters',), bindings=('parameters',))
    parameters = _validate_record(prompt['parameters'], required=('base_prompt',), bindings=('base_prompt',))
    base = _validate_record(parameters['base_prompt'], required=('parameters',), bindings=('parameters',))
    return base['parameters']


def _validate_recovery_evidence(records, artifacts, assignment):
    prior, malformed, stop = validate_recovery_record_binding(records, assignment)
    historical = _historical_recovery_records(records, assignment['recorded_revision'])
    _require_unused_recovery_position(historical, artifacts, prior, malformed)
    packet, attempts = _authenticate_malformed_predecessor(historical, artifacts, prior, malformed)
    require_correctable_refusal(historical, artifacts, _record_at(historical, 'review_attempt', attempts[-1]))
    return historical, prior, malformed, stop, packet, attempts


def validate_recovery_origin(records, artifacts, assignment, packet=None):
    """Authenticate the frozen historical repair without requiring an unused current head."""
    from . import review_protocol as protocol, review_parts as parts
    try:
        historical, prior, malformed, stop, frozen, attempts = _validate_recovery_evidence(records, artifacts, assignment)
        packet = _assignment_packet(artifacts, assignment) if packet is None else packet
        _validate_record(packet, bindings=(KEY,))
        notice = packet.get(KEY, {})
        _require_recovery(notice.get('protocol') == notices.PROTOCOL_V2)
        route = _record_at(records, 'review_route', prior['route_id'])
        from .review_route_capacity import measure_capacity_value
        expected_notice = notices.build_refusal_notice(historical, artifacts, attempts, form=notice.get('form'),
            diagnoses=_recovery_diagnoses(historical, attempts, frozen[KEY]), protocol=notices.PROTOCOL_V2,
            measure=lambda value: measure_capacity_value(route, value), enforce_bounded_limit=True,
            position_binding=frozen[KEY].get('position_binding'))
        expected = notices.attach_refusal_notice(frozen, expected_notice)
        prompt = parts.build_packet_prompt(malformed['role'], _recovery_prompt_parameters(malformed), expected)
        _require_recovery(packet == expected and assignment.get('packet_digest') == expected['digest']
                          and assignment.get('prompt') == prompt and assignment.get('prompt_hash') == prompt['rendered_prompt_hash'])
    except ResearchError as error:
        if error.code in ('review_refusal_recovery_invalid', 'review_refusal_recovery_conflict',
                          'review_refusal_recovery_ambiguous', 'review_invocation_pending', 'review_slot_exhausted'):
            raise
        raise ResearchError('review_refusal_recovery_invalid', RECOVERY_MESSAGE, dict(cause=error.code))


def _require_recovery_ownership(records, assignment, prior, malformed):
    """Reject branches outside the retained execution path and its scientific descendants."""
    from .evaluation import Evaluation
    conflict = 'review_refusal_recovery_conflict'
    _require_recovery({row['id'] for row in _execution_children(records, prior['id'])} == {malformed['id']}, conflict)
    children = _execution_children(records, malformed['id'])
    _require_recovery(all(row['id'] == assignment['id'] for row in children), conflict)
    path, after_recovery = {prior['id'], malformed['id'], assignment['id']}, {assignment['id']}
    current = assignment
    while current['id'] in _record_group(records, 'review_assignment'):
        children = _execution_children(records, current['id'])
        _require_recovery(len(children) <= 1, conflict)
        if not children:
            break
        child = children[0]
        _require_recovery(child['id'] not in path and child['recorded_revision'] > current['recorded_revision'], conflict)
        path.add(child['id'])
        after_recovery.add(child['id'])
        current = child

    def descends_from_recovery(row):
        seen = set()
        while True:
            _validate_assignment_record(row)
            if row['id'] in seen:
                return False
            if row['id'] in after_recovery:
                return True
            seen.add(row['id'])
            parent_id = (read_replacement_link(row)[1] or row.get('context', {}).get('prior_assignment_id')
                         or row.get('history_assignment_id'))
            if parent_id is None:
                return False
            _require_identifier(parent_id)
            parent = _record_group(records, 'review_assignment').get(parent_id)
            if parent is None:
                return False
            _validate_assignment_record(parent, identifier=parent_id)
            if parent['recorded_revision'] >= row['recorded_revision']:
                return False
            row = parent

    slot = _validated_slot_id(records, prior)
    queries = [dict(role=prior['role'], slot_id=slot)]
    parent = prior.get('context', {}).get('prior_assignment_id')
    if parent is not None:
        queries.append({'role': prior['role'], 'context.prior_assignment_id': parent})
    for query in queries:
        for other in Evaluation.assignment_rows(records, **query):
            _validate_assignment_record(other)
            if other.get('dossier_id') != prior.get('dossier_id') or other['recorded_revision'] < prior['recorded_revision']:
                continue
            _require_recovery(other['id'] in path or descends_from_recovery(other), conflict)


def require_current_recovery_position(records, artifacts, assignment):
    """Retain current publication, requested-stop and competing-owner guards."""
    from .problem_delivery import require_unposted_review
    from .review_stop import find_stop, STOP_MESSAGE
    prior, malformed, stop = validate_recovery_record_binding(records, assignment)
    _require_recovery_ownership(records, assignment, prior, malformed)
    for row in _record_rows(records, 'review_assignment'):
        _validate_assignment_record(row)
    _validate_recovery_calls(records)
    from . import review_protocol as protocol
    from .review_failure_class import list_failure_position_assignments
    members = set(list_failure_position_assignments(records, artifacts, assignment)) | {prior['id'], malformed['id']}
    for identifier in members:
        member = assignment if identifier == assignment['id'] else _assignment_record(records, identifier)
        _require_recovery(not protocol.describe_assignment_calls(records, member)['pending'], 'review_invocation_pending')
    for row in _record_rows(records, 'review_output_correction_invocation', identifiers=('id', 'assignment_id')):
        if row['assignment_id'] in members and row['id'] not in _record_group(records, 'review_output_correction'):
            _require_recovery(False, 'review_invocation_pending')
    for row in _record_rows(records, 'review_stop', required=('scope', 'release', 'requested_revision'),
                            identifiers=('id',), bindings=('scope',)):
        scope = row['scope']
        _require_revision(row['requested_revision'])
        _require_identifier(scope.get('kind'))
        if scope['kind'] != 'store':
            _validate_record(scope, required=('slot_id', 'dossier_id'), identifiers=('role', 'root_assignment_id'))
        if row.get('release') is None and (scope.get('kind') == 'store'
                or scope.get('root_assignment_id') in {prior['id'], malformed['id'], assignment['id']}):
            raise ResearchError('review_chain_stopped', STOP_MESSAGE, dict(stop_id=row['id']))
    for member in (prior, malformed, assignment):
        require_unposted_review(records, member, artifacts)
        standing = find_stop(records, assignment_id=member['id'])
        if standing is not None:
            raise ResearchError('review_chain_stopped', STOP_MESSAGE, dict(stop_id=standing['id']))


def prepare_origin_recovery(records, artifacts, value, revision, *, read_committed_request):
    """Append one authenticated administrative successor through review.assignment."""
    from . import review_protocol as protocol, review_parts as parts
    from . import review_route_capacity as capacity
    from .review_refusal import classify_observed_output
    try:
        _require_revision(revision)
        binding = read_recovery_binding(value)
        _require_recovery(binding is not None and callable(read_committed_request))
        assignments = _record_group(records, 'review_assignment')
        malformed = assignments.get(binding['malformed_assignment_id'])
        _validate_assignment_record(malformed, identifier=binding['malformed_assignment_id'])
        _require_recovery(value['id'] not in assignments, 'review_refusal_recovery_conflict')
        record = copy.deepcopy(malformed)
        record.update(id=value['id'], context=copy.deepcopy(value['context']), recorded_revision=revision)
        prior = assignments.get(binding['assignment_id'])
        _validate_assignment_record(prior, identifier=binding['assignment_id'])
        record['slot_id'] = _validated_slot_id(records, prior)
        _require_recovery(all(value.get(key) == malformed.get(key) for key in ('route_id', 'dossier_id', 'role'))
                          and all(normalized_text(value[key]) == normalized_text(malformed[key])
                                  for key in ('reviewer_id', 'author_id'))
                          and ('subject' not in value or value['subject'] == malformed.get('subject')))
        historical, prior, malformed, stop, frozen, attempts = _validate_recovery_evidence(records, artifacts, record)
        receipt_id = stop.get('request_id', stop['id'])
        _require_identifier(receipt_id)
        receipt = read_committed_request(receipt_id)
        _validate_record(receipt, required=('response',), bindings=('response',))
        _require_recovery(receipt.get('operation') == 'review.series_stop'
                          and receipt.get('payload') == {'stop': stop}
                          and receipt.get('response', {}).get('result') == stop
                          and receipt['response'].get('revision') == stop['recorded_revision'])
        require_current_recovery_position(records, artifacts, record)
        source_attempts = [identifier for identifier in attempts
                           if _record_at(historical, 'review_attempt', identifier,
                                         identifiers=('assignment_id',))['assignment_id'] == prior['id']]
        _require_recovery(source_attempts and all(classify_observed_output(historical, artifacts, identifier)
                          is not None for identifier in source_attempts))
        route = _record_at(records, 'review_route', prior['route_id'])
        _require_recovery(digest(route) == prior.get('route_digest') == malformed.get('route_digest'))
        def prepare_turn(notice):
            packet = notices.attach_refusal_notice(frozen, notice)
            prompt = parts.build_packet_prompt(malformed['role'], _recovery_prompt_parameters(malformed), packet)
            return packet, prompt
        plan = capacity.read_chain_capacity_plan(artifacts, malformed)
        selected = notices.select_refusal_notice(historical, artifacts, attempts, route=route, role=malformed['role'],
            prompt=None, packet=None, diagnoses=_recovery_diagnoses(historical, attempts, frozen[KEY]), prepare_turn=prepare_turn,
            task_characters=None, task_limit_characters=frozen[parts.KEY]['capacity']['request_bound']['text_characters'],
            capacity_plan=plan, turn_kind=frozen[parts.KEY]['kind'], protocol=notices.PROTOCOL_V2,
            position_binding=frozen[KEY].get('position_binding'))
        if selected['notice'] is None:
            raise ResearchError('review_input_too_large', notices.NOTICE_DELIVERY_MSG, dict(trials=selected['trials']))
        packet, prompt = prepare_turn(selected['notice'])
        record.update(packet=protocol._put_json(artifacts, packet), packet_digest=packet['digest'],
                      prompt=prompt, prompt_hash=prompt['rendered_prompt_hash'])
        return [immutable_record(records, 'review_assignment', value['id'], record)], record
    except ResearchError as error:
        if error.code.startswith('review_refusal_recovery_') or error.code in (
                'review_slot_exhausted', 'review_invocation_pending', 'review_input_too_large',
                'review_refusal_notice_metadata_too_large', 'problem_already_posted', 'review_chain_stopped'):
            raise
        raise ResearchError('review_refusal_recovery_invalid', RECOVERY_MESSAGE, dict(cause=error.code))


def read_recovery_closure_edge(records, assignment):
    """Expose records-only closure ownership without granting delivery or invocation."""
    binding = read_recovery_binding(assignment)
    if binding is None:
        return None
    _validate_assignment_record(assignment)
    if 'capacity_replacement_of' in assignment:
        parent = _record_group(records, 'review_assignment').get(assignment['capacity_replacement_of'])
        _validate_assignment_record(parent, identifier=assignment['capacity_replacement_of'])
        _require_recovery(read_recovery_binding(parent) == binding
                          and parent['recorded_revision'] < assignment['recorded_revision'])
        return None
    prior, malformed, stop = validate_recovery_record_binding(records, assignment)
    _require_recovery_ownership(records, assignment, prior, malformed)
    return dict(protocol=RECOVERY_PROTOCOL, execution_parent_id=malformed['id'], evidence_parent_id=prior['id'],
                slot_id=assignment['slot_id'], replacement_ordinal=binding['replacement_ordinal'])


def validate_administrative_recovery_edge(records, artifacts, assignment):
    """Bridge the full historical validator to the US12 Section 5 closure contract."""
    edge = read_recovery_closure_edge(records, assignment)
    if edge is None:
        return None
    validate_recovery_origin(records, artifacts, assignment)
    prior, malformed, stop = validate_recovery_record_binding(records, assignment)
    return dict(protocol='exactory-review-refusal-recovery-v1', recovery_assignment_id=assignment['id'],
        replaced_assignment_id=malformed['id'], refusal_assignment_id=prior['id'],
        scientific_predecessor_id=malformed.get('context', {}).get('prior_assignment_id'),
        slot_id=edge['slot_id'], replacement_ordinal=edge['replacement_ordinal'],
        recovery_assignment_digest=digest(assignment), replaced_assignment_digest=digest(malformed),
        refusal_assignment_digest=digest(prior), stop_id=stop['id'], stop_digest=digest(stop))
