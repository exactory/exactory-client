"""Versioned, filtered refusal notices and prospective replacement measurements.

Admission authenticates the refused attempts before calling this module. The notice copies their
admission diagnoses without rechecking validators. The later replacement planner owns the next step
when neither measured form fits; stored packets never reselect a form during authentication.
"""

from __future__ import annotations

import copy
import hashlib
import json

from . import review_excerpts, review_preflight, review_transport, review_route_capacity as capacity
from .errors import ResearchError
from .evidence import digest
from .review_refusal import CONTRACT_CHECKS, CONTRACT_CHECKS_V1, READ_CAP_NOTICE_FIELDS, READ_CAP_MEASUREMENT

PROTOCOL = 'exactory-review-output-refusal-notice-v1'
PROTOCOL_V2 = 'exactory-review-output-refusal-notice-v2'
CURRENT_PROTOCOL = PROTOCOL_V2
SUPPORTED_PROTOCOLS = (PROTOCOL, PROTOCOL_V2)
PAGED_POSITION_BINDING = 'exactory-review-paged-refusal-position-v1'
REFUSED_ATTEMPT_LIMIT = 4
REFUSAL_ENTRY_CHARACTERS = 6_000
REFUSAL_DETAILS_CHARACTERS = 4_000
REFUSED_PART_CHARACTERS = 20_000
BOUNDED_NOTICE_CHARACTERS = 45_000
NOTICE_PARAGRAPH_CHARACTERS = 2_000
COMPOSED_CLOSING_ANSWER_CHARACTERS = 2_000
COMPOSED_REFUSAL_CHARACTERS = 10_000
INVALID_NOTICE_ARGUMENTS_MSG = ('These arguments build no refusal notice. Set form to whole or bounded, and give one to '
                                'four distinct ids of refused attempts.')
NOTICE_METADATA_TOO_LARGE_MSG = (
    'The entry of one refusal still exceeds 6,000 characters after its details are shortened. Its identifiers, '
    'its path and its message stay unchanged, so no replacement can carry this refusal. Run review-series on the '
    'head and take the step of its role.')
BOUNDED_NOTICE_METADATA_TOO_LARGE_MSG = (
    'The bounded refusal notice of this position still exceeds 45,000 characters, counted as the request of '
    'the route carries them, after its details and its refused part are shortened. The identifiers, the '
    'paths and the messages of its entries stay unchanged, so no replacement can carry these refusals. '
    'details.characters gives the size against details.limit_characters. Run review-series on the head and '
    'take the step that it plans.')
NOTICE_DELIVERY_MSG = (
    'The request of the replacement does not carry the refusal notice unchanged within the limits of the route '
    'and of the task; the details give the measurements. Run review-series on the head and take the step that it '
    'plans.')


def _serialize_value(value):
    """Use the packet serializer so escaping counts in every bound and task measurement."""
    return json.dumps(value, ensure_ascii=False, sort_keys=True, allow_nan=False)


def _measure_serialized_value(value):
    return len(_serialize_value(value))


def _retain_value(value, limit, measure):
    """Keep an exact small value, or its serialized head, text digest and full character count."""
    text = _serialize_value(value)
    if measure(value) <= limit:
        return copy.deepcopy(value)
    retained = {'head': '', 'sha256': hashlib.sha256(text.encode('utf-8')).hexdigest(),
                'characters': len(text), 'complete': False}
    low, high = 0, min(limit, len(text))
    while low < high:
        middle = (low + high + 1) // 2
        retained['head'] = text[:middle]
        if measure(retained) <= limit:
            low = middle
        else:
            high = middle - 1
    retained['head'] = text[:low]
    return retained


def _retain_details(details, original, limit, measure):
    """Fit the shortest details first, starting from the cheapest form of each value."""
    if measure(details) <= limit:
        return details
    shortest = sorted((measure(value), key) for key, value in details.items())
    retained = {}
    for characters, key in shortest:
        hashed = {'sha256': digest(original[key])}
        retained[key] = details[key] if characters <= measure(hashed) else hashed
    if measure(retained) > limit:
        return _retain_value(details, limit, measure)
    for characters, key in shortest:
        if retained[key] is details[key]:
            continue
        room = limit - measure(retained) + measure(retained[key])
        if characters <= room:
            retained[key] = details[key]
        else:
            preview = _retain_value(details[key], room, measure)
            if measure(preview) <= room:
                retained[key] = preview
            break
    return retained


def _build_refused_entry(certificate, diagnosis, measure, *, protocol=CURRENT_PROTOCOL, cap_source=None):
    """Copy only the registered details; identify every other detail by its digest."""
    entry = {key: certificate[key] for key in ('assignment_id', 'attempt_id', 'output_digest')}
    entry.update(refusal_digest=digest(certificate), status='not_refused' if diagnosis is None else 'refused')
    if diagnosis is None:
        return _check_entry_bound(entry, measure)
    registry = CONTRACT_CHECKS_V1 if protocol == PROTOCOL else CONTRACT_CHECKS
    allowed = registry[diagnosis['check']]['notice_fields']
    details = diagnosis.get('details') or {}
    # These combinations are emitted by the paged composition validators.
    if ((diagnosis['check'], diagnosis['code']) in (
            ('review.shape', 'review_composition_conflict'), ('native.output', 'invalid_native_review'),
            ('openness.finding', 'openness_finding_invalid'))
            and details.get('size') in ('page_fields', 'page_row', 'closing_total', 'coverage',
                                        'serialized_value', 'serialized_string', 'serialized_key', 'text_characters')):
        allowed += ('size', 'characters', 'maximum_characters', 'key_sha256', 'path_sha256')
    filtered = {key: copy.deepcopy(value) if key in allowed else {'sha256': digest(value)}
                for key, value in details.items() if key not in (
                    'message', 'path', 'harness_exception', 'composed_finding', 'composed_review', 'composed_output')}
    entry.update(code=diagnosis['code'], check=diagnosis['check'], path=details.get('path', ''),
                 message=details.get('message', ''), details={})
    room = REFUSAL_ENTRY_CHARACTERS - measure(entry) + measure(entry['details'])
    if cap_source is None:
        entry['details'] = _retain_details(filtered, details, max(0, min(REFUSAL_DETAILS_CHARACTERS, room)), measure)
    else:
        entry['cap_diagnostics_source'] = cap_source
        mandatory = {key: filtered.pop(key) for key in READ_CAP_NOTICE_FIELDS}
        entry['details'] = dict(mandatory)
        _check_entry_bound(entry, measure)
        room = min(REFUSAL_DETAILS_CHARACTERS - measure(mandatory) + measure({}),
                   REFUSAL_ENTRY_CHARACTERS - measure(entry) + measure({}))
        optional = _retain_details(filtered, details, max(0, room), measure)
        # Retention of optional material must never replace the mandatory details object.
        if filtered and isinstance(optional, dict) and not ('complete' in optional and 'sha256' in optional):
            entry['details'].update(optional)
        while measure(entry['details']) > REFUSAL_DETAILS_CHARACTERS:
            optional_keys = entry['details'].keys() - mandatory.keys()
            if not optional_keys:
                raise ResearchError('review_refusal_notice_metadata_too_large', NOTICE_METADATA_TOO_LARGE_MSG,
                    dict(refusal_digest=entry['refusal_digest'], characters=measure(entry['details']),
                         limit_characters=REFUSAL_DETAILS_CHARACTERS))
            largest = max(optional_keys, key=lambda key: (measure(entry['details'][key]), key))
            del entry['details'][largest]

    return _check_entry_bound(entry, measure)


def _check_entry_bound(entry, measure):
    """Keep exact metadata within the same bound for either diagnosis status."""
    # Legacy identifiers have no size limit. Their exact strings must still locate the frozen certificates;
    # changing their type to a retention object would break replacement origin authentication.
    characters = measure(entry)
    if characters > REFUSAL_ENTRY_CHARACTERS:
        raise ResearchError('review_refusal_notice_metadata_too_large', NOTICE_METADATA_TOO_LARGE_MSG,
                            {'refusal_digest': entry['refusal_digest'], 'characters': characters,
                             'limit_characters': REFUSAL_ENTRY_CHARACTERS})
    return entry


def _read_refused_part(output, path):
    """Read a JSON pointer, including arrays; a missing refused field has no fabricated value."""
    value = output
    if path == '':
        return value, True
    if not isinstance(path, str) or not path.startswith('/'):
        return None, False
    for component in path[1:].split('/'):
        key = component.replace('~1', '/').replace('~0', '~')
        if isinstance(value, dict) and key in value:
            value = value[key]
        elif isinstance(value, list) and key.isascii() and key.isdigit() and (key == '0' or not key.startswith('0')):
            # Compare as text first: an arbitrarily long pointer component need not become an integer.
            if len(key) > len(str(len(value))) or int(key) >= len(value):
                return None, False
            value = value[int(key)]
        else:
            return None, False
    return value, True


def _replacement_ancestors(records, artifacts, assignment):
    """Authenticate only earlier links of this position, never sibling scientific turns."""
    from . import review_refusal_replacement as replacement
    from .review_failure_class import list_failure_position_assignments
    position = set(list_failure_position_assignments(records, artifacts, assignment))
    seen, count = set(), 0
    while True:
        if assignment['id'] in seen or assignment['id'] not in position:
            raise ResearchError('review_refusal_replacement_origin_invalid', replacement.REPLACEMENT_ORIGIN_MSG)
        seen.add(assignment['id'])
        kind, identifier = replacement.read_replacement_link(assignment)
        if kind == replacement.RECOVERY_LINK_KIND:
            replacement.validate_recovery_origin(records, artifacts, assignment)
            return count + replacement.read_recovery_binding(assignment)['replacement_ordinal']
        if identifier is None:
            return count
        prior = records.get('review_assignment', {}).get(identifier)
        if prior is None or prior['recorded_revision'] >= assignment['recorded_revision']:
            raise ResearchError('review_refusal_replacement_origin_invalid', replacement.REPLACEMENT_ORIGIN_MSG)
        if kind == 'output_refused':
            replacement.validate_replacement_origin(records, artifacts, assignment)
            count += 1
        assignment = prior


def build_gap_guidance(records, artifacts, certificate):
    """Bind syntax guidance to the refused quotation and its exact retained evidence."""
    from . import native_review, review_protocol as protocol
    assignment = records['review_assignment'][certificate['assignment_id']]
    remaining = max(0, 2 - _replacement_ancestors(records, artifacts, assignment) - 1)
    guidance = dict(refusal_digest=digest(certificate), original_path=certificate['details'].get('path', ''),
        remaining=remaining, recovery=(
            'This position has {remaining} permitted replacements remaining.'.format(remaining=remaining)
            if remaining else 'This position has no permitted replacement remaining. The raw answers remain retained, '
            'and none has been recorded as an openness finding.'))
    if certificate['details'].get('rule') != 'gap_basis':
        return guidance
    packet = protocol._read_json(artifacts, assignment['packet'])
    if assignment.get('reading_chain'):
        from . import openness_reading_v7 as v7
        plan, _, state = v7.read_bound_state(artifacts, assignment, packet)
        packet = copy.deepcopy(packet)
        packet['native'] = protocol._read_json(artifacts, assignment['context']['native_packet'])
        if 'page_plan_digest' in packet.get('reading_final', {}):
            from .openness_final_pages import build_validation_envelope
            packet = build_validation_envelope(artifacts, assignment, packet)
        elif 'reading_final' in packet:
            packet['reading_final']['entries'] = copy.deepcopy(state['entries'])
    output = protocol._read_json(artifacts, records['review_attempt'][certificate['attempt_id']]['output'])
    path = guidance['original_path']
    if ('closing' in packet.get('reading_final', {}) and path.startswith('/findings/openness/')
            and not certificate['details'].get('composed_finding')):
        path = path[len('/findings/openness'):]
    value, found = _read_refused_part(output, path)
    extended = native_review.uses_gap_basis_contract(assignment)
    sources = native_review._list_gap_basis(packet)
    # Legacy diagnoses name the basis container; indexed diagnoses name one quotation.
    basis_container = 'reason' not in certificate['details'] and path.endswith('/basis')
    quotations = list(enumerate(value)) if found and basis_container and isinstance(value, list) else [(None, value)]
    for number, quotation in quotations:
        diagnosis = native_review.diagnose_gap_quotation(quotation, sources, extended=extended, assignment=assignment)
        if diagnosis is None:
            continue
        location = path + '/' + str(number) if number is not None else path
        guidance.update(rule='gap_basis', quotation_path=location, basis_path=path if number is not None else path.rsplit('/', 1)[0],
                        **diagnosis)
        guidance['message'] = native_review.GAP_BASIS_MESSAGE.format(path=location, **diagnosis)
        # Unknown descriptive keys can cause a refusal. Identity values, when supplied, must still bind one entry.
        identity = {key: quotation[key] for key in native_review.GAP_BASIS_KEYS
                    if isinstance(quotation, dict) and key in quotation and key != 'text'}
        passage = quotation.get('text') if isinstance(quotation, dict) else None
        candidates = [row for row in sources if 'unit' in identity and isinstance(passage, str)
            and all(key in row and type(value) is type(row[key]) and value == row[key]
                    for key, value in identity.items()) and isinstance(row.get('text'), str)
            and len(native_review._normalize_gap_quote(passage, assignment)) >= 20
            and native_review._gap_quote_occurs(passage, row['text'], assignment)]
        if len(candidates) == 1:
            entry = candidates[0]
            example = dict(unit=entry['unit'], text=passage.strip()[:400])
            if native_review.diagnose_gap_quotation(example, [entry], assignment=assignment) is not None:
                guidance['example_unavailable'] = 'No bounded supporting passage fits the quotation syntax.'
                break
            guidance.update(example=example, binding=dict(
                entry_identity={key: copy.deepcopy(entry[key]) for key in native_review.GAP_BASIS_KEYS
                                if key != 'text' and key in entry},
                entry_digest=digest(entry), quotation_digest=digest(quotation), example_digest=digest(example)))
        else:
            guidance['example_unavailable'] = 'The cited identity and passage do not bind one eligible retained entry.'
        break
    if 'quotation_path' not in guidance:
        guidance['example_unavailable'] = 'The refused path does not identify a failing quotation in the retained answer.'
    return guidance


def read_cap_notice_diagnostics(records, artifacts, certificate):
    """Authenticate recorded measurements or derive a complete legacy cap diagnostic."""
    from . import review_protocol as protocol, review_parts_v3 as parts
    details = certificate.get('details') or {}
    present = set(READ_CAP_NOTICE_FIELDS).intersection(details)
    legacy_cap = (certificate.get('check') == 'review.shape'
                  and certificate.get('code') == 'invalid_value_review'
                  and details.get('message') == parts.READ_ANSWER_LIMIT_MESSAGE)
    if not present and not legacy_cap:
        return None
    if present and (present != set(READ_CAP_NOTICE_FIELDS)
                    or details['measurement'] != READ_CAP_MEASUREMENT
                    or any(type(details[key]) is not int or details[key] < (
                        1 if key.endswith('allowance') else 0) for key in READ_CAP_NOTICE_FIELDS[:-1])):
        raise ResearchError('review_refusal_replacement_origin_invalid', 'The retained cap diagnostics are invalid.')
    attempt = records.get('review_attempt', {}).get(certificate.get('attempt_id'))
    assignment = records.get('review_assignment', {}).get(certificate.get('assignment_id'))
    if (attempt is None or assignment is None or attempt.get('assignment_id') != assignment['id']
            or not protocol.authenticate_attempt(records, artifacts, assignment, attempt)):
        raise ResearchError('review_refusal_replacement_origin_invalid', 'The cap output does not authenticate.')
    packet = protocol._read_json(artifacts, assignment['packet'])
    output = protocol._read_json(artifacts, attempt['output'])
    if (packet.get('review_parts', {}).get('protocol') != parts.PROTOCOL
            or packet['review_parts'].get('kind') != 'read' or not isinstance(output.get('cards'), list)):
        raise ResearchError('review_refusal_replacement_origin_invalid', 'The cap output has no frozen read task.')
    measured = parts.measure_read_cap_diagnostics(packet, output, records['review_route'][assignment['route_id']])
    if present and any(details[key] != measured[key] for key in READ_CAP_NOTICE_FIELDS):
        raise ResearchError('review_refusal_replacement_origin_invalid', 'The retained cap measurements differ.')
    return measured, 'refusal_certificate' if present else 'authenticated_output'


def validate_cap_notice_entry(records, artifacts, certificate, entry):
    measured = read_cap_notice_diagnostics(records, artifacts, certificate)
    if measured is None:
        if 'cap_diagnostics_source' in entry:
            raise ResearchError('review_refusal_replacement_origin_invalid', 'The cap source is unsupported.')
        return
    diagnostics, source = measured
    if (entry.get('cap_diagnostics_source') != source
            or any(entry.get('details', {}).get(key) != value for key, value in diagnostics.items())):
        raise ResearchError('review_refusal_replacement_origin_invalid', 'The notice lost its cap diagnostics.')


def _notice_protocol(protocol, notice_version):
    """Accept the former keyword while keeping one protocol for new notices."""
    if notice_version is not None:
        if protocol != CURRENT_PROTOCOL and protocol != notice_version:
            raise ResearchError('invalid_review_context', 'The refusal notice versions disagree.')
        return notice_version
    return protocol


def build_refusal_notice(records, artifacts, attempt_ids, *, form='whole', diagnoses=None,
                         measure=_measure_serialized_value, enforce_bounded_limit=False, position_binding=None,
                         protocol=CURRENT_PROTOCOL, notice_version=None):
    """Build from admitted certificates; only planned callers enable the aggregate limit."""
    protocol = _notice_protocol(protocol, notice_version)
    if protocol not in SUPPORTED_PROTOCOLS:
        raise ResearchError('invalid_review_context', 'The refusal notice version is unsupported.')
    attempt_ids = tuple(attempt_ids)
    if (form not in ('whole', 'bounded')
            or not 1 <= len(attempt_ids) <= REFUSED_ATTEMPT_LIMIT
            or len(set(attempt_ids)) != len(attempt_ids)):
        raise ValueError(INVALID_NOTICE_ARGUMENTS_MSG)
    if diagnoses is None:
        from .review_refusal import classify_observed_output, reproduce_refusal
        diagnoses = {key: (reproduce_refusal(records, artifacts, records['review_output_refusal'][key])
                           if protocol == PROTOCOL_V2 else classify_observed_output(records, artifacts, key))
                     for key in attempt_ids}
    certificates = sorted((records['review_output_refusal'][key] for key in attempt_ids),
                          key=lambda row: row['recorded_revision'])
    entries = []
    for certificate in certificates:
        diagnosis = copy.deepcopy(diagnoses[certificate['attempt_id']])
        cap = read_cap_notice_diagnostics(records, artifacts, certificate) if protocol == PROTOCOL_V2 else None
        if cap is not None and diagnosis is not None:
            diagnosis.setdefault('details', {}).update(cap[0])
        entries.append(_build_refused_entry(certificate, diagnosis, measure, protocol=protocol,
                                           cap_source=cap[1] if cap is not None and diagnosis is not None else None))
    notice = {'protocol': protocol, 'form': form, 'refused': entries}
    if position_binding is not None:
        notice['position_binding'] = position_binding
    latest = certificates[-1]
    if (protocol == PROTOCOL_V2 and latest.get('check') == 'openness.finding'
            and latest.get('details', {}).get('rule') == 'gap_basis'):
        notice['guidance'] = build_gap_guidance(records, artifacts, latest)
    artifact = records['review_attempt'][latest['attempt_id']]['output']
    text = artifacts.read(artifact).decode('utf-8')
    output = json.loads(text)
    if enforce_bounded_limit:
        from .openness_final_pages import describe_composed_refusal
        entry = notice['refused'][-1]
        context = describe_composed_refusal(records, artifacts, records['review_attempt'][latest['attempt_id']],
                                           entry.get('check'), entry.get('path', ''))
        if context is None:
            from .review_parts_v3 import describe_composed_refusal as describe_parts_refusal
            context = describe_parts_refusal(records, artifacts, records['review_attempt'][latest['attempt_id']],
                                             entry.get('check'), entry.get('path', ''))
        if context is None:
            from .review_session_dispatch import describe_composed_refusal as describe_session_refusal
            context = describe_session_refusal(records, artifacts, records['review_attempt'][latest['attempt_id']],
                                               entry.get('check'), entry.get('path', ''))
        if context is not None:
            notice['composed_finding'] = dict(context, closing_answer=_retain_value(
                context['closing_answer'], COMPOSED_CLOSING_ANSWER_CHARACTERS, measure))
    if form == 'whole':
        notice['output'] = output
    else:
        path = notice['refused'][-1]['path']
        value, found = _read_refused_part(output, path)
        part = {'path': path, 'value': None, 'complete': found}
        allowance = REFUSED_PART_CHARACTERS - measure(part)
        part['value'] = _retain_value(value, allowance, measure)
        part['complete'] = found and measure(value) <= allowance
        notice.update(output_ref={'artifact': copy.deepcopy(artifact), 'characters': len(text)}, refused_part=part)
        if enforce_bounded_limit:
            if 'composed_finding' in notice:
                allowance = min(allowance, BOUNDED_NOTICE_CHARACTERS - measure(notice) + measure(part['value']))
                part['value'] = _retain_value(value, max(0, allowance), measure)
                part['complete'] = found and measure(value) <= allowance
            characters = measure(notice)
            if characters > BOUNDED_NOTICE_CHARACTERS:
                raise ResearchError('review_refusal_notice_metadata_too_large', BOUNDED_NOTICE_METADATA_TOO_LARGE_MSG,
                                    dict(characters=characters, limit_characters=BOUNDED_NOTICE_CHARACTERS))
    return notice


def attach_refusal_notice(packet, notice):
    """Attach the frozen notice and refresh only the delivered packet's digest."""
    supplied = dict(packet, output_refusal=copy.deepcopy(notice))
    if 'digest' in supplied:
        supplied['digest'] = digest({key: value for key, value in supplied.items() if key != 'digest'})
    return supplied


def select_refusal_notice(records, artifacts, attempt_ids, *, route, role, prompt, packet,
                          task_characters=0, task_limit_characters=None, diagnoses=None, forms=('whole', 'bounded'),
                          prepare_turn=None, capacity_plan=None, turn_kind=None, position_binding=None,
                         protocol=CURRENT_PROTOCOL, notice_version=None):
    """Try whole then bounded as fresh requests, reporting the notice charged to each task.

    The caller supplies versioned prompt text, a recorded prompt, or a function from form to either.
    task_characters is the non-notice task size, or a function from form to that size, so a bounded
    paragraph is measured in both the request and any task that counts the frame. The chosen prompt
    is returned for recording. A None notice means both forms exceeded
    the preflight or task allowance; the trials retain the measurements for refusal-planner. A frozen
    selected notice is read from the frozen packet, without repeating this choice or any check.
    Metadata construction failures propagate separately: a lower task level cannot shorten an identity.
    """
    protocol = _notice_protocol(protocol, notice_version)
    attempt_ids = tuple(attempt_ids)
    if diagnoses is None:
        from .review_refusal import classify_observed_output, reproduce_refusal
        diagnoses = {key: (reproduce_refusal(records, artifacts, records['review_output_refusal'][key])
                           if protocol == PROTOCOL_V2 else classify_observed_output(records, artifacts, key))
                     for key in attempt_ids}
    trials = []
    measure = ((lambda value: capacity.measure_capacity_value(route, value))
               if capacity_plan is not None else _measure_serialized_value)
    for form in forms:
        notice = build_refusal_notice(records, artifacts, attempt_ids, form=form, diagnoses=diagnoses, measure=measure,
                                      enforce_bounded_limit=capacity_plan is not None, position_binding=position_binding, protocol=protocol)
        trial = {'form': form, 'fits': False}
        trials.append(trial)
        if prepare_turn is None:
            turn_packet = packet
            rendered_prompt = prompt(form) if callable(prompt) else prompt
        else:
            try:
                turn_packet, rendered_prompt = prepare_turn(notice)
            except ResearchError as error:
                if error.code != 'review_input_too_large':
                    raise
                trial['error'] = error.as_dict()
                continue
        prompt_text = rendered_prompt['text'] if isinstance(rendered_prompt, dict) else rendered_prompt
        base_task_characters = task_characters(form) if callable(task_characters) else task_characters
        characters = len(_serialize_value(notice))
        task = {'notice_characters': characters, 'characters': (base_task_characters or 0) + characters,
                'limit_characters': task_limit_characters}
        supplied = attach_refusal_notice(turn_packet, notice)
        trial['task'] = task
        try:
            request = review_transport.request_body(route, prompt_text, supplied, order=())
            trial['request_measure'] = capacity.measure_request(route, request, records=records, artifacts=artifacts)
            if task_characters is None:
                task = capacity.describe_task(role, supplied, route=route, request=request)
                task.update(notice_characters=characters, limit_characters=task_limit_characters)
                trial['task'] = task
            if not trial['request_measure']['fits']:
                continue
            report = review_preflight.build_report(records, artifacts, route, role, rendered_prompt, supplied, request)
            if capacity_plan is not None:
                report.update(capacity.describe_plan_preflight(records, route, request, capacity_plan, turn_kind))
            trial['preflight'] = report
            review_preflight.check_request(report, request, packet=supplied, artifacts=artifacts)
            sent = review_excerpts.read_sent_packet(request)
            if sent is None or sent.get('output_refusal') != notice:
                raise ResearchError('review_input_too_large', NOTICE_DELIVERY_MSG,
                                    {'phase': 'refusal_notice', 'form': form, 'preflight': report})
        except ResearchError as error:
            if error.code != 'review_input_too_large' and not (
                    capacity_plan is not None and error.code == 'review_route_capacity_plan_violated'):
                raise
            trial['error'] = error.as_dict()
            continue
        if task_limit_characters is None or task['characters'] <= task_limit_characters:
            trial['fits'] = True
            return {'notice': notice, 'prompt': copy.deepcopy(rendered_prompt), 'request': request, 'trials': trials}
    return {'notice': None, 'prompt': None, 'request': None, 'trials': trials}
