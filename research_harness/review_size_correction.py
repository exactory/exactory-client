"""Bounded correction helpers for authenticated reading and request answers.

The caller supplies two complete answer validators. ``collect_failures`` returns
all upper size failures only after checking every other rule. ``validate_answer``
performs the unchanged complete validation of the composed answer. Both receive
(records, artifacts, assignment, original_packet, output). Neither may publish
reading credit. Invocation and observation storage belong to the shared correction
dispatcher, which must record a start before calling the reviewer.
"""

from __future__ import annotations

import copy
import json
import re

from .errors import ResearchError
from .evidence import digest
from .operations import fields, text
from . import review_route_capacity as capacity, review_transport as transport


PROTOCOL = 'exactory-review-reading-size-correction-v1'
PROMPT = (
    'Your reading answer was refused because one string exceeds its size allowance. '
    'The request identifies that string by a JSON Pointer and gives its measured size, bounds and character costs. '
    'Return {"path": "{path}", "text": "{shortened_text}"} or '
    '{"correction": "declined", "reason": "{reason}"}. '
    'Preserve the meaning, qualifications and evidence references of the original string. '
    'Every other part of the original answer will remain unchanged. No new source material is delivered. '
    "The complete composed answer must pass the original assignment's checks.")
PLANNER_EXPLANATION = (
    'A size correction can replace only {path}. '
    'This correction uses one remaining replacement opportunity for this position.')
FAILURE_EXPLANATION = (
    'The size correction was not accepted. The original answer and refusal remain retained. '
    'Continue only through the next action reported for this position.')
COMPOSITION = 'original-output-plus-observed-size-delta'
PAYLOAD_FIELDS = (('id', 'assignment_id', 'route_id'), ())
_TARGET_PATH = re.compile(r'/(?:notes|gaps/(?:0|[1-9][0-9]*)/text|excerpts/(?:0|[1-9][0-9]*)/purpose)')


def _reject(message):
    raise ResearchError('review_size_correction_ineligible', message)


def _locate_string(output, path):
    if not isinstance(path, str) or _TARGET_PATH.fullmatch(path) is None:
        _reject('Only notes, a gap text or an excerpt purpose can receive a size correction.')
    try:
        if path == '/notes':
            container, member = output, 'notes'
        else:
            _, collection, index, member = path.split('/')
            rows = output[collection]
            if not isinstance(rows, list):
                _reject('The correction pointer must name an existing string member.')
            container = rows[int(index)]
        if not isinstance(container, dict) or not isinstance(container[member], str):
            _reject('The correction pointer must name an existing string member.')
        return container, member
    except (KeyError, IndexError, TypeError, ValueError, OverflowError):
        _reject('The correction pointer must name an existing string member.')


def collect_size_failure(failures, route, value, *, path, maximum_characters=None, maximum_cost=None):
    """Collect an upper size failure without replacing any non-size validation.

    Validators call this at the existing size predicates, check lower bounds and
    all other rules themselves, and raise a collected failure before returning
    from their public validation entry point. Costs use the retained plan's route.
    """
    if not isinstance(value, str) or '\x00' in value:
        _reject('A size correction requires a valid string, without NUL characters.')
    try:
        value.encode('utf-8')
    except UnicodeEncodeError:
        _reject('A size correction requires valid UTF-8 text.')
    bounds = (maximum_characters, maximum_cost)
    if (all(bound is None for bound in bounds)
            or any(bound is not None and (type(bound) is not int or bound < 0) for bound in bounds)):
        _reject('Size allowances must contain a nonnegative integer upper bound.')
    empty_cost = capacity.measure_capacity_value(route, '')

    def measure(value):
        return capacity.measure_capacity_value(route, value) - empty_cost

    cost = measure(value)
    if ((maximum_characters is not None and len(value) > maximum_characters)
            or (maximum_cost is not None and cost > maximum_cost)):
        failures.append(dict(path=path, characters=len(value), serialized_cost=cost,
            maximum_characters=maximum_characters, maximum_cost=maximum_cost,
            character_costs=dict(quote=measure('"'), backslash=measure('\\'), line_break=measure('\n'))))


def build_packet(original_output, failures, *, assignment_id, attempt_id, request_digest,
                 reviewer_id, source_packet_digest):
    """Build a packet from the complete collector's result, with no source delivery.

    This pure builder does not establish observation provenance. Command callers
    use ``prepare_packet`` to authenticate the raw answer and its retained refusal.
    """
    if (not isinstance(original_output, dict) or original_output.get('stage') not in ('reading', 'request')
            or not isinstance(failures, list) or len(failures) != 1 or not isinstance(failures[0], dict)):
        _reject('Exactly one oversized string in an otherwise valid reading or request answer is required.')
    failure = failures[0]
    container, member = _locate_string(original_output, failure.get('path'))
    characters = failure.get('characters')
    cost = failure.get('serialized_cost')
    upper = failure.get('maximum_characters')
    cost_upper = failure.get('maximum_cost')
    if (type(characters) is not int or characters != len(container[member])
            or any(bound is not None and (type(bound) is not int or bound < 0) for bound in (upper, cost_upper))
            or (cost_upper is not None and (type(cost) is not int or cost < 0))
            or not ((upper is not None and characters > upper)
                    or (cost_upper is not None and cost > cost_upper))):
        _reject('The size diagnostic must identify the original string and an exceeded upper bound.')
    return dict(protocol=PROTOCOL, original_output=copy.deepcopy(original_output), delivered_source_units=0,
        diagnostic=dict(assignment_id=assignment_id, attempt_id=attempt_id, reviewer_id=reviewer_id,
            original_output_digest=digest(original_output), original_request_digest=request_digest,
            source_packet_digest=source_packet_digest, size=copy.deepcopy(failure)))


def read_position_allowance(records, artifacts, assignment, *, invocation_id=None):
    """Count retained starts across all assignments of this scientific position.

    Replay excludes its own invocation, never another position's invocation. The
    shared refusal planner must include ``size_corrections_used`` in replacement
    accounting, even when an invocation has no observation or was declined.
    """
    from .review_failure_class import list_failure_position_assignments
    from .review_refusal_replacement import read_replacement_link
    identifiers = set(list_failure_position_assignments(records, artifacts, assignment))
    replacements = sum(read_replacement_link(records['review_assignment'][identifier])[0] == 'output_refused'
                       for identifier in identifiers)
    corrections = [row for row in records.get('review_output_correction_invocation', {}).values()
                   if row['assignment_id'] in identifiers and row.get('protocol') == PROTOCOL
                   and row['id'] != invocation_id]
    return dict(assignment_ids=sorted(identifiers), replacements_used=replacements,
                size_corrections_used=len(corrections), remaining_replacements=max(0, 2 - replacements - len(corrections)))


def require_position_available(records, artifacts, assignment, *, invocation_id=None):
    from .review_stop import find_stop, STOP_MESSAGE
    stop = find_stop(records, assignment_id=assignment['id'])
    if stop is not None:
        raise ResearchError('review_chain_stopped', STOP_MESSAGE, dict(stop_id=stop['id']))
    allowance = read_position_allowance(records, artifacts, assignment, invocation_id=invocation_id)
    if any(records['review_assignment'][identifier].get('recorded_revision', 0) > assignment.get('recorded_revision', 0)
           for identifier in allowance['assignment_ids']):
        raise ResearchError('review_assignment_superseded', 'Continue the current assignment of this scientific position.')
    if allowance['size_corrections_used'] or not allowance['remaining_replacements']:
        raise ResearchError('review_correction_exhausted',
            'One size correction per position spends one remaining replacement opportunity, including failure or decline.',
            allowance)
    return allowance


def read_correction_route(records, artifacts, assignment, route_id):
    """Require the same provider and model on a currently verified route."""
    from . import review_protocol as protocol
    original = records['review_route'][assignment['route_id']]
    route = records.get('review_route', {}).get(route_id)
    if (route is None or route['adapter'] != original['adapter'] or route['model'] != original['model']
            or route['endpoint'] != original['endpoint']):
        raise ResearchError('review_correction_route_mismatch', 'The size correction must use the same provider and model.')
    if (route_id in protocol.retired_routes(records)
            or protocol.route_state(records, artifacts, route_id)['context_status'] != 'verified_for_route'):
        _reject('The size correction requires a current verified route.')
    return route


def _require_positive_int_revision(value, name):
    if type(value) is not int or value < 1:
        _reject(name + ' must be a positive integer revision.')
    return value


def _filter_post_and_stop_records(records, max_revision):
    """Reconstruct stop boundaries and posts at a historical invocation's revision."""
    if max_revision is None:
        return records
    _require_positive_int_revision(max_revision, 'as_of_revision')
    filtered = dict(records)
    if 'review_stop' in records:
        filtered['review_stop'] = {}
        for key, row in records['review_stop'].items():
            requested_revision = _require_positive_int_revision(row.get('requested_revision'), 'stop requested_revision')
            release = row.get('release')
            if release is not None:
                if not isinstance(release, dict):
                    _reject('The stop release must be an object containing release.revision.')
                release_revision = _require_positive_int_revision(release.get('revision'), 'stop release.revision')
            if requested_revision <= max_revision:
                filtered['review_stop'][key] = (dict(row, release=None)
                    if release is not None and release_revision > max_revision else row)
    if 'problem_post' in records:
        filtered['problem_post'] = {
            key: row for key, row in records['problem_post'].items()
            if _require_positive_int_revision(row.get('recorded_revision'), 'post recorded_revision') <= max_revision
        }
    return filtered


def prepare_packet(records, artifacts, assignment_id, *, collect_failures, invocation_id=None,
                   as_of_revision=None):
    """Authenticate the latest refused raw answer before collecting every size failure."""
    from . import review_context_repair as repair, review_protocol as protocol, review_refusal as refusal
    from .problem_delivery import require_unposted_review
    assignment = records.get('review_assignment', {}).get(assignment_id)
    if assignment is None:
        _reject('Retain the original reading assignment.')
    guard_records = _filter_post_and_stop_records(records, as_of_revision)
    require_position_available(guard_records, artifacts, assignment, invocation_id=invocation_id)
    require_unposted_review(guard_records, assignment, artifacts)
    repair.require_current_slot(records, assignment)
    protocol.validate_assignment_inventories(records, artifacts, assignment_id)
    source = protocol._read_json(artifacts, assignment['packet'])
    if not (source.get('reading_turn', source.get('reading_final', {})).get('protocol') == 'exactory-openness-reading-v7'
            or source.get('source_rules') in ('exactory-independent-review-sources-v4',
                                              'exactory-independent-review-sources-v5')
            and ('session_turn' in source or 'session_final' in source)):
        _reject('Only a supported v7 reading or v4/v5 session request answer is eligible.')
    route = records['review_route'][assignment['route_id']]
    if (not protocol._prompt_matches(assignment) or assignment['route_digest'] != digest(route)
            or assignment['route_id'] in protocol.retired_routes(records)
            or assignment['context_state']['context_status'] != 'verified_for_route'
            or any(row['assignment_id'] == assignment_id and row['kind'] == 'contamination'
                   for row in records.get('review_context_event', {}).values())):
        _reject('The original assignment must retain its exact prompt, route and independent context.')
    if any(row['assignment_id'] == assignment_id and row['id'] not in records.get('review_attempt', {})
           for row in records.get('review_invocation', {}).values()):
        _reject('Reconcile the pending scientific invocation before a size correction.')
    attempts = sorted((row for row in records.get('review_attempt', {}).values()
                       if row['assignment_id'] == assignment_id and row['status'] == 'completed'),
                      key=lambda row: row['recorded_revision'])
    if not attempts:
        _reject('Retain a completed, authenticated answer and its native refusal.')
    from .review_failure_class import classify_attempt
    if any(classify_attempt(records, artifacts, earlier) is None for earlier in attempts[:-1]):
        _reject('A previously usable scientific answer cannot be replaced by a size correction.')
    attempt = attempts[-1]
    raw = protocol.read_raw_observation(records, artifacts, attempt['id'])
    certificate = records.get('review_output_refusal', {}).get(attempt['id'])
    if (not protocol.authenticate_attempt(records, artifacts, assignment, attempt)
            or raw['status'] != 'completed' or not raw['instrumented']
            or raw['raw_output_digest'] != digest(raw['raw_output'])
            or raw['request_digest'] != attempt['request_digest']
            or certificate is None or certificate.get('protocol') != refusal.PROTOCOL
            or certificate.get('assignment_id') != assignment_id or certificate.get('attempt_id') != attempt['id']
            or certificate.get('output_digest') != raw['raw_output_digest']
            or certificate.get('request_digest') != raw['request_digest']
            or certificate.get('recorded_revision', -1) <= attempt['recorded_revision']):
        _reject('The latest answer must retain its exact authenticated native refusal.')
    if not callable(collect_failures):
        _reject('A complete size collector for the original answer contract is required.')
    failures = collect_failures(records, artifacts, assignment, source, raw['raw_output'])
    return build_packet(raw['raw_output'], failures, assignment_id=assignment_id, attempt_id=attempt['id'],
        request_digest=raw['request_digest'], reviewer_id=assignment['reviewer_id'], source_packet_digest=digest(source))


def build_request(records, artifacts, assignment_id, route_id, *, collect_failures):
    """Build and measure the exact correction request without sending or saving it."""
    from . import review_preflight, review_protocol as protocol
    packet = prepare_packet(records, artifacts, assignment_id, collect_failures=collect_failures)
    assignment = records['review_assignment'][assignment_id]
    route = read_correction_route(records, artifacts, assignment, route_id)
    request = transport.request_body(route, PROMPT, packet)
    plan = (capacity.read_chain_capacity_plan(artifacts, assignment)
            if assignment.get('capacity_plan_kind') is not None else None)
    observations = []
    if plan is not None:
        source = protocol._read_json(artifacts, assignment['packet'])
        binding = next((source[key] for key in ('reading_turn', 'reading_final', 'session_turn',
                                                'session_final', 'session_combine') if key in source), {})
        bounds = binding['capacity']
        observations.append(dict(material_allowance=bounds.get('level_material_allowance', bounds['material_allowance'])))
    report = review_preflight.build_report(records, artifacts, route, assignment['role'], PROMPT, packet, request,
        capacity_plan=plan, turn_kind=assignment.get('capacity_plan_kind'), observations=observations)
    preflight = review_preflight.check_request(report, request, correction_packet=packet)
    measured = capacity.measure_request(route, request, records=records, artifacts=artifacts)
    if not measured['fits']:
        raise ResearchError('review_input_too_large', 'The complete size correction request does not fit the route.',
                            dict(phase='dispatch_preflight', preflight=preflight, measurement=measured))
    return dict(packet=packet, route=route, request=request, preflight=preflight)


def validate_output(records, artifacts, assignment, packet, output, *, validate_answer):
    """Replace exactly the supplied string, then run the complete original validator.

    A valid decline returns None. The dispatcher retains the raw correction and
    records declined, invalid or failed observations without restoring allowance.
    """
    from . import review_protocol as protocol
    diagnostic = packet['diagnostic']
    if (packet.get('protocol') != PROTOCOL or diagnostic['assignment_id'] != assignment['id']
            or digest(packet['original_output']) != diagnostic['original_output_digest']):
        raise ResearchError('review_correction_invalid', 'The size correction must retain its exact raw target.')
    if isinstance(output, dict) and output.get('correction') == 'declined':
        fields(output, ('correction', 'reason'), code='review_correction_invalid')
        text(output['reason'], 'Decline reason', code='review_correction_invalid')
        return None
    fields(output, ('path', 'text'), code='review_correction_invalid')
    if output['path'] != diagnostic['size']['path'] or not isinstance(output['text'], str):
        raise ResearchError('review_correction_invalid', 'Replace only the supplied string at its exact JSON Pointer.')
    expected = copy.deepcopy(packet['original_output'])
    container, member = _locate_string(expected, output['path'])
    container[member] = output['text']
    source = protocol._read_json(artifacts, assignment['packet'])
    if digest(source) != diagnostic['source_packet_digest']:
        raise ResearchError('review_correction_invalid', 'The original assignment packet must remain unchanged.')
    validate_answer(records, artifacts, assignment, source, expected)
    return expected


def authenticate_observation(records, artifacts, invocation, observation, *, collect_failures):
    """Authenticate correction bytes against the store at invocation admission."""
    from . import review_protocol as protocol
    from .review_answer_recovery import derive_output
    from .review_codex_transport import read_route_effort
    revision = _require_positive_int_revision(invocation.get('recorded_revision'), 'as_of_revision')
    assignment = records['review_assignment'][invocation['assignment_id']]
    packet = prepare_packet(records, artifacts, assignment['id'], collect_failures=collect_failures,
                            invocation_id=invocation['id'], as_of_revision=revision)
    route = read_correction_route(records, artifacts, assignment, invocation['route_id'])
    request = protocol._read_json(artifacts, invocation['request'])
    response = protocol._read_json(artifacts, observation['response'])
    output = protocol._read_json(artifacts, observation['output'])
    maximum = capacity.describe_route_capacity(route)['output_tokens']['value']
    used = (observation.get('usage') or {}).get('output_tokens')
    if (invocation.get('protocol') != PROTOCOL or observation.get('protocol') != PROTOCOL
            or observation.get('origin') != 'instrumented' or observation.get('invocation_id') != invocation['id']
            or observation.get('native_rollout_error') is not None
            or invocation['packet_digest'] != digest(packet) or invocation['prompt_hash'] != digest(PROMPT)
            or invocation['diagnostic'] != packet['diagnostic'] or invocation['route_digest'] != digest(route)
            or request != transport.request_body(route, PROMPT, packet)
            or observation['request_digest'] != digest(request) or observation['route_digest'] != digest(route)
            or observation['runtime'] != route['runtime'] or observation['status'] != 'completed'
            or observation.get('observed_model') != route['model'] or response.get('model') != route['model']
            or protocol._read_json(artifacts, observation['request']) != request
            or derive_output(dict(observation, output=output), response) != output
            or type(used) is int and type(maximum) is int and used >= maximum
            or not protocol.verify_route_context(artifacts, route, request, response)):
        raise ResearchError('review_correction_unverified', 'The exact same-reviewer size correction must authenticate.')
    if route['adapter'] == 'codex_cli_v1':
        events = protocol._read_json(artifacts, observation['native_rollout'])
        contexts = [event['payload'] for event in events if event.get('type') == 'turn_context']
        if (digest(events) != response.get('context_evidence', {}).get('rollout_digest') or len(contexts) != 1
                or contexts[0].get('model') != route['model'] or contexts[0].get('effort') != read_route_effort(route)):
            raise ResearchError('review_correction_unverified', 'The native correction turn must retain its route model and effort.')
    return assignment, packet, output


def selected_correction(records, artifacts, assignment_id, *, collect_failures, validate_answer):
    """Select only an authenticated accepted composition; retain raw answers and refusals."""
    from . import review_protocol as protocol
    invocations = [row for row in records.get('review_output_correction_invocation', {}).values()
                   if row['assignment_id'] == assignment_id]
    if len(invocations) != 1 or invocations[0].get('protocol') != PROTOCOL:
        return None
    invocation = invocations[0]
    result = records.get('review_output_correction', {}).get(invocation['id'])
    if result is None or result.get('correction_status') != 'accepted':
        return None
    try:
        revision = _require_positive_int_revision(invocation.get('recorded_revision'), 'as_of_revision')
        if (any(result.get(key) != invocation.get(key)
                for key in ('id', 'assignment_id', 'route_id', 'protocol', 'diagnostic'))
                or result['recorded_revision'] <= revision):
            return None
        origin = protocol.read_origin(records, artifacts, revision)
        assignment, packet, output = authenticate_observation(origin.records, origin, invocation, result,
                                                             collect_failures=collect_failures)
        corrected = validate_output(origin.records, origin, assignment, packet, output, validate_answer=validate_answer)
        if (corrected is None or result.get('composition') != COMPOSITION
                or json.loads(artifacts.read(result['corrected_output'])) != corrected):
            return None
        return dict(id=result['id'], attempt_id=packet['diagnostic']['attempt_id'], output=corrected,
            route_id=invocation['route_id'], source_raw_output_digest=packet['diagnostic']['original_output_digest'],
            corrected_raw_output_digest=digest(corrected))
    except (ResearchError, ValueError, TypeError, KeyError, OSError):
        return None
