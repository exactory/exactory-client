"""Authenticated interim result concerns and their final disposition obligations."""

from __future__ import annotations

import copy

from .errors import ResearchError
from .evidence import digest
from .operations import fields, text

PROTOCOL = 'result-review-objections-v1'


def project_objections(observation):
    """Project an accepted observation, preserving its exact answer bindings."""
    result = []
    for finding in observation['output']['objections']:
        identifier = 'interim:%s:%s:%s' % (observation['first_assignment_id'], observation['number'], finding['id'])
        row = dict(copy.deepcopy(finding), id=identifier, stated_id=finding['id'],
            assignment_id=observation['assignment_id'], attempt_id=observation['attempt_id'],
            packet_digest=observation['packet_digest'], output_digest=observation['output_digest'],
            recorded_revision=observation['recorded_revision'],
            problem_review_currency=observation.get('problem_review_currency'))
        row['material_version'] = digest(dict(id=identifier, finding=finding,
            **{key: row[key] for key in ('assignment_id', 'attempt_id', 'packet_digest', 'output_digest')}))
        result.append(row)
    return result


def validate_objection_output(artifacts, assignment, packet, output):
    """Validate the separate phase and its existing request and evidence rules."""
    from . import review_session_v5 as session
    require = session._require_turn
    fields(output, ('schema_version', 'stage', 'notes', 'objections', 'requests', 'settled_requests'),
           code='invalid_review_session_turn', path='')
    require(output['stage'] == 'objections', path='/stage')
    _, inventory, state = session.read_bound_session(artifacts, assignment)
    require(session.next_session_phase('result', inventory, state) == 'objection', path='/stage')
    adapted = dict(output, stage='request', excerpts=[])
    del adapted['objections']
    session.validate_reading_output(artifacts, assignment, packet, adapted)
    require(isinstance(output['objections'], list), path='/objections')
    handles = session.build_handle_packet(packet, artifacts, assignment)['handle_table']
    retained = {row['handle'] for row in state['excerpts'] if row['status'] == 'verified'}
    retained_references = [handles[handle]['reference'] for handle in retained]
    seen = set()
    for index, finding in enumerate(output['objections']):
        path = '/objections/%d' % index
        fields(finding, ('id', 'claim', 'reason', 'evidence', 'resolution_condition'),
               code='invalid_review_session_turn', path=path)
        for key in ('id', 'claim', 'reason', 'resolution_condition'):
            text(finding[key], 'Material objection ' + key, code='invalid_review_session_turn')
        require(finding['id'] not in seen, path=path + '/id')
        seen.add(finding['id'])
        require(isinstance(finding['evidence'], list) and bool(finding['evidence']), path=path + '/evidence')
        for reference in finding['evidence']:
            # The expansion boundary retains exact delivered record references. A
            # source handle is permitted only for an accepted retained excerpt.
            if isinstance(reference, dict) and set(reference) == {'ref'}:
                require(reference['ref'] in retained,
                        path=path + '/evidence', reference=reference)
            elif reference in retained_references:
                continue
            else:
                from .review_protocol import collect_carried_records, find_carried_record
                require(isinstance(reference, dict) and reference.get('kind') == 'record', path=path + '/evidence')
                carried = collect_carried_records({ 'review_assignment': {assignment['id']: assignment}},
                    artifacts, assignment['id'], packets=[session.core_citation_packet(artifacts, assignment)])
                require(find_carried_record({}, carried, reference, frozen=True) is not None, path=path + '/evidence')


def validate_final_findings(interim, output):
    """Validate nested forms before checking qualified final dispositions."""
    from .errors import describe_error_at
    from .operations import describe_json_type
    from .review_refusal import contract_check
    from . import strategy

    with contract_check('review.shape'):
        fields(output, ('value', 'objections'), optional=None, code='invalid_value_review', path='')
    with contract_check('review.value'):
        fields(output['value'], ('objection_findings',), optional=None, code='invalid_value_review', path='/value')
        findings = output['value']['objection_findings']
        path = '/value/objection_findings'
        if not isinstance(findings, list):
            raise ResearchError('invalid_value_review', 'Return an array of objection findings.',
                dict(path=path, expected_type='array', received_type=describe_json_type(findings)))
        by_id = {}
        for index, row in enumerate(findings):
            item_path = path + '/' + str(index)
            fields(row, ('id', 'status', 'reason', 'evidence'), code='invalid_value_review', path=item_path)
            with describe_error_at(item_path + '/id'):
                text(row['id'], 'Objection finding ID', code='invalid_value_review')
            with describe_error_at(item_path + '/status'):
                strategy.choice(row['status'], ('resolved', 'continuing', 'contested'),
                                'Prior objection status', 'invalid_value_review')
            if row['id'] in by_id:
                raise ResearchError('invalid_value_review', 'Address every interim objection exactly once.',
                                    dict(path=item_path + '/id'))
            by_id[row['id']] = row
        missing = {row['id'] for row in interim} - by_id.keys()
        if missing:
            raise ResearchError('invalid_value_review', 'Address every interim objection exactly once.',
                                dict(path=path, missing_ids=sorted(missing)))
    with contract_check('review.objections'):
        objections = output['objections']
        if not isinstance(objections, list):
            raise ResearchError('invalid_value_review', 'Return an array of material objections.',
                dict(path='/objections', expected_type='array', received_type=describe_json_type(objections)))
        final = {}
        for index, row in enumerate(objections):
            path = '/objections/' + str(index)
            fields(row, ('id', 'claim', 'reason', 'evidence', 'resolution_condition'),
                   code='invalid_value_review', path=path)
            for key in ('id', 'claim', 'resolution_condition'):
                with describe_error_at(path + '/' + key):
                    text(row[key], 'Material objection ' + key, code='invalid_value_review')
            final[row['id']] = (index, row)
        for objection in interim:
            if by_id[objection['id']]['status'] not in ('continuing', 'contested'):
                continue
            retained = final.get(objection['id'])
            if retained is None:
                raise ResearchError('invalid_value_review', 'Retain each continuing or contested interim concern.',
                                    dict(path='/objections', objection_id=objection['id']))
            index, row = retained
            for key in ('claim', 'resolution_condition'):
                if row[key] != objection[key]:
                    raise ResearchError('invalid_value_review', 'Retain each continuing or contested interim concern.',
                        dict(path='/objections/%d/%s' % (index, key), objection_id=objection['id']))


def describe_result_sessions(records, artifacts):
    """Expose selected accepted findings even before a successor freezes them."""
    from . import review_protocol as protocol, review_session_v5 as session
    heads = {}
    for assignment in records.get('review_assignment', {}).values():
        if (assignment['role'] == 'result' and assignment.get('prompt', {}).get('parameters', {}).get('source_rules')
                == session.PROTOCOL):
            root = assignment['session_chain']['first_assignment_id']
            if root not in heads or heads[root]['recorded_revision'] < assignment['recorded_revision']:
                heads[root] = assignment
    result = {}
    for root, head in heads.items():
        plan, inventory, state = session.read_bound_session(artifacts, head)
        attempt, output = protocol.read_assignment_output(records, artifacts, head['id'])
        if attempt is not None and protocol.authenticate_attempt(records, artifacts, head, attempt):
            state = session.rebuild_session_state(records, artifacts, head, inventory, plan,
                                                  records['review_route'][head['route_id']])
        logical = protocol._read_json(artifacts, head['session_chain']['logical'])
        currency = logical.get('problem_review_currency')
        current = protocol.compute_problem_review_currency(records, artifacts)
        stale = currency != current
        findings = [dict(row, currency_status='superseded' if stale else 'current')
                    for row in state['interim_objections']]
        from .review_session_v5_texts import RESULT_STATUS_TEXT_V1, RESULT_STALE_STATUS_TEXT_V1
        phase = session.next_session_phase('result', inventory, state)
        message = RESULT_STATUS_TEXT_V1.format(count=len(findings), currency=currency, chain_id=root, phase=phase)
        if stale:
            message += ' ' + RESULT_STALE_STATUS_TEXT_V1
        result[root] = dict(slot_id=head['slot_id'], reviewer_id=head['reviewer_id'],
            phase=phase, message=message, head_assignment_id=head['id'],
            problem_review_currency=currency, interim_objections=findings, refresh_available=stale,
            forecast=session.describe_session_forecast(artifacts, records['review_route'][head['route_id']],
                                                       inventory, plan, capacity_profile(records, head), state=state))
    return result


def capacity_profile(records, assignment):
    from .review_route_capacity import read_output_profile
    return read_output_profile(records, records['review_route'][assignment['route_id']])
