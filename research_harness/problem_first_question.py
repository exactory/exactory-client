"""Pure first-question validation, authenticated scope and selection decisions.

The observed answers are immutable. Derived objections and decisions are views
of those answers, never edits to a reviewer's payload. Packet authentication is
owned by review_protocol.read_slate_scientific_packet.
"""

import copy
import re
from types import MappingProxyType

from .errors import ResearchError
from .evidence import digest
from .operations import normalized_text
from . import strategy

FIRST_QUESTION_PROTOCOL = 'exactory-problem-first-question-v1'
FIRST_QUESTION_CASES_VERSION = 1
FIRST_QUESTION_CONTRACT_KEY = 'first_question_contract'
FIRST_QUESTION_SCOPE_KEY = 'first_question_scope'
PROBLEM_PROTOCOL_V6 = 'exactory-problem-review-v6'
PROBLEM_RESULT_PROTOCOL_V6 = 'exactory-problem-review-v6'
PROBLEM_ADJUDICATOR_PROTOCOL_V3 = 'exactory-problem-review-v3'
FINDING_VERSION_V3 = 3
COMPARISON_RELATION_KINDS = ('same_question', 'instance', 'series_value', 'series_universal', 'form', 'other')
COMPARISON_RELATION_FIELDS = ('kind', 'property', 'count', 'hypotheses', 'source_domain', 'candidate_domain',
                              'parameter_scope', 'explanation')
RESPONSE_MESSAGE = (
    'The first-question response does not satisfy its recorded contract. Correct the named member and retain '
    'the complete candidate, evidence and carried-ground coverage.')
STALE_ADJUDICATION_MESSAGE = (
    'This adjudication is historical because its complete scope no longer matches. It neither clears nor upholds '
    'a current objection. Evaluate any surviving objection under the current review pair.')
STATE_CODES = MappingProxyType(dict(unreviewed='problem_slate_first_question_unreviewed',
    held='problem_candidate_question_held', contested='problem_candidate_question_contested'))
DIAGNOSTIC_MESSAGES = MappingProxyType({
    STATE_CODES['unreviewed']: 'Selection requires one valid current first-question review in each effective bar slot, '
                             'bound to the same scientific round.',
    STATE_CODES['held']: "The field already has this candidate's question under a supported refusal. A tie or potential "
                        'grade cannot waive that refusal.',
    STATE_CODES['contested']: 'Selection is waiting for resolution of a current first-question contest. Resolve the '
                             'complete scoped objection before selecting this candidate.'})
ENTRY_FIELDS = ('nearest', 'held', 'grounds', 'carried_findings', 'decided_case', 'reason')
RELATION_MATCH_KINDS = ('same_question', 'instance')


def contract():
    return dict(protocol=FIRST_QUESTION_PROTOCOL, cases_version=FIRST_QUESTION_CASES_VERSION)


def is_first_question_contract(value):
    return (isinstance(value, dict) and set(value) == {'protocol', 'cases_version'}
            and value['protocol'] == FIRST_QUESTION_PROTOCOL and type(value['cases_version']) is int
            and value['cases_version'] == FIRST_QUESTION_CASES_VERSION)


def uses_first_question(packet):
    return FIRST_QUESTION_CONTRACT_KEY in packet


def _fail(path, rule, *, code='invalid_value_review', **details):
    raise ResearchError(code, RESPONSE_MESSAGE if code == 'invalid_value_review' else
                        'Supply the required first-question member with authenticated evidence.',
                        dict(details, rule=rule, path=path))


def _fields(value, names, path, *, code='invalid_value_review'):
    if not isinstance(value, dict) or set(value) != set(names):
        _fail(path, 'closed_shape', code=code,
              missing=[name for name in names if not isinstance(value, dict) or name not in value],
              unexpected=sorted(set(value) - set(names)) if isinstance(value, dict) else [])


def _text(value, path, *, code='invalid_value_review'):
    if not isinstance(value, str) or not value.strip():
        _fail(path, 'nonempty_text', code=code)


def _items(value, path, *, nonempty=False, code='invalid_value_review'):
    if not isinstance(value, list) or (nonempty and not value):
        _fail(path, 'nonempty_array' if nonempty else 'array', code=code)
    return value


def _pointer(value):
    return str(value).replace('~', '~0').replace('/', '~1')


def validate_comparison_relation(relation, *, path):
    _fields(relation, COMPARISON_RELATION_FIELDS, path)
    if relation['kind'] not in COMPARISON_RELATION_KINDS:
        _fail(path + '/kind', 'comparison_relation_kind')
    for name in COMPARISON_RELATION_FIELDS[1:]:
        _text(relation[name], path + '/' + name)


def _require_full_reading(records, artifacts, evidence, path):
    from .reading import current_readings
    strategy.evidence(records, artifacts, evidence)
    full = False
    for reference in evidence:
        if reference.get('kind') == 'source':
            # strategy.evidence authenticated the full reading and its locator.
            full = True
        elif reference.get('kind') == 'record' and reference.get('record_kind') == 'reading':
            if 'origin' in reference:
                from .problem_forming_import import open_imported_record
                with open_imported_record(records, artifacts, reference) as (foreign, arena, reading):
                    accepted, _ = current_readings(foreign, arena, reading['version_id'])
            else:
                reading = records['reading'][reference['id']]
                accepted, _ = current_readings(records, artifacts, reading['version_id'])
            full |= reading['depth'] == 'fulltext' and any(row['id'] == reading['id'] for row in accepted)
    if not full:
        raise ResearchError('reading_required', 'Cite an authenticated complete full reading for this comparison or open item.',
                            dict(path=path))


def validate_candidate_first_question_fields(records, artifacts, candidate):
    for name in ('nearest', 'open_item'):
        if name not in candidate:
            _fail('/' + name, 'required_candidate_member', code='invalid_input')
    for index, near in enumerate(_items(candidate['nearest'], '/nearest', nonempty=True, code='invalid_input')):
        path = '/nearest/' + str(index)
        _fields(near, ('statement', 'evidence', 'difference'), path, code='invalid_input')
        for name in ('statement', 'difference'):
            _text(near[name], path + '/' + name, code='invalid_input')
        _require_full_reading(records, artifacts, near['evidence'], path + '/evidence')
    item = candidate['open_item']
    if item is not None:
        _fields(item, ('item', 'evidence', 'tie'), '/open_item', code='invalid_input')
        _text(item['item'], '/open_item/item', code='invalid_input')
        _require_full_reading(records, artifacts, item['evidence'], '/open_item/evidence')
        tie = item['tie']
        _fields(tie, ('relation', 'standing', 'evidence'), '/open_item/tie', code='invalid_input')
        _text(tie['relation'], '/open_item/tie/relation', code='invalid_input')
        if tie['standing'] not in ('established', 'expected'):
            _fail('/open_item/tie/standing', 'tie_standing', code='invalid_input')
        strategy.evidence(records, artifacts, tie['evidence'])


def _walk(value):
    yield value
    if isinstance(value, dict):
        for child in value.values():
            yield from _walk(child)
    elif isinstance(value, list):
        for child in value:
            yield from _walk(child)


def validate_source_excerpt(records, artifacts, packet, excerpt, *, path):
    """Authenticate source identity, delivered locator and normalized quotation.

    Return the exact matched source span without rewriting the submitted text.
    The caller supplies authenticated delivery, including inherited packets.
    """
    from .review_refusal import validate_source_link_rows
    from .source_links import read_locator
    from .review_text_matching import find_text_match, describe_text_mismatch
    _fields(excerpt, ('source', 'unit', 'text'), path)
    _text(excerpt['text'], path + '/text')
    source = excerpt['source']
    if not isinstance(source, dict) or source.get('kind') != 'source':
        _fail(path + '/source', 'source_link_required')
    packets = packet.get('_first_question_delivery', [packet])
    validate_source_link_rows(records, [(path + '/source', [source])], packets)
    link = source['link']
    # validate_source_link_rows checks full-text delivery and the exact locator.
    content = read_locator(artifacts, link['artifact'], link['locator'])
    if not isinstance(content, str):
        _fail(path + '/source/link/locator', 'text_locator_required')
    unit = excerpt['unit']
    delivered_units = packet.get('_first_question_units', [])
    if unit is not None:
        _text(unit, path + '/unit')
        declared = [row for row in delivered_units if row.get('handle') == unit]
        delivered = [row for row in _walk(packets) if isinstance(row, dict)
                     and row.get('unit', row.get('handle')) == unit]
        if not any(_unit_has_source(row, link) for row in declared + delivered):
            _fail(path + '/unit', 'delivered_source_unit', source=source)
    elif any(_unit_has_source(row, link) for row in delivered_units):
        _fail(path + '/unit', 'source_unit_required', source=source)
    match = find_text_match(content, excerpt['text'], start=link['locator'].get('start', 0))
    if match is None:
        _fail(path + '/text', 'source_excerpt_mismatch', source=source,
              candidate_id=packet.get('_first_question_candidate', packet.get('subject', {}).get('statement_id')),
              **describe_text_mismatch(content, excerpt['text'], start=link['locator'].get('start', 0)))
    return match


def _unit_has_source(row, link):
    identity = row.get('identity', {})
    identity = identity if isinstance(identity, dict) else {}
    if identity.get('version_id', link['version_id']) != link['version_id']:
        return False
    reference = row.get('reference', row.get('citation', {}))
    reference = reference if isinstance(reference, dict) else {}
    if reference.get('kind') == 'source':
        reference = reference['link']
    if reference and 'version_id' in reference:
        return (reference['version_id'] == link['version_id'] and reference.get('source_id') == link['source_id']
                and reference.get('artifact') == link['artifact'])
    return link['artifact'] in (row.get('artifact'), row.get('excerpt'))


def delivered_source_units(records, artifacts, assignment, packet):
    """Select handles from the existing authenticated session/parts delivery."""
    from . import review_session_v4 as session, review_parts
    if assignment.get('session_chain'):
        _, inventory, _ = session.read_bound_session(artifacts, assignment)
        return [dict(handle=row['handle'], artifact=row['artifact'], identity=row.get('identity', {}))
                for row in inventory['units'] if row['kind'] in ('fulltext', 'abstract')]
    if review_parts.KEY in assignment:
        header = packet.get(review_parts.KEY, {})
        if header.get('protocol') == 'exactory-review-parts-v3':
            from .review_parts_v3 import _read_series_inventory
            inventory = _read_series_inventory(artifacts, header['inventory'], header['inventory_digest'])
            return [dict(handle=row['handle'], artifact=part['artifact'], identity=row.get('source', {}).get('identity', {}))
                    for row in inventory['units'] for part in row['components'] if part.get('artifact')]
    return []


def derive_bar_blindness(records, artifacts, bars):
    """Prove absence of recorded exposure from the full authenticated context.

    A refresh or context repair does not erase an exposure. Missing context is
    unestablished, rather than an inference from role labels or revision order.
    """
    from . import review_protocol as protocol
    from .review_context_repair import _exposure_lineage
    from .evaluation import Evaluation
    arena = Evaluation.of(records, artifacts)
    result = {}
    for supplied in bars:
        review = records['value_review'][supplied['id']]
        evidence, exposed, missing = [], [], []
        assignment = records['review_assignment'][review['assignment_id']]
        try:
            turns = _exposure_lineage(records, assignment, allow_empty_history=True)
        except ResearchError as error:
            turns = [assignment]
            missing.append(dict(code=error.code, details=error.details))
        for turn in turns:
            evidence.append(dict(kind='record', record_kind='review_assignment', id=turn['id'], digest=digest(turn)))
            packet = arena.read_json(turn['packet'], strict=True)
            evidence.append(turn['packet'])
            accepted, _ = protocol.read_assignment_output(records, arena, turn['id'])
            turn_attempts = sorted(
                (row for row in records.get('review_attempt', {}).values() if row.get('assignment_id') == turn['id']),
                key=lambda row: (row.get('recorded_revision', 0), row.get('id', '')))
            checked = [row for row in turn_attempts if row.get('status') == 'completed']
            if accepted is not None and all(row.get('id') != accepted.get('id') for row in checked):
                checked.append(accepted)
            if (turn['id'] == assignment['id'] and accepted is None) or not checked:
                missing.append(dict(assignment_id=turn['id'], reason='unverified_recorded_context'))
            for attempt in checked:
                if not protocol.authenticate_provenance(records, arena, turn, attempt):
                    missing.append(dict(assignment_id=turn['id'], attempt_id=attempt.get('id'),
                                        reason='unverified_recorded_context'))
                else:
                    evidence.extend(attempt[key] for key in ('request', 'response', 'output') if attempt.get(key))
                    # Inspect every actual sent request, including refused prior turns.
                    request = arena.read_json(attempt['request'], strict=True)
                    if _has_candidate_exposure(request, records):
                        exposed.append(turn['id'])
            checked_ids = {row.get('id') for row in checked}
            for attempt in turn_attempts:
                if attempt.get('id') in checked_ids or not attempt.get('request'):
                    continue
                request = arena.read_json(attempt['request'], strict=True)
                evidence.append(attempt['request'])
                if _has_candidate_exposure(request, records):
                    exposed.append(turn['id'])
            if turn['role'] != 'bar' or _has_candidate_exposure(packet, records):
                exposed.append(turn['id'])
            for event in records.get('review_context_event', {}).values():
                if event['assignment_id'] == turn['id']:
                    evidence.append(dict(kind='record', record_kind='review_context_event', id=event['id'], digest=digest(event)))
                    if event['kind'] == 'contamination':
                        exposed.append(event['id'])
        status = 'ineligible' if exposed else 'unestablished' if missing else 'eligible'
        result[review['id']] = dict(review_id=review['id'], review_digest=digest(review), status=status,
            reason=('Recorded context contains candidate or author exposure.' if exposed else
                    'Complete absence of candidate exposure is not established by the retained authenticated context.' if missing else
                    'Every retained request and inherited scientific context is authenticated and candidate-free.'),
            evidence=copy.deepcopy(list({digest(row): row for row in evidence}.values())))
    return result


def _has_candidate_exposure(value, records):
    # Source text may itself state the candidate question. That is field
    # evidence, rather than delivery of the author's candidate or framing.
    # Actual request histories retain their JSON packet/answer envelopes.
    from .review_transport import PACKET_LABEL
    import json
    for row in _walk(value):
        if isinstance(row, dict):
            if (row.get('role') in ('slate', 'result') or row.get('stage') in ('slate', 'result')
                    or row.get('candidate_set_digest') or row.get('candidates')
                    or row.get('problem_evidence', {}).get('claim')
                    or row.get('record_kind') in ('problem_candidate', 'problem_statement', 'problem_value')):
                return True
        elif isinstance(row, str) and (row.startswith(PACKET_LABEL) or row.startswith('{')):
            encoded = row[len(PACKET_LABEL):] if row.startswith(PACKET_LABEL) else row
            try:
                parsed = json.loads(encoded)
            except (ValueError, TypeError):
                continue
            if isinstance(parsed, dict) and _has_candidate_exposure(parsed, records):
                return True
    return False


def _validate_bar_passage(records, packet, passage, path):
    from .review_text_matching import find_text_match, describe_text_mismatch
    from .research_decisions import _response
    _fields(passage, ('review_id', 'review_digest', 'text', 'item_status'), path)
    _text(passage['text'], path + '/text')
    if passage['item_status'] not in ('field_question', 'gap_or_suggestion', 'unclear'):
        _fail(path + '/item_status', 'bar_item_status')
    _text(passage['review_id'], path + '/review_id')
    _text(passage['review_digest'], path + '/review_digest')
    identifier = passage['review_id']
    review = records.get('value_review', {}).get(identifier)
    if (identifier not in packet.get('bar_ids', []) or review is None
            or passage['review_digest'] != digest(review)):
        _fail(path, 'exact_bar_identity', review_id=identifier)
    # Match a text leaf of the exact observed answer, never serialized keys.
    texts = [row for row in _walk(_response(review['payload'])) if isinstance(row, str)]
    if not any(find_text_match(row, passage['text']) is not None for row in texts):
        mismatch = max((describe_text_mismatch(row, passage['text']) for row in texts),
                       key=lambda row: row['matching_prefix_characters'], default={})
        _fail(path + '/text', 'bar_excerpt_mismatch', review_id=identifier,
              candidate_id=packet.get('_first_question_candidate', packet.get('subject', {}).get('statement_id')), **mismatch)


def _typed_objections(packet, candidate_id):
    return [row for row in packet.get('material_objections', []) if row.get('first_question')
            and (not row.get('candidate_ids') or candidate_id in row['candidate_ids'] or 'origin' in row)]


def validate_first_question_entry(records, artifacts, packet, value, candidate_id, *, ordinary=()):
    """The same candidate validator serves whole answers and candidate pages."""
    path = '/value/first_question/' + _pointer(candidate_id)
    _fields(value, ENTRY_FIELDS, path)
    packet = dict(packet, _first_question_candidate=candidate_id)
    _text(value['reason'], path + '/reason')
    if type(value['decided_case']) is not int or not 1 <= value['decided_case'] <= 19:
        _fail(path + '/decided_case', 'decided_case_1_to_19')
    if type(value['held']) is not bool:
        _fail(path + '/held', 'boolean')
    comparisons = {}
    for index, near in enumerate(_items(value['nearest'], path + '/nearest', nonempty=True)):
        address = path + '/nearest/' + str(index)
        _fields(near, ('id', 'statement', 'excerpt', 'bar', 'relation'), address)
        for name in ('id', 'statement'):
            _text(near[name], address + '/' + name)
        if near['id'] in comparisons:
            _fail(address + '/id', 'unique_comparison_id')
        comparisons[near['id']] = near
        validate_comparison_relation(near['relation'], path=address + '/relation')
        if near['excerpt'] is not None:
            validate_source_excerpt(records, artifacts, packet, near['excerpt'], path=address + '/excerpt')
        if near['bar'] is not None:
            _validate_bar_passage(records, packet, near['bar'], address + '/bar')
    grounds = _items(value['grounds'], path + '/grounds')
    if value['held'] != bool(grounds):
        _fail(path + '/grounds', 'held_requires_supported_grounds')
    seen = set()
    for index, ground in enumerate(grounds):
        address = path + '/grounds/' + str(index)
        _fields(ground, ('id', 'way', 'nearest_ids', 'routine_basis', 'step', 'reason'), address)
        for name in ('id', 'reason'):
            _text(ground[name], address + '/' + name)
        if ground['id'] in seen:
            _fail(address + '/id', 'unique_ground_id')
        seen.add(ground['id'])
        nearest = _items(ground['nearest_ids'], address + '/nearest_ids', nonempty=True)
        if (any(not isinstance(key, str) or key not in comparisons for key in nearest)
                or len(set(nearest)) != len(nearest)):
            _fail(address + '/nearest_ids', 'ground_comparison_coverage')
        cited = [comparisons[key] for key in nearest]
        if ground['way'] in ('stated', 'pursued'):
            if (ground['routine_basis'] is not None or ground['step'] is not None
                    or not any(near['excerpt'] is not None for near in cited)):
                _fail(address, 'documentary_ground_requires_source')
        elif ground['way'] == 'routine':
            if ground['routine_basis'] == 'named_statement':
                _fields(ground['step'], ('starting_statement', 'operation', 'no_new_idea'), address + '/step')
                for key in ('starting_statement', 'operation', 'no_new_idea'):
                    _text(ground['step'][key], address + '/step/' + key)
            elif ground['routine_basis'] == 'both_blind_bars':
                passages = [near['bar'] for near in cited if near['bar'] is not None]
                if (ground['step'] is not None or len(passages) != 2
                        or {row['review_id'] for row in passages} != set(packet['bar_ids'])
                        or any(row['item_status'] != 'field_question' for row in passages)
                        or any(near['relation']['kind'] not in RELATION_MATCH_KINDS for near in cited)
                        or any(packet.get('bar_blindness', {}).get(row['review_id'], {}).get('status') != 'eligible'
                               for row in passages)):
                    _fail(address, 'both_blind_bars_evidence')
            else:
                _fail(address + '/routine_basis', 'routine_basis')
        else:
            _fail(address + '/way', 'ground_way')
    expected = {(row['id'], row['material_version']): row for row in _typed_objections(packet, candidate_id)}
    actual = set()
    ordinary = {row['id']: row for row in ordinary}
    for index, finding in enumerate(_items(value['carried_findings'], path + '/carried_findings')):
        address = path + '/carried_findings/' + str(index)
        _fields(finding, ('objection_id', 'material_version', 'ground_findings'), address)
        _text(finding['objection_id'], address + '/objection_id')
        _text(finding['material_version'], address + '/material_version')
        key = (finding['objection_id'], finding['material_version'])
        if key not in expected or key in actual:
            _fail(address, 'exact_carried_objection_version')
        actual.add(key)
        required = {row['id'] for row in expected[key]['first_question']['grounds']}
        covered, statuses = set(), []
        for offset, row in enumerate(_items(finding['ground_findings'], address + '/ground_findings', nonempty=True)):
            where = address + '/ground_findings/' + str(offset)
            _fields(row, ('ground_id', 'status', 'reason', 'evidence'), where)
            _text(row['ground_id'], where + '/ground_id')
            if row['ground_id'] not in required or row['ground_id'] in covered:
                _fail(where + '/ground_id', 'exact_carried_ground_coverage')
            covered.add(row['ground_id'])
            if row['status'] not in ('resolved', 'continuing', 'contested'):
                _fail(where + '/status', 'carried_ground_status')
            statuses.append(row['status'])
            _text(row['reason'], where + '/reason')
            from .review_refusal import validate_evidence_contract
            validate_evidence_contract(records, artifacts, row['evidence'], packets=packet.get('_first_question_delivery', [packet]),
                                       review_binding=True)
        if covered != required:
            _fail(address + '/ground_findings', 'complete_carried_ground_coverage')
        aggregate = 'resolved' if all(status == 'resolved' for status in statuses) else (
                    'continuing' if 'continuing' in statuses else 'contested')
        if ordinary and ordinary.get(key[0], {}).get('status') != aggregate:
            _fail(address, 'ordinary_detailed_findings_agree')
    if actual != set(expected):
        _fail(path + '/carried_findings', 'complete_carried_objection_coverage')


def validate_first_question_answer(records, artifacts, packet, answer, assignment):
    if not is_first_question_contract(packet.get(FIRST_QUESTION_CONTRACT_KEY)):
        _fail('/first_question_contract', 'scientific_contract')
    parameters = assignment.get('prompt', {}).get('parameters', {})
    if not is_first_question_contract(parameters.get(FIRST_QUESTION_CONTRACT_KEY)):
        _fail('/first_question_contract', 'prompt_packet_contract_match')
    if not isinstance(answer.get('value'), dict):
        _fail('/value', 'value_object')
    entries = answer['value'].get('first_question')
    candidates = {row['id'] for row in packet['candidates']}
    if not isinstance(entries, dict) or set(entries) != candidates:
        _fail('/value/first_question', 'exact_candidate_coverage')
    for candidate_id, value in entries.items():
        validate_first_question_entry(records, artifacts, packet, value, candidate_id,
                                      ordinary=answer['value']['objection_findings'])
    for index, objection in enumerate(answer['objections']):
        if objection['id'].startswith('first_question:'):
            _fail('/objections/' + str(index) + '/id', 'reserved_first_question_namespace')


def first_question_evidence_arrays(answer):
    arrays = []
    for candidate_id, value in answer.get('value', {}).get('first_question', {}).items():
        path = '/value/first_question/' + _pointer(candidate_id)
        for index, near in enumerate(value['nearest']):
            if near['excerpt'] is not None:
                arrays.append((path + '/nearest/' + str(index) + '/excerpt/source', [near['excerpt']['source']]))
        for index, finding in enumerate(value['carried_findings']):
            for offset, ground in enumerate(finding['ground_findings']):
                arrays.append((path + '/carried_findings/' + str(index) + '/ground_findings/' + str(offset) + '/evidence', ground['evidence']))
    return arrays


def derive_first_question_objections(review, packet):
    """Derive material views after the observation and contract were verified."""
    from .research_decisions import state_objection
    results = []
    for candidate_id, value in review['payload']['value'].get('first_question', {}).items():
        if not value['held']:
            continue
        evidence = [near['excerpt']['source'] for near in value['nearest'] if near['excerpt'] is not None]
        evidence.extend(dict(kind='record', record_kind='value_review', id=near['bar']['review_id'],
                             digest=near['bar']['review_digest']) for near in value['nearest'] if near['bar'] is not None)
        typed = dict(protocol=FIRST_QUESTION_PROTOCOL, candidate_id=candidate_id, entry=copy.deepcopy(value),
                     grounds=copy.deepcopy(value['grounds']), scope=copy.deepcopy(packet[FIRST_QUESTION_SCOPE_KEY]),
                     source_review=dict(id=review['id'], digest=review['output_digest'], assignment_id=review['assignment_id']))
        objection = dict(id='first_question:' + review['id'] + ':' + candidate_id,
            claim="The field already has this candidate's question.", reason=value['reason'], evidence=copy.deepcopy(evidence),
            resolution_condition='Resolve every supporting ground for this exact objection version.',
            candidate_ids=[candidate_id], first_question=typed)
        results.append(state_objection(review, objection))
    return results


def collect_first_question_objections(records, artifacts, review):
    from . import review_protocol as protocol
    from .research_decisions import _response
    from .review_composite import read_final_output
    from .evaluation import Evaluation
    evaluation = Evaluation.of(records, artifacts)

    def collect():
        historical = {kind: {key: row for key, row in rows.items()
                            if row.get('recorded_revision', 0) <= review['recorded_revision']}
                      for kind, rows in records.items()}
        arena = Evaluation.of(historical, evaluation)
        assignment = historical['review_assignment'][review['assignment_id']]
        packet = protocol.read_slate_scientific_packet(historical, arena, assignment)
        if not uses_first_question(packet):
            if 'first_question_objections' in review:
                raise ResearchError('research_review_binding_stale', 'A historical review has unsupported first-question metadata.',
                                    dict(review_id=review['id']))
            return []
        attempt, _ = protocol.read_assignment_output(historical, arena, assignment['id'])
        output, composite = read_final_output(historical, arena, assignment)
        identity = None if composite is None else dict(id=composite['id'], digest=digest(composite))
        if (attempt is None or not protocol.authenticate_provenance(historical, arena, assignment, attempt)
                or output != _response(review['payload']) or digest(output) != review['output_digest']
                or review.get('composite') != identity or packet.get('subject') != review.get('subject')):
            raise ResearchError('research_review_binding_stale', 'The retained first-question observation does not verify.',
                                dict(review_id=review['id']))
        if (normalized_text(review['reviewer_id']) != normalized_text(assignment['reviewer_id'])
                or review['packet_digest'] != assignment['packet_digest'] or review['prompt_hash'] != assignment['prompt_hash']):
            raise ResearchError('research_review_binding_stale', 'The retained first-question identity differs.', dict(review_id=review['id']))
        for candidate in packet['candidates']:
            if candidate['digest'] != digest(historical.get('problem_candidate', {}).get(candidate['id'])):
                raise ResearchError('research_review_binding_stale', 'The retained candidate binding differs.', dict(candidate_id=candidate['id']))
        from .research_decisions import validate_review_contract
        validate_review_contract(historical, arena, assignment, output, attempt=attempt, composed=composite is not None)
        rows = derive_first_question_objections(review, packet)
        if 'first_question_objections' in review and rows != review['first_question_objections']:
            raise ResearchError('research_review_binding_stale', 'Derived first-question material differs from its observation.',
                                dict(review_id=review['id']))
        return rows
    try:
        return copy.deepcopy(evaluation.once(('first_question_objections', digest(review)), collect))
    except (KeyError, TypeError, ValueError, AttributeError) as error:
        raise ResearchError('research_review_binding_stale', 'The retained first-question binding is incomplete.',
                            dict(review_id=review.get('id'))) from error


def prior_first_question_objections(records, artifacts, candidate_id=None, *, exclude_round=None):
    from .problem_candidates import _collect_candidate_lineage
    rows = [row for row in prior_scientific_objections(records, artifacts, exclude_round=exclude_round)
            if row.get('first_question')]
    if candidate_id is not None:
        rows = [row for row in rows if not row['candidate_ids'] or candidate_id in
                _collect_candidate_lineage(records, row['candidate_ids']) or 'origin' in row]
    return rows


def prior_scientific_objections(records, artifacts, *, exclude_round):
    """Use the existing identity/version fold, retaining every refinement's history.

    Outputs of the frozen pair are excluded from its own input. Supersession
    alone cannot clear a refusal; the current pair must resolve every ground.
    """
    from .problem_candidates import collect_bound_slate_reviews
    from .research_decisions import _fold_objection_versions
    from .review_protocol import read_slate_scientific_packet, collect_historical_bar_objections
    from .evaluation import Evaluation
    arena = Evaluation.of(records, artifacts)

    def collect():
        reviews = []
        for review in collect_bound_slate_reviews(records, arena):
            packet = read_slate_scientific_packet(records, arena, records['review_assignment'][review['assignment_id']])
            if packet.get(FIRST_QUESTION_SCOPE_KEY, {}).get('round_id') == exclude_round:
                continue
            typed = collect_first_question_objections(records, arena, review)
            reviews.append(dict(review, first_question_objections=typed) if typed else review)
        seeds = list(collect_historical_bar_objections(records, arena))
        if records.get('problem_objection_carry'):
            from .problem_objection_carry import seed_versions
            seeds.extend(seed_versions(records))
        versions, _ = _fold_objection_versions(reviews, set(), seeds=seeds)
        if records.get('problem_objection_carry'):
            from .problem_objection_carry import merge_versions
            merge_versions(records, arena, versions)
        return [dict(rows[-1], history=rows[-1].get('history', rows[:-1])) for _, rows in sorted(versions.items())]
    return copy.deepcopy(arena.once(('first_question_prior_versions', exclude_round), collect))


def _scope_inputs(records, artifacts, packet, round_id):
    from .problem_candidates import compute_candidate_set_digest, find_current_candidates
    from .problem_objection_carry import import_set_digest
    from .review_context_repair import slot_id
    prior = prior_scientific_objections(records, artifacts, exclude_round=round_id)
    refs = [dict(id=row['id'], material_version=row['material_version'], digest=digest(row)) for row in prior]
    return dict(round_id=round_id, candidate_set_digest=compute_candidate_set_digest(records),
        candidates=[dict(id=key, digest=digest(row)) for key, row in sorted(find_current_candidates(records).items())],
        bars=[dict(id=key, digest=digest(records['value_review'][key]),
                   slot_id=slot_id(records, records['review_assignment'][records['value_review'][key]['assignment_id']]))
              for key in packet['bar_ids']], import_set_digest=import_set_digest(records), prior_objections=refs,
        prior_objection_set_digest=digest(refs), contract=FIRST_QUESTION_PROTOCOL, cases_version=FIRST_QUESTION_CASES_VERSION)


def bind_first_question_round(records, artifacts, value, packet):
    """Derive round input; this pure helper is called before assignment storage."""
    if value['role'] != 'slate' or not uses_first_question(packet):
        return packet
    before = packet.get(FIRST_QUESTION_SCOPE_KEY)
    root_id = value.get('context', {}).get('first_question_round')
    round_id = before['round_id'] if before else root_id or value['id']
    current = _scope_inputs(records, artifacts, packet, round_id)
    if before is not None and before != current:
        raise ResearchError('review_packet_mismatch', 'Changed first-question input requires a new scientific round.')
    if root_id is not None and root_id != value['id']:
        root = records.get('review_assignment', {}).get(root_id)
        if root is None:
            raise ResearchError('invalid_review_context', 'Name the first root assignment of the first-question pair.')
        from .review_protocol import read_slate_scientific_packet
        retained = read_slate_scientific_packet(records, artifacts, root, round_root=True)
        if retained.get(FIRST_QUESTION_SCOPE_KEY) != current or root_id != current['round_id']:
            raise ResearchError('review_packet_mismatch', 'Both first-question reviews must assess the same frozen input.')
    packet = dict(packet, **{FIRST_QUESTION_SCOPE_KEY: current})
    existing = {row['id'] for row in packet.get('material_objections', [])}
    prior = prior_scientific_objections(records, artifacts, exclude_round=round_id)
    from .problem_candidates import _collect_candidate_lineage, find_current_candidates
    projected = [dict(row, candidate_ids=sorted(_collect_candidate_lineage(records, row['candidate_ids'])
                                              & set(find_current_candidates(records))))
                 if row.get('first_question') and 'origin' not in row else row for row in prior]
    packet['material_objections'] = list(packet.get('material_objections', [])) + [row for row in projected if row['id'] not in existing]
    packet.pop('digest', None)
    packet['digest'] = digest(packet)
    return packet


def _qualified_pair(records, artifacts, candidate_id, reviews):
    try:
        return _read_qualified_pair(records, artifacts, candidate_id, reviews)
    except ResearchError as error:
        return None, 'invalid_pair_binding:' + error.code
    except (KeyError, TypeError, ValueError, AttributeError):
        return None, 'incomplete_pair_binding'


def _read_qualified_pair(records, artifacts, candidate_id, reviews):
    from .problem_candidates import _is_current_review, find_current_candidates
    from .review_protocol import find_current_problem_bar_ids, read_slate_scientific_packet
    from .review_context_repair import slot_id
    reviews = [records.get('value_review', {}).get(row) if isinstance(row, str) else row for row in reviews]
    if len(reviews) != 2 or any(row is None for row in reviews):
        return None, 'missing_review_pair'
    bars = find_current_problem_bar_ids(records, artifacts)
    if len(bars) != 2 or candidate_id not in find_current_candidates(records):
        return None, 'candidate_or_bars_changed'
    packets, slots, reviewers = [], set(), set()
    heads = {}
    from .research_decisions import select_problem_slot_assignments
    from .review_protocol import build_problem_subject
    heads = select_problem_slot_assignments(records, 'slate', build_problem_subject(records, 'slate'))
    for review in reviews:
        assignment = records['review_assignment'][review['assignment_id']]
        slot = slot_id(records, assignment)
        head = heads.get(slot)
        if (slot in slots or normalized_text(review['reviewer_id']) in reviewers
                or head is not None and head['id'] != assignment['id']
                or normalized_text(review['reviewer_id']) != normalized_text(assignment['reviewer_id'])
                or not _is_current_review(records, artifacts, review, bars, sorted(find_current_candidates(records)))):
            return None, 'invalid_review_or_effective_slot'
        packet = read_slate_scientific_packet(records, artifacts, assignment)
        parameters = assignment.get('prompt', {}).get('parameters', {})
        if (packet.get('problem_contract') != PROBLEM_PROTOCOL_V6 or parameters.get('problem_contract') != PROBLEM_PROTOCOL_V6
                or not is_first_question_contract(packet.get(FIRST_QUESTION_CONTRACT_KEY))
                or not is_first_question_contract(parameters.get(FIRST_QUESTION_CONTRACT_KEY))
                or 'first_question' not in review['payload']['value']):
            return None, 'missing_first_question_contract'
        scope = packet.get(FIRST_QUESTION_SCOPE_KEY)
        if not scope or type(scope.get('cases_version')) is not int or scope != _scope_inputs(records, artifacts, packet, scope['round_id']):
            return None, 'scientific_scope_changed'
        packets.append(packet)
        slots.add(slot)
        reviewers.add(normalized_text(review['reviewer_id']))
    expected_slots = {slot_id(records, records['review_assignment'][records['value_review'][key]['assignment_id']]) for key in bars}
    if slots != expected_slots or packets[0][FIRST_QUESTION_SCOPE_KEY] != packets[1][FIRST_QUESTION_SCOPE_KEY]:
        return None, 'different_round_or_bar_slots'
    return (reviews, packets), None


def build_first_question_scope(records, artifacts, candidate_id, reviews):
    pair, reason = _qualified_pair(records, artifacts, candidate_id, reviews)
    if pair is None:
        raise ResearchError(STATE_CODES['unreviewed'], DIAGNOSTIC_MESSAGES[STATE_CODES['unreviewed']],
                            dict(candidate_id=candidate_id, rule=reason))
    selected, packets = pair
    scope = packets[0][FIRST_QUESTION_SCOPE_KEY]
    return dict(candidate_id=candidate_id, candidate_digest=digest(records['problem_candidate'][candidate_id]),
        candidate_set_digest=scope['candidate_set_digest'], round_id=scope['round_id'],
        review_refs=[dict(id=row['id'], digest=digest(row), assignment_id=row['assignment_id'],
                          output_digest=row['output_digest'], composite=row.get('composite'))
                     for row in sorted(selected, key=lambda item: item['id'])],
        bar_refs=copy.deepcopy(scope['bars']), import_set_digest=scope['import_set_digest'],
        prior_objection_set_digest=scope['prior_objection_set_digest'],
        contract=scope['contract'], cases_version=scope['cases_version'])


def objection_scope(scope, objection):
    return dict(scope, objection_id=objection['id'], objection_version=objection['material_version'],
                objection_digest=digest(objection), ground_ids=[row['id'] for row in objection['first_question']['grounds']])


def validate_first_question_adjudication(scope, output):
    _fields(output, ('objection_id', 'disposition', 'reason', 'evidence', 'correction_admissible', 'ground_decisions'), '')
    if output['objection_id'] != scope['objection_id']:
        _fail('/objection_id', 'scoped_objection')
    _text(output['reason'], '/reason')
    _items(output['evidence'], '/evidence', nonempty=True)
    if output['correction_admissible'] is not None and type(output['correction_admissible']) is not bool:
        _fail('/correction_admissible', 'correction_boolean_or_null')
    seen, dispositions = set(), []
    for index, row in enumerate(_items(output['ground_decisions'], '/ground_decisions', nonempty=True)):
        path = '/ground_decisions/' + str(index)
        _fields(row, ('ground_id', 'disposition', 'reason', 'evidence'), path)
        _text(row['ground_id'], path + '/ground_id')
        if row['ground_id'] not in scope['ground_ids'] or row['ground_id'] in seen:
            _fail(path + '/ground_id', 'exact_ground_coverage')
        seen.add(row['ground_id'])
        if row['disposition'] not in ('upheld', 'not_upheld', 'unresolved'):
            _fail(path + '/disposition', 'ground_disposition')
        dispositions.append(row['disposition'])
        _text(row['reason'], path + '/reason')
        _items(row['evidence'], path + '/evidence', nonempty=True)
    if seen != set(scope['ground_ids']):
        _fail('/ground_decisions', 'complete_ground_coverage')
    aggregate = 'not_upheld' if all(item == 'not_upheld' for item in dispositions) else (
                 'upheld' if 'unresolved' not in dispositions else 'unresolved')
    if output['disposition'] != aggregate:
        _fail('/disposition', 'complete_ground_aggregation')


def _bar_answer(records, artifacts, objection, passage):
    """Read a bar from the authenticated evidence of its producing objection."""
    from .evaluation import Evaluation
    from .research_decisions import _response
    identifier, expected = passage['review_id'], passage['review_digest']
    if 'origin' not in objection:
        review = records.get('value_review', {}).get(identifier)
        if review is not None and digest(review) == expected:
            return _response(review['payload'])
    else:
        from .problem_objection_provenance import verify_carries
        arena = Evaluation.of(records, artifacts)
        arena.once(('first_question_carried_bars', digest(records.get('problem_objection_carry', {}))),
                   lambda: verify_carries(records, arena))
        retained = {member['evidence_id'] for carry in records.get('problem_objection_carry', {}).values()
                    for member in carry['members'] if (member['origin'], member['origin_id']) ==
                    (objection['origin'], objection.get('origin_id'))}
        for reference in objection['evidence']:
            if (reference.get('record_kind') != 'problem_carried_evidence'
                    or reference['id'] not in retained):
                continue
            wrapper = records.get('problem_carried_evidence', {}).get(reference['id'])
            if wrapper is None or digest(wrapper) != reference.get('digest'):
                break
            for entry in wrapper['projection'].get('version_evidence', []):
                if (entry.get('record_kind') == 'value_review' and entry.get('id') == identifier
                        and entry.get('digest') == expected):
                    projection = entry['record']
                    if projection.get('record_reference', {}).get('digest') == expected:
                        return _response({key: value for key, value in projection.items() if key != 'record_reference'})
    raise ResearchError('research_review_binding_stale', 'The exact bar review is missing from authenticated objection evidence.',
                        dict(review_id=identifier, review_digest=expected, origin=objection.get('origin')))


def _bar_item(answer, passage):
    from .review_text_matching import find_text_match
    matches = []
    for leaf, text_value in enumerate(_walk(answer)):
        if isinstance(text_value, str):
            for index, item in enumerate(re.split(r'\n\s*\n|\n(?=\s*(?:[-*]|\d+[.)])\s)', text_value)):
                if find_text_match(item, passage['text']) is not None:
                    matches.append((leaf, index))
    return matches[0] if len(matches) == 1 else None


def _same_bar_item(records, artifacts, left_objection, right_objection, left, right):
    left_answer = _bar_answer(records, artifacts, left_objection, left)
    right_answer = _bar_answer(records, artifacts, right_objection, right)
    if (left['review_id'], left['review_digest']) != (right['review_id'], right['review_digest']):
        return False
    a, b = _bar_item(left_answer, left), _bar_item(right_answer, right)
    return a is not None and a == b


def _routine_agreement(records, artifacts, left, right):
    left_entry, right_entry = left['first_question']['entry'], right['first_question']['entry']
    for a in left_entry['grounds']:
        if a['way'] != 'routine':
            continue
        for b in right_entry['grounds']:
            if b['way'] != 'routine':
                continue
            if a['routine_basis'] == b['routine_basis'] == 'named_statement':
                return True
            if a['routine_basis'] != 'both_blind_bars' or b['routine_basis'] != 'both_blind_bars':
                continue
            items_a = [row['bar'] for row in left_entry['nearest'] if row['id'] in a['nearest_ids'] and row['bar']]
            items_b = [row['bar'] for row in right_entry['nearest'] if row['id'] in b['nearest_ids'] and row['bar']]
            if len(items_a) == len(items_b) == 2 and all(any(
                    _same_bar_item(records, artifacts, left, right, x, y) for y in items_b) for x in items_a):
                return True
    return False


def _paired_resolution(objection, reviews, candidate_id):
    statuses = []
    for review in reviews:
        entry = review['payload']['value']['first_question'][candidate_id]
        finding = next((row for row in entry['carried_findings'] if row['objection_id'] == objection['id']
                        and row['material_version'] == objection['material_version']), None)
        if finding is None:
            return False
        required = {row['id'] for row in objection['first_question']['grounds']}
        if ({row['ground_id'] for row in finding['ground_findings']} != required
                or any(row['status'] != 'resolved' for row in finding['ground_findings'])):
            return False
        statuses.append(True)
    return len(statuses) == 2


def _current_routine_support(objection, review, candidate_id):
    """Only a current slot's complete continuing findings support an older ground."""
    grounds = objection['first_question']['grounds']
    if 'origin' not in objection and objection['review_id'] == review['id']:
        continuing = {ground['id'] for ground in grounds}
    else:
        findings = review['payload']['value']['first_question'][candidate_id]['carried_findings']
        finding = next((row for row in findings if (row['objection_id'], row['material_version']) ==
                        (objection['id'], objection['material_version'])), None)
        if finding is None or {row['ground_id'] for row in finding['ground_findings']} != {row['id'] for row in grounds}:
            return None
        continuing = {row['ground_id'] for row in finding['ground_findings'] if row['status'] == 'continuing'}
    supported = [ground for ground in grounds if ground['id'] in continuing and ground['way'] == 'routine']
    if not supported:
        return None
    typed = objection['first_question']
    return dict(objection, first_question=dict(typed, entry=dict(typed['entry'], grounds=supported)))


def evaluate_first_question(records, artifacts, candidate_id, reviews):
    """Apply the ordered scientific decision, without writes or reviewer calls."""
    from .evaluation import Evaluation
    from . import review_protocol as protocol
    arena = Evaluation.of(records, artifacts)
    result = dict(state='unreviewed', scope=None, objections=[], applied_adjudications=[], stale_adjudications=[], diagnostics=[])
    pair, reason = _qualified_pair(records, arena, candidate_id, reviews)
    if pair is None:
        from .review_context_repair import slot_id
        named = [row if isinstance(row, str) else row.get('id') for row in reviews if row is not None]
        bars = (protocol.find_current_problem_bar_ids(records, arena)
                if records.get('workspace', {}).get('problem') else [])
        expected = {slot_id(records, records['review_assignment'][records['value_review'][key]['assignment_id']]) for key in bars}
        held = {slot_id(records, records['review_assignment'][row['assignment_id']])
                for key in named for row in [records.get('value_review', {}).get(key)]
                if row is not None and row.get('assignment_id') in records.get('review_assignment', {})}
        result['diagnostics'].append(dict(code=STATE_CODES['unreviewed'], message=DIAGNOSTIC_MESSAGES[STATE_CODES['unreviewed']],
            candidate_id=candidate_id, rule=reason, review_ids=named, missing_slots=sorted(expected - held),
            next_action=dict(workflow='review-assignment', role='slate',
                             instruction='Obtain the complete current pair in one first-question scientific round.')))
        return result
    reviews, packets = pair
    scope = build_first_question_scope(records, arena, candidate_id, reviews)
    result['scope'] = scope
    objections = prior_first_question_objections(records, arena, candidate_id, exclude_round=scope['round_id'])
    objections.extend(row for review in reviews for row in collect_first_question_objections(records, arena, review)
                      if candidate_id in row['candidate_ids'])
    objections = list({(row['id'], row['material_version']): row for row in objections}.values())
    result['objections'] = objections
    for adjudication in records.get('review_adjudication', {}).values():
        prior = adjudication.get(FIRST_QUESTION_SCOPE_KEY, {})
        if (adjudication.get('scope_kind') == 'first_question' and prior.get('candidate_id') == candidate_id
                and not any(prior == objection_scope(scope, row) for row in objections)):
            result['stale_adjudications'].append(dict(id=adjudication['id'], message=STALE_ADJUDICATION_MESSAGE))
    remaining, upheld, contests, unresolved = [], set(), set(), set()
    for objection in objections:
        exact = objection_scope(scope, objection)
        authorities = []
        for adjudication in records.get('review_adjudication', {}).values():
            if adjudication.get('scope_kind') != 'first_question' or adjudication.get('objection_id') != objection['id']:
                continue
            if adjudication.get(FIRST_QUESTION_SCOPE_KEY) != exact:
                if not any(row['id'] == adjudication['id'] for row in result['stale_adjudications']):
                    result['stale_adjudications'].append(dict(id=adjudication['id'], message=STALE_ADJUDICATION_MESSAGE))
                continue
            state = protocol.adjudication_state(records, arena, adjudication['id'])
            if state['ready']:
                authorities.append(adjudication)
        # Only an authenticated continuation/replacement can supersede a prior
        # authority. Two unrelated assessors cannot be chosen by convenience.
        heads = [row for row in authorities if not any(_adjudication_descends(records, later, row)
                                                       for later in authorities if later['id'] != row['id'])]
        if len(heads) > 1:
            raise ResearchError('research_review_binding_stale', 'Competing first-question adjudication authority is ambiguous.',
                                dict(objection_id=objection['id'], adjudication_ids=[row['id'] for row in heads]))
        disposition = heads[0]['disposition'] if heads else None
        if heads:
            result['applied_adjudications'].append(heads[0]['id'])
        if disposition == 'not_upheld' or (disposition is None and _paired_resolution(objection, reviews, candidate_id)):
            continue
        remaining.append(objection)
        if disposition == 'upheld':
            upheld.add(objection['id'])
        elif disposition == 'unresolved':
            unresolved.add(objection['id'])
        for assignment in records.get('review_assignment', {}).values():
            context = assignment.get('context', {})
            if (assignment['role'] == 'adjudicator' and context.get('scope_kind') == 'first_question'
                    and context.get('objection_id') == objection['id']):
                frozen = protocol._read_json(arena, assignment['packet'])
                if frozen.get(FIRST_QUESTION_SCOPE_KEY) == exact:
                    contests.add(objection['id'])
        # A carried detailed disagreement also remains a contest.
        for review in reviews:
            for finding in review['payload']['value']['first_question'][candidate_id]['carried_findings']:
                if (finding['objection_id'], finding['material_version']) == (objection['id'], objection['material_version']):
                    if any(row['status'] == 'contested' for row in finding['ground_findings']):
                        contests.add(objection['id'])
    held = bool(upheld)
    routine_support = []
    from .review_context_repair import slot_id
    for row in remaining:
        if row['id'] in contests | unresolved:
            continue
        if any(ground['way'] in ('stated', 'pursued') for ground in row['first_question']['grounds']):
            held = True
        for review in reviews:
            support = _current_routine_support(row, review, candidate_id)
            if support is not None:
                routine_support.append((slot_id(records, records['review_assignment'][review['assignment_id']]),
                                        normalized_text(review['reviewer_id']), support))
    if any(left_slot != right_slot and left_reviewer != right_reviewer
           and _routine_agreement(records, arena, left, right)
           for index, (left_slot, left_reviewer, left) in enumerate(routine_support)
           for right_slot, right_reviewer, right in routine_support[index + 1:]):
        held = True
    result['state'] = 'held' if held else 'contested' if remaining else 'admitted'
    if result['state'] in STATE_CODES:
        code = STATE_CODES[result['state']]
        result['diagnostics'].append(dict(code=code, message=DIAGNOSTIC_MESSAGES[code], candidate_id=candidate_id,
                                         objection_ids=[row['id'] for row in remaining],
                                         ground_ids=[ground['id'] for row in remaining for ground in row['first_question']['grounds']],
            review_ids=[row['id'] for row in reviews], next_action=dict(
                workflow='review-assignment' if result['state'] == 'contested' else 'problem-candidate',
                instruction='Resolve the complete scoped refusal, or record an evidenced candidate successor.')))
    return result


def _adjudication_descends(records, later, earlier):
    from .review_context_repair import _exposure_lineage
    if later['assignment_id'] == earlier['assignment_id']:
        return False
    assignment = records['review_assignment'][later['assignment_id']]
    return any(row['id'] == earlier['assignment_id'] for row in _exposure_lineage(records, assignment, allow_empty_history=True))
