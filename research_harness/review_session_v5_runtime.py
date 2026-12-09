"""Native authentication adapters for prospective result and blind-bar sessions.

All credit starts at selected, protocol-authenticated observations. Historical
transition checks read the recorded admission revision through the store's
snapshot reader. Artifact availability is never a reading receipt.
"""

from __future__ import annotations

import copy
import hashlib

from .evidence import digest
from .errors import ResearchError
from .problem_openness import serialize_record


def require(condition, message):
    if not condition:
        raise ResearchError('review_invocation_unverified', message)


def at_revision(records, artifacts, revision=None):
    if revision is None:
        return records, artifacts
    from .evaluation import Evaluation
    require(callable(getattr(records, 'read_snapshot', None)),
            'Historical session authentication requires recorded revision history.')
    selected = Evaluation.of(records, artifacts).read_snapshot(revision)
    return selected.records, selected


def revision_of(records):
    reader = getattr(records, 'read_revision', None)
    require(callable(reader), 'A transition requires an authoritative store revision.')
    return reader()


def identity(assignment):
    from .review_context_repair import slot_id
    return dict(id=assignment['id'], subject=copy.deepcopy(assignment['subject']), role=assignment['role'],
        reviewer_id=assignment['reviewer_id'], author_id=assignment['author_id'],
        slot_id=assignment.get('slot_id') or slot_id({}, assignment))


def stable_inventory(inventory):
    result = copy.deepcopy(inventory)
    for unit in result['units']:
        unit.setdefault('key', digest([unit['kind'], unit['identity'], unit.get('representation', 'utf-8'), unit['artifact']['media_type']]))
        unit.setdefault('phase', 'bulk')
        unit.setdefault('representation', 'utf-8')
        unit.setdefault('required_display', [])
    logical = {row['key']: row for row in result.get('result_evidence', {}).get('units', [])}
    aliases = copy.deepcopy(result.get('carry_aliases', []))
    seen = {digest(row) for row in aliases}
    for unit in result['units']:
        for key in unit.get('aliases', []):
            require(key in logical, 'A physical body has an unbound logical alias.')
            row = dict(old_stable_key=unit['key'], new_stable_key=key,
                old_source_identity=copy.deepcopy(unit.get('source_identity', unit['identity'])),
                new_source_identity=dict(logical_identity=copy.deepcopy(logical[key]['identity'])))
            if digest(row) not in seen:
                aliases.append(row)
                seen.add(digest(row))
    if aliases:
        result['carry_aliases'] = aliases
    return result


def carry_plan(plan, inventory, binding=None):
    """Pin the semantic carry view beside the native capacity plan."""
    result = copy.deepcopy(plan)
    result['targets'] = [dict(handle=row['handle'], key=row.get('key', row['id']),
                              meaning=row.get('meaning', row['label'])) for row in inventory['targets']]
    if binding is not None:
        result['carry'] = copy.deepcopy(binding)
    return result


def carry_assignment(assignment):
    require('carry_plan' in assignment.get('session_chain', {}), 'The transition has no pinned carry plan.')
    return dict(assignment, id=assignment['session_chain']['first_assignment_id'],
                capacity_plan=assignment['session_chain']['carry_plan'])


def selected_observations(records, artifacts, assignment, *, include_current=True):
    """Authenticate every selected native request and its acceptance in this chain."""
    from . import review_protocol as protocol, review_session_dispatch as dispatch
    assignments = records.get('review_assignment', {})
    rows, seen = [], set()
    current = assignment if include_current else assignments.get(assignment.get('history_assignment_id'))
    while current is not None:
        require(current['id'] not in seen, 'The session lineage is cyclic.')
        seen.add(current['id'])
        rows.append(current)
        current = assignments.get(current.get('history_assignment_id'))
    observations = []
    for current in reversed(rows):
        implementation = dispatch.implementation_for_assignment(current)
        packet = protocol._read_json(artifacts, current['packet'])
        implementation.authenticate_session_binding(records, artifacts, current, packet)
        attempt, output = protocol.read_assignment_output(records, artifacts, current['id'])
        if attempt is None:
            continue
        require(protocol.authenticate_attempt(records, artifacts, current, attempt),
                'The selected session observation failed native authentication.')
        raw_attempt_output = protocol._read_json(artifacts, attempt['output'])
        selected_output, correction = attempt['output'], None
        if output != raw_attempt_output:
            from .review_output_correction import selected_correction
            correction = selected_correction(records, artifacts, current['id'])
            require(correction is not None and correction['attempt_id'] == attempt['id']
                    and correction['output'] == output
                    and correction['source_raw_output_digest'] == digest(raw_attempt_output)
                    and correction['corrected_raw_output_digest'] == digest(output),
                    'The selected output differs from its authenticated artifact and correction.')
            selected_output = records['review_output_correction'][correction['id']]['corrected_output']
            require(protocol._read_json(artifacts, selected_output) == output,
                    'The selected correction differs from its authenticated artifact.')
        if implementation.find_session_kind(packet) == 'request':
            implementation.validate_request_output(artifacts, current, packet, output)
        elif output.get('stage') == 'request':
            implementation.validate_final_turn_output(records, artifacts, current, packet, output,
                expanded=True, attempt=attempt)
        elif output.get('stage') != 'request':
            # Terminal scientific answers add no component-reading credit. Their
            # scientific acceptance belongs to final recording, which separately
            # validates all citations against the earlier authenticated reading.
            continue
        observation = implementation._project_completed_turn(artifacts, current, packet, attempt, output)
        require(observation is not None, 'The accepted request has no native observation projection.')
        observation.update(assignment=current, attempt=attempt, packet=packet,
            raw_output=output, raw_attempt_output=raw_attempt_output, correction=correction,
            selected_output=selected_output, selected_output_digest=selected_output['sha256'],
            request_digest=attempt['request']['sha256'], output_digest=attempt['output']['sha256'])
        observations.append(observation)
    return observations


def accepted_requests(observation, state):
    """Project the first native acceptance, excluding diagnostic request rows."""
    first_turn = {}
    for row in state['requests']:
        if row['status'] in ('repeated', 'over_allowance', 'rejected'):
            continue
        if row['id'] not in first_turn:
            first_turn[row['id']] = None if 'origin' in row else row.get('turn')
    accepted = {identifier for identifier, turn in first_turn.items() if turn == observation['number']}
    selected, seen = [], set()
    for row in observation['raw_output'].get('requests', []):
        identifier = row['id']
        if identifier in accepted and identifier not in seen:
            seen.add(identifier)
            selected.append(copy.deepcopy(row))
    return selected


def result_observations(records, artifacts, assignment, *, include_current=True):
    from . import review_session_v5 as session
    _, inventory, _ = session.read_bound_session(artifacts, assignment)
    projection = inventory['result_evidence']
    units = {row['handle']: row for row in inventory['units']}
    result = []
    reference = assignment['session_chain'].get('transition')
    if reference is not None:
        from . import review_protocol as protocol, review_session_carry_v1 as carry
        prepared = protocol._read_json(artifacts, reference)
        manifest = carry.authenticate_carried_material(AuthenticatedState(records, assignment), artifacts,
            carry_assignment(assignment), prepared['carry'])
        for turn in manifest['turns']:
            origin = records['review_assignment'][turn['assignment_id']]
            attempt = records['review_attempt'][turn['attempt_id']]
            delivered = []
            for span in turn['ranges']:
                unit = units[span['new_unit']]
                if 'body' in unit:
                    text = artifacts.read(unit['artifact']).decode('utf-8')
                    delivered.append(dict(body=unit['body'], sha256=unit['sha256'], representation=unit['representation'],
                        start=span['new_start'], end=span['new_end'], text=text[span['new_start']:span['new_end']]))
            result.append(dict(manifest_digest=digest(projection['manifest']), assignment_id=origin['id'],
                attempt_id=attempt['id'], request_sha256=attempt['request']['sha256'], output_sha256=attempt['output']['sha256'],
                packet_sha256=origin['packet']['sha256'], inventory_sha256=origin['session_chain']['inventory']['sha256'],
                plan_sha256=origin['capacity_plan']['artifact']['sha256'], deliveries=delivered))
    for observation in selected_observations(records, artifacts, assignment, include_current=include_current):
        current, attempt = observation['assignment'], observation['attempt']
        binding = session.read_session_binding(observation['packet'])
        deliveries = []
        for row in observation['deliveries']:
            unit = units[row['unit']]
            if 'body' in unit and row['end'] > row['start']:
                deliveries.append(dict(body=unit['body'], sha256=unit['sha256'], representation=unit['representation'],
                    start=row['start'], end=row['end'], text=row['text']))
        result.append(dict(manifest_digest=digest(projection['manifest']), assignment_id=current['id'],
            attempt_id=attempt['id'], request_sha256=attempt['request']['sha256'],
            output_sha256=attempt['output']['sha256'], packet_sha256=current['packet']['sha256'],
            inventory_sha256=current['session_chain']['inventory']['sha256'], plan_sha256=current['capacity_plan']['artifact']['sha256'],
            deliveries=deliveries))
    return result


def verify_result(records, artifacts, assignment, *, include_current=True):
    from . import review_session_v5 as session
    from .review_result_evidence_v1 import verify_result_evidence
    _, inventory, _ = session.read_bound_session(artifacts, assignment)
    projection = dict(inventory['result_evidence'], bodies={})
    return verify_result_evidence(projection, lambda store: result_observations(
        records, store, assignment, include_current=include_current), artifacts)


def _head(records, assignment):
    from .review_session_carry_v1 import same_identity
    members = [row for row in records.get('review_assignment', {}).values()
               if same_identity(identity(row), identity(assignment))]
    head = max(members, key=lambda row: row['recorded_revision'])
    successor = next((row['id'] for row in members if row.get('context', {}).get('session_refresh', {}).get(
        'assignment_id') == assignment['id']), None)
    return head, successor


def check_eligibility(records, artifacts, prior, successor, at_revision=None):
    from . import review_protocol as protocol
    from .review_session_carry_v1 import same_identity
    records, artifacts = globals()['at_revision'](records, artifacts, at_revision)
    require(same_identity(identity(prior), identity(successor)), 'The successor changes the reviewer boundary.')
    route = records.get('review_route', {}).get(successor['route_id'])
    require(route is not None, 'The successor route is missing.')
    require(successor['route_id'] not in protocol.retired_routes(records), 'The successor route is retired.')
    require(protocol.route_state(records, artifacts, successor['route_id'])['context_status'] == 'verified_for_route',
            'The successor route is not verified.')
    protocol.require_verified_context(records, artifacts, prior, route_id=successor['route_id'])
    return True


class AuthenticatedState:
    """T204 adapter backed by native protocol and revision authentication."""
    def __init__(self, records, successor=None):
        self.records = records
        self.successor = successor

    def read_carry_context(self, artifacts, predecessor_id, revision=None):
        from . import review_protocol as protocol
        records, artifacts = at_revision(self.records, artifacts, revision)
        prior = records.get('review_assignment', {}).get(predecessor_id)
        require(prior is not None, 'The transition predecessor is missing at admission.')
        head, successor = _head(records, prior)
        eligible = check_eligibility(records, artifacts, prior, self.successor or prior)
        return dict(revision=revision_of(records), head_assignment_id=head['id'],
            currency=protocol.compute_problem_review_currency(records, artifacts) if prior['role'] == 'result' else None,
            settled=not protocol.has_pending_invocation(records, prior['id']), route_eligible=eligible,
            context_eligible=eligible, successor_assignment_id=successor)

    def authenticate_carry_state(self, artifacts, predecessor_id, revision):
        from . import review_protocol as protocol, review_session_dispatch as dispatch
        records, artifacts = at_revision(self.records, artifacts, revision)
        prior = records.get('review_assignment', {}).get(predecessor_id)
        require(prior is not None, 'The carry predecessor is missing at admission.')
        implementation = dispatch.implementation_for_assignment(prior)
        plan, inventory, _ = implementation.read_bound_session(artifacts, prior)
        inventory = stable_inventory(inventory)
        logical = protocol._read_json(artifacts, prior['session_chain']['logical'])
        inventory.setdefault('problem_evidence_digest', logical.get('problem_evidence_digest'))
        if implementation.PROTOCOL == 'exactory-independent-review-sources-v4':
            inventory['structural_occurrences'] = structural_occurrences(artifacts, inventory)
        authenticate_frozen_sources(records, artifacts, prior, inventory)
        observations = selected_observations(records, artifacts, prior)
        attempt, _ = protocol.read_assignment_output(records, artifacts, prior['id'])
        state = (implementation.rebuild_session_state(records, artifacts, prior, inventory, plan,
            records['review_route'][prior['route_id']]) if attempt is not None else
            implementation.read_bound_session(artifacts, prior)[2])
        native = []
        requests = copy.deepcopy(state.get('inherited_requests', []))
        source_completion = logical.get('source_completion') or {}
        prior_context = None
        for request in requests:
            current = next(row for row in state['requests'] if row.get('request_uid') == request['request_uid'])
            if current['status'] != 'pending' and request['processing_status'] != 'terminal':
                mapping = request['current_mapping']
                from .review_session_carry_v1 import subtract_intervals
                if mapping is not None:
                    satisfied = not subtract_intervals(mapping['intervals'],
                        [[row['start'], row['end']] for row in state['deliveries'] if row['unit'] == mapping['unit']])
                elif request['original_request'].get('kind') in ('source', 'source_need', 'artifact'):
                    from . import review_bar_delivery_v1 as bar
                    from .review_prompt_paragraphs import uses_normalized_quotes
                    if prior_context is None:
                        prior_resolved = bar.resolve_completion_request_versions(
                            source_completion.get('bar_delivery'), source_completion.get('needs', ()))
                        prior_units = bar._units(dict(inventory=inventory), artifacts)
                        prior_coverage = {}
                        carried_rows = [dict(unit=row['new_unit'], start=row['new_start'], end=row['new_end'],
                                             sha256=row['span_sha256'])
                                        for turn in state.get('carried_turns', []) for row in turn['ranges']]
                        delivery_rows = [
                            row if 'sha256' in row else dict(row, sha256=hashlib.sha256(
                                bar._text(artifacts, prior_units[row['unit']])[row['start']:row['end']].encode('utf-8')
                            ).hexdigest())
                            for row in state['deliveries'] if row.get('unit') in prior_units]
                        bar._add_coverage(carried_rows + delivery_rows, prior_coverage, prior_units, artifacts)
                        prior_context = (prior_resolved, prior_units, prior_coverage)
                    prior_resolved, prior_units, prior_coverage = prior_context
                    _, targets = bar._inherited_request_targets(
                        request, prior_units, artifacts, prior_resolved, normalized=uses_normalized_quotes(prior))
                    satisfied = bar._covered(targets, prior_coverage, prior_units)
                else:
                    satisfied = False
                request.update(processing_status='terminal', request_satisfied=satisfied,
                    settlement_provenance=dict(assignment_id=prior['id'], state_digest=digest(state)))
        units = {row['handle']: row for row in inventory['units']}
        for observation in observations:
            current, attempt = observation['assignment'], observation['attempt']
            binding = implementation.read_session_binding(observation['packet'])
            bindings = dict(packet_digest=current['packet']['sha256'], inventory_digest=digest(inventory),
                plan_digest=current['capacity_plan']['digest'], state_digest=binding['state_digest'])
            deliveries = [{key: row[key] for key in ('unit', 'start', 'end')} for row in observation['deliveries']]
            native.append(dict(assignment=dict(identity(current), protocol=implementation.PROTOCOL, **bindings),
                attempt=dict(id=attempt['id'], assignment_id=current['id'], request_digest=attempt['request']['sha256'],
                    output_digest=observation['selected_output_digest'],
                    raw_output_digest=attempt['output']['sha256']), packet=current['packet'], request=attempt['request'],
                output=observation['selected_output'], raw_attempt_output=attempt['output'],
                correction=copy.deepcopy(observation['correction']),
                acceptance='delivery_only' if observation['delivery_only'] else 'accepted',
                deliveries=deliveries, recorded_inventory_digest=binding['inventory_digest'],
                recorded_plan_digest=binding['plan_digest'], **bindings))
            if observation['delivery_only']:
                continue
            for request in accepted_requests(observation, state):
                targets = implementation._resolve_requested_units(inventory, request)
                intervals, unit = [], None
                if len(targets) == 1:
                    unit = targets[0]['handle']
                    intervals = [[0, targets[0]['characters']]]
                    if request['kind'] == 'passage':
                        text = artifacts.read(targets[0]['artifact']).decode('utf-8')
                        from .openness_reading_v7 import _find_anchor
                        from .review_prompt_paragraphs import uses_normalized_quotes
                        start = _find_anchor(text, request.get('anchor'), uses_normalized_quotes(current))
                        intervals = [[start, min(len(text), start + request['characters'])]] if start is not None else []
                saved = next(row for row in state['requests'] if row['id'] == request['id']
                             and row.get('turn') == observation['number']
                             and row['status'] not in ('repeated', 'over_allowance', 'rejected'))
                terminal = saved['status'] != 'pending'
                covered = [row for row in state['deliveries'] if row.get('unit') == unit]
                from .review_session_carry_v1 import subtract_intervals
                satisfied = bool(intervals) and not subtract_intervals(intervals,
                    [[row['start'], row['end']] for row in covered])
                requests.append(dict(assignment_id=current['id'], attempt_id=attempt['id'], request=request,
                    unit=unit, intervals=intervals, processing_status='terminal' if terminal else 'pending',
                    request_satisfied=satisfied, settlement_provenance=dict(assignment_id=prior['id'],
                        state_digest=digest(state)) if terminal else None))
        frozen = copy.deepcopy(state)
        frozen.update(turns=native, requests=requests)
        frozen['excerpts'] = [dict(row, assignment_id=next(item['assignment']['id'] for item in observations
            if item.get('number') == row['turn']) if 'turn' in row else row.get('assignment_id', predecessor_id))
            for row in frozen['excerpts'] if row['status'] == 'verified']
        # Bind retained excerpts to their exact originating accepted observation.
        for excerpt in frozen['excerpts']:
            if 'attempt_id' not in excerpt:
                origin = next((row for row in observations if row.get('number') == int(excerpt['handle'].split('_')[0][1:])), None)
                require(origin is not None, 'A retained excerpt has no accepted origin.')
                excerpt.update(assignment_id=origin['assignment']['id'], attempt_id=origin['attempt']['id'])
        logical = protocol._read_json(artifacts, prior['session_chain']['logical'])
        reviews = [row for row in records.get('value_review', {}).values() if row['assignment_id'] == prior['id']]
        if reviews:
            require(len(reviews) == 1, 'One selected final can bind only one recorded review.')
            authenticate_recorded_final(records, artifacts, prior, reviews[0])
            frozen['final_assessment'] = copy.deepcopy(reviews[0]['payload'])
        return dict(assignment=identity(prior), inventory=inventory, plan=carry_plan(plan, inventory), state=frozen,
            state_digest=digest(frozen), completed=bool(reviews), currency=logical.get('problem_review_currency'))


def read_session(records, artifacts, assignment, at_revision=None):
    from . import review_protocol as protocol, review_session_dispatch as dispatch
    records, artifacts = globals()['at_revision'](records, artifacts, at_revision)
    implementation = dispatch.implementation_for_assignment(assignment)
    plan, inventory, state = implementation.read_bound_session(artifacts, assignment)
    observations = selected_observations(records, artifacts, assignment)
    attempt, _ = protocol.read_assignment_output(records, artifacts, assignment['id'])
    if attempt is not None:
        state = implementation.rebuild_session_state(records, artifacts, assignment, inventory, plan,
            records['review_route'][assignment['route_id']])
    inventory = stable_inventory(inventory)
    authenticate_frozen_sources(records, artifacts, assignment, inventory)
    turns = []
    for row in observations:
        deliveries = []
        for delivery in row['deliveries']:
            deliveries.append(dict(delivery, sha256=hashlib.sha256(delivery['text'].encode('utf-8')).hexdigest()))
        binding = implementation.read_session_binding(row['packet'])
        deliveries.extend(copy.deepcopy(item) for item in binding.get('plan', {}).get('now', []) if 'unit' not in item)
        output = dict(copy.deepcopy(row['raw_output']), requests=accepted_requests(row, state))
        turns.append(dict(assignment_id=row['assignment']['id'], attempt_id=row['attempt']['id'],
            request_digest=row['request_digest'], output_digest=row['output_digest'],
            raw_output_digest=row['output_digest'], selected_output_digest=row['selected_output_digest'],
            output=output, deliveries=deliveries))
        turns[-1]['output_digest'] = digest(turns[-1]['output'])
    lineage, current = set(), assignment
    while current is not None:
        require(current['id'] not in lineage, 'The recorded bar lineage is cyclic.')
        lineage.add(current['id'])
        predecessor = current.get('history_assignment_id') or current.get('context', {}).get('session_refresh', {}).get('assignment_id')
        current = records.get('review_assignment', {}).get(predecessor)
    reviews = sorted((row for row in records.get('value_review', {}).values()
                      if row['assignment_id'] in lineage),
                     key=lambda row: row['recorded_revision'])
    latest = reviews[-1] if reviews else None
    review = latest if latest and latest['assignment_id'] == assignment['id'] else None
    if review is not None:
        authenticate_recorded_final(records, artifacts, assignment, review)
    objections = []
    if review:
        from .research_decisions import list_stated_objections, state_objection
        for row in list_stated_objections(review):
            normalized = state_objection(review, row)
            versions = {reference['link']['version_id'] for reference in row['evidence']
                if reference.get('kind') == 'source'}
            needs = [dict(version_id=request['version_id'], depth=request['depth'])
                for turn in observations for request in turn['raw_output'].get('requests', [])
                if request['kind'] in ('source', 'source_need') and request.get('version_id') in versions]
            objections.append(dict(normalized, assignment_id=review['assignment_id'], source_needs=needs))
    logical = protocol._read_json(artifacts, assignment['session_chain']['logical'])
    if logical.get('source_completion'):
        inherited = {row['id']: row for row in logical['source_completion']['material_objections']}
        if review is None:
            objections = copy.deepcopy(list(inherited.values()))
        else:
            for row in objections:
                if row['id'] in inherited:
                    prior = inherited[row['id']]
                    row.update(assignment_id=prior['assignment_id'], material_version=prior['material_version'],
                               source_needs=copy.deepcopy(prior['source_needs']))
    head, successor = _head(records, assignment)
    return dict(assignment_id=assignment['id'], inventory=inventory, state=state, observations=turns,
        predecessor_delivery=copy.deepcopy(logical.get('source_completion', {}).get('bar_delivery')),
        completion_needs=copy.deepcopy(logical.get('source_completion', {}).get('needs', [])),
        carried_delivery=[dict(unit=row['new_unit'], start=row['new_start'], end=row['new_end'], sha256=row['span_sha256'])
            for turn in state.get('carried_turns', []) for row in turn['ranges']], display_coverage=[],
        material_objections=objections, blind_context=copy.deepcopy(logical.get('field_context', {
            key: logical[key] for key in ('field', 'area', 'problem_areas', 'rubric_definition') if key in logical})),
        standard={key: copy.deepcopy(value) for key, value in review['payload']['value'].items()
            if key in ('consequence', 'reason', 'evidence', 'rubric_anchors', 'area_standards')} if review else None,
        last_recorded_bar_assignment_id=latest['assignment_id'] if latest else None, completed=bool(review),
        settled=not protocol.has_pending_invocation(records, assignment['id']), head_assignment_id=head['id'],
        successor_assignment_id=successor, revision=revision_of(records))


def bar_ledger(records, artifacts, assignment):
    from .review_bar_delivery_v1 import describe_bar_delivery
    recorded = records['review_assignment'][assignment['id']]
    require(all(assignment.get(key) == value for key, value in recorded.items()), 'The bar receipt differs from its assignment.')
    return describe_bar_delivery(records, artifacts, recorded, read_session=read_session)


def read_capture(records, artifacts, version_id, depth, at_revision=None):
    from . import review_session_v5 as session
    records, artifacts = globals()['at_revision'](records, artifacts, at_revision)
    work = records.get('work', {}).get(version_id)
    require(work is not None and depth in ('abstract', 'fulltext'), 'The source version or depth is unknown.')
    # The native inventory authenticates provenance and text forms before exposure.
    built = session.build_session_inventory(records, artifacts, {})
    units = [row for row in built['inventory']['units'] if row['kind'] == depth and row['identity'].get('version_id') == version_id]
    if depth == 'abstract':
        from .reading import selected_abstract
        selected = selected_abstract(work)
        units = [row for row in units if selected is not None and row['identity']['source_id'] == selected['source_id']
                 and row['artifact'] == selected['artifact']]
    else:
        from .graph import main_captures
        selected = main_captures(records, work)
        from .bar_sources import _fulltext_source
        for capture in selected:
            if capture.get('text'):
                _fulltext_source(records, artifacts, work, capture)
        bindings = {(row['source_id'], row['text']['sha256']) for row in selected if row.get('text')}
        units = [row for row in units if (row['identity']['source_id'], row['sha256']) in bindings]
    require(len(units) == 1, 'The source need requires one exact eligible native main capture.')
    unit = stable_inventory(dict(units=units))['units'][0]
    from .review_transport import is_binary_evidence
    require(not is_binary_evidence(artifacts.read(unit['artifact']), unit['artifact']['media_type']),
            'The capture is not an eligible text representation.')
    from .source_links import validate_link, span_locator
    text = artifacts.read(unit['artifact']).decode('utf-8')
    validate_link(records, artifacts, dict(version_id=version_id, source_id=unit['identity']['source_id'],
        artifact=unit['artifact'], locator=span_locator(text, 0, len(text), excerpt_length=0)))
    return dict(unit=unit, identity_resolutions=resolve_source_identities(records, artifacts, version_id))


def plan_result_projection(records, artifacts, packet):
    """Authenticate the original logical input before any delivery factoring."""
    from .review_result_evidence_v1 import plan_result_evidence
    from .review_parts import classify_required_body
    require(packet.get('digest') == digest({key: value for key, value in packet.items() if key != 'digest'}),
            'The original logical packet digest is invalid.')
    from .problem_claims import describe_problem_evidence, compute_problem_evidence_digest
    require(packet['problem_evidence_digest'] == compute_problem_evidence_digest(records, artifacts)
            and packet['problem_evidence'] == describe_problem_evidence(records, artifacts),
            'The original logical packet differs from its native scientific evidence.')
    for row in packet.get('evidence', []):
        original = artifacts.read(row['artifact'])
        require(classify_required_body(row, original)['representation'] == 'complete',
                'The original logical packet has an unauthenticated representation.')
    bound = {kind: dict(records.get(kind, {})) for kind in
             ('reading', 'work', 'source', 'source_bundle', 'citation_locator')}
    projection = plan_result_evidence(bound, artifacts, packet)
    projection['original_packet'] = copy.deepcopy(packet)
    for content in projection['bodies'].values():
        artifacts.put(content, 'application/json')
    return projection


def prepare_transition(records, artifacts, value, inventory, plan, logical, revision):
    """Plan immutable carry and transition bodies before the request preflight."""
    from . import review_session_carry_v1 as carry, review_result_refresh_v1 as refresh
    binding = value.get('context', {}).get('session_refresh', {})
    protocol = binding.get('protocol')
    if protocol not in ('result-review-refresh-v1', 'bar-source-completion-v1'):
        return None
    prior = records['review_assignment'][binding['assignment_id']]
    successor = dict(value, **identity(value))
    adapter = AuthenticatedState(records, successor)
    if prior['prompt']['parameters']['source_rules'] == 'exactory-independent-review-sources-v4':
        snapshot = adapter.authenticate_carry_state(artifacts, prior['id'], revision - 1)
        inventory['carry_mappings'] = structural_mappings(artifacts, snapshot, inventory)
    pinned = carry_plan(plan, inventory, dict(transition_protocol=protocol,
        admission_revision=revision - 1, predecessor_assignment_id=prior['id'], successor=identity(value)))
    if protocol == refresh.PROTOCOL:
        from . import review_protocol as native
        earlier = native._read_json(artifacts, prior['session_chain']['logical'])
        pinned['carry'].update(previous_currency=earlier.get('problem_review_currency'),
                               currency=logical.get('problem_review_currency'))
        prepared = refresh.prepare_result_refresh(adapter, artifacts, prior['id'], inventory, pinned)
    else:
        from . import review_bar_delivery_v1 as bar
        completion = bar.plan_bar_source_completion(records, artifacts, prior, binding['needs'], successor=successor,
            read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility)
        manifest = carry.plan_carried_material(adapter, artifacts, prior['id'], inventory, pinned)
        prepared = dict(protocol=protocol, completion=completion, carry=manifest)
    return dict(prepared=prepared, plan=pinned)


def transition_initial_state(records, artifacts, assignment, inventory, plan, logical):
    from . import review_protocol as protocol, review_session_v5 as session
    from . import review_session_carry_v1 as carry, review_result_refresh_v1 as refresh
    reference = assignment.get('session_chain', {}).get('transition')
    if reference is None:
        return None
    prepared = protocol._read_json(artifacts, reference)
    pinned = protocol._read_json(artifacts, assignment['session_chain']['carry_plan']['artifact'])
    require(pinned == carry_plan(plan, inventory, pinned['carry']),
            'The carry plan differs from the native pinned capacity allocation.')
    binding = assignment.get('context', {}).get('session_refresh', {})
    require(binding.get('protocol') == prepared['protocol'] == pinned['carry']['transition_protocol']
            and binding.get('assignment_id') == pinned['carry']['predecessor_assignment_id']
            and pinned['carry']['admission_revision'] == assignment['recorded_revision'] - 1,
            'The recorded transition bindings disagree.')
    adapter = AuthenticatedState(records, assignment)
    bound = carry_assignment(assignment)
    if prepared['protocol'] == refresh.PROTOCOL:
        refresh.authenticate_result_refresh(adapter, artifacts, bound, prepared)
        initial = prepared['initial_state']
    elif prepared['protocol'] == 'bar-source-completion-v1':
        from . import review_bar_delivery_v1 as bar
        bar.authenticate_bar_source_completion(records, artifacts, assignment, prepared['completion'],
            read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility)
        carry.authenticate_carried_material(adapter, artifacts, bound, prepared['carry'])
        # Reconstruct the completion packet at its recorded revision, including
        # the common carry authenticator, without comparing today's head.
        historical, historical_artifacts = at_revision(records, artifacts, prepared['completion']['admission_revision'])
        bar.build_bar_source_completion_packet(historical, historical_artifacts, assignment, prepared['completion'],
            prepared['carry'], authenticate_carry=lambda unused_records, store, current, manifest:
                carry.authenticate_carried_material(AuthenticatedState(records, current), store, bound, manifest),
            read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility)
        initial = dict(carried_turns=prepared['carry']['turns'], excerpts=prepared['carry']['excerpts'],
            carried_notes=prepared['carry']['notes'], notes=prepared['carry']['notes'],
            request_dispositions=prepared['carry']['request_dispositions'], requests=prepared['carry']['request_mappings'])
    else:
        raise ResearchError('review_invocation_unverified', 'The recorded transition protocol is unknown.')
    state = session.build_session_state(inventory, [], records['review_route'][assignment['route_id']], plan)['state']
    state.update({key: copy.deepcopy(value) for key, value in initial.items() if key != 'requests'})
    state['inherited_requests'] = copy.deepcopy(initial['requests'])
    carry_reference = assignment['session_chain']['carried_delivery']
    require(protocol._read_json(artifacts, carry_reference) == prepared['carry'],
            'The carried-delivery artifact differs from its authenticated manifest.')
    state['carried_delivery'] = dict(protocol=carry.PROTOCOL, artifact=copy.deepcopy(carry_reference),
        digest=digest(prepared['carry']), counts=copy.deepcopy(prepared['carry']['counts']))
    if prepared['protocol'] == refresh.PROTOCOL:
        state['refresh_delta'] = copy.deepcopy(prepared['delta'])
    state['latest_notes'] = initial['notes'][-1]['text'] if initial.get('notes') else None
    # Native runtime rows are separate from the immutable remapping ledger.
    state['requests'], state['pending_requests'] = [], []
    for request in initial['requests']:
        row = copy.deepcopy(request['original_request'])
        mapping = request['current_mapping']
        if mapping is not None and row['kind'] in ('unit', 'passage'):
            row['unit'] = mapping['unit']
        row.update(status='delivered' if request['processing_status'] == 'terminal' else 'pending',
                   request_uid=request['request_uid'], origin=request)
        state['requests'].append(row)
        if request['processing_status'] != 'terminal':
            state['pending_requests'].append(row)
    for turn in prepared['carry']['turns']:
        for row in turn['ranges']:
            state['deliveries'].append(dict(unit=row['new_unit'], part=0, start=row['new_start'],
                end=row['new_end'], sha256=row['span_sha256'], turn=0))
    charges = prepared['carry']['charges']['targets']
    for row in state['allowances']['targets']:
        row['used'] = charges.get(row['handle'], 0)
    return state


def recheck_transition(records, artifacts, assignment):
    """Called under the assignment write lock, before any successor is written."""
    from . import review_protocol as protocol, review_result_refresh_v1 as refresh
    reference = assignment.get('session_chain', {}).get('transition')
    if reference is None:
        return
    prepared = protocol._read_json(artifacts, reference)
    if prepared['protocol'] == refresh.PROTOCOL:
        refresh.recheck_result_refresh(AuthenticatedState(records, assignment), artifacts,
                                      carry_assignment(assignment), prepared)
    elif prepared['protocol'] == 'bar-source-completion-v1':
        from . import review_bar_delivery_v1 as bar
        prior = records['review_assignment'][prepared['completion']['assignment_id']]
        expected = bar.plan_bar_source_completion(records, artifacts, prior, prepared['completion']['needs'],
            successor=assignment, read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility)
        require(expected == prepared['completion'], 'The source-completion admission state changed before commit.')
    else:
        raise ResearchError('review_invocation_unverified', 'The recorded transition protocol is unknown.')


def final_admission(artifacts, assignment, inventory, state):
    from . import review_protocol as protocol, review_result_refresh_v1 as refresh
    reference = assignment.get('session_chain', {}).get('transition')
    if reference is None:
        return
    prepared = protocol._read_json(artifacts, reference)
    if prepared['protocol'] != refresh.PROTOCOL:
        return
    from . import review_session_v5 as session
    require(not state['pending_requests'], 'New requests remain pending at final admission.')
    # The final checker consumes authenticated coverage and obligations. Native
    # turn and excerpt authentication remains the adapter's separate contract.
    final = {key: copy.deepcopy(state[key]) for key in ('deliveries', 'refresh_delta_delivered', 'objection_accepted')}
    final['requests'] = copy.deepcopy(state.get('inherited_requests', []))
    for request in final['requests']:
        native = next(row for row in state['requests'] if row.get('request_uid') == request['request_uid'])
        request['processing_status'] = 'pending' if native['status'] == 'pending' else 'terminal'
        if native['status'] == 'settled':
            request['status'] = 'settled'
    final['required_display_satisfied'] = not any(unit.get('required_display') for unit in inventory['units'])
    final['final_targets_complete'] = len({row['id'] for row in session.final_targets(inventory, state)}) == len(session.final_targets(inventory, state))
    refresh.require_final_admission(inventory, prepared['carry'], final)


def enrich_result_bars(records, artifacts, packet):
    from .review_bar_delivery_v1 import project_bar_delivery_limits
    identifiers = {row['assignment_id'] for field in ('bars', 'own_bars') for row in packet.get(field, [])}
    bars = [records['review_assignment'][key] for key in sorted(identifiers)
            if records['review_assignment'][key].get('session_chain')]
    result = copy.deepcopy(packet)
    result['bar_delivery_limits'] = project_bar_delivery_limits(records, artifacts, bars, read_session=read_session)
    result.pop('digest', None)
    result['digest'] = digest(result)
    return result


def request_plans_for_initial(artifacts, route, assignment, inventory, state, logical):
    """Plan pending bar source requests for turn 1 of a source-completion chain."""
    from . import review_bar_delivery_v1 as bar, review_session_v5 as v5
    source_completion = logical.get('source_completion') or {}
    initial_view = dict(
        assignment_id=assignment['id'],
        inventory=stable_inventory(copy.deepcopy(inventory)),
        state=copy.deepcopy(state),
        observations=[],
        predecessor_delivery=copy.deepcopy(source_completion.get('bar_delivery')),
        completion_needs=copy.deepcopy(source_completion.get('needs', [])),
        carried_delivery=[dict(unit=row['new_unit'], start=row['new_start'], end=row['new_end'],
                               sha256=row['span_sha256'])
                          for turn in state.get('carried_turns', []) for row in turn['ranges']],
        display_coverage=[],
    )
    return _plan_bar_requests_from_view(
        initial_view, v5, lambda req: bar.plan_bar_source_request_from_view(artifacts, route, assignment, initial_view, req))


def request_plans(records, artifacts, assignment):
    from .review_bar_delivery_v1 import plan_bar_source_request
    from . import review_session_dispatch as dispatch
    view = read_session(records, artifacts, assignment)
    # This view is produced once from selected native observations. The pure
    # planner receives that exact authenticated view for every pending request.
    def frozen_view(unused_records, unused_artifacts, unused_assignment, at_revision=None):
        require(at_revision is None, 'Pending request projection uses its authenticated current view.')
        return copy.deepcopy(view)
    implementation = dispatch.implementation_for_assignment(assignment)
    return _plan_bar_requests_from_view(
        view, implementation, lambda req: plan_bar_source_request(records, artifacts, assignment, req, read_session=frozen_view))


def _plan_bar_requests_from_view(view, implementation, planner):
    def source_target(request):
        if request['kind'] in ('source', 'source_need'):
            return True
        units = implementation._resolve_requested_units(view['inventory'], request)
        return bool(units) and all(row['kind'] in ('abstract', 'fulltext') for row in units)

    # Bounded passages use the native interval planner, which enforces their
    # allowance and can redeliver an anchor after earlier whole-source coverage.
    return {request['id']: planner(
        {key: value for key, value in request.items() if key not in ('turn', 'status', 'request_uid', 'origin')})
        for request in view['state']['pending_requests']
        if source_target(request) and request['kind'] != 'passage'}


def completion_logical(records, artifacts, value, packet, revision):
    """Construct only the authenticated blind source-completion context."""
    from . import review_bar_delivery_v1 as bar
    binding = value['context']['session_refresh']
    prior = records['review_assignment'][binding['assignment_id']]
    successor = dict(value, slot_id=prior['slot_id'])
    completion = bar.plan_bar_source_completion(records, artifacts, prior, binding['needs'], successor=successor,
        read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility)
    allowed = ('protocol', 'role', 'subject', 'reviewer_id', 'dossier_id', 'field', 'area', 'problem_areas',
               'rubric_definition', 'rubric_grades', 'source_rules', 'source_inventory',
               'problem_contract', 'first_question_contract', 'bar_blindness')
    result = {key: copy.deepcopy(packet[key]) for key in allowed if key in packet}
    result.update(field_context=completion['blind_context'], source_completion=completion,
        prior_bar_standard=completion['prior_bar_standard'], material_objections=completion['material_objections'],
        source_needs=completion['needs'], bar_delivery=completion['bar_delivery'], evidence=[])
    result['digest'] = digest(result)
    return result


def require_final_evidence(records, artifacts, assignment):
    """Recompute delivery obligations independently of phase selection."""
    from . import review_session_v5 as session
    plan, inventory, state = session.read_bound_session(artifacts, assignment)
    require(not session._list_remaining_units(inventory, state), 'Required evidence remains unread at final work.')
    require(not state['pending_requests'], 'Requests remain pending at final work.')
    require(not any(unit.get('required_display') for unit in inventory['units']),
            'A text session cannot satisfy outstanding display obligations.')
    if assignment['role'] == 'result':
        require(state['objection_accepted'], 'The result objection turn has not been accepted.')
        # The terminal answer supplies no reading credit. Selecting it here would
        # re-enter its own scientific validation through read_assignment_output.
        verify_result(records, artifacts, assignment, include_current=False)
    final_admission(artifacts, assignment, inventory, state)


def resolve_source_identities(records, artifacts, version_id):
    """Resolve an unversioned request only by its exact native identifier.

A prose citation has no mechanical resolution here. Exact identifier equality
is established from native captured-source membership, never title similarity
or a family alias. Every resolution binds the selected originating observation.
"""
    from .identities import normalize_identifier
    resolutions, roots = [], set()
    for assignment in records.get('review_assignment', {}).values():
        if assignment['role'] != 'bar' or not assignment.get('session_chain'):
            continue
        root = assignment['session_chain']['first_assignment_id']
        if root in roots:
            continue
        roots.add(root)
        members = [row for row in records['review_assignment'].values()
                   if row.get('session_chain', {}).get('first_assignment_id') == root]
        head = max(members, key=lambda row: row['recorded_revision'])
        for turn in selected_observations(records, artifacts, head):
            for request in turn['raw_output'].get('requests', []):
                if request['kind'] != 'source_need' or request['version_id'] is not None:
                    continue
                try:
                    exact = normalize_identifier(request['citation'])
                except ResearchError:
                    continue
                if exact == version_id:
                    resolutions.append(dict(request_uid=digest([turn['assignment']['id'], turn['attempt']['id'], request['id']]),
                        citation=request['citation'], version_id=version_id))
    return resolutions


def authenticate_frozen_sources(records, artifacts, assignment, inventory):
    from .source_links import validate_link, span_locator
    units = [row for row in inventory['units'] if row['kind'] in ('abstract', 'fulltext')]
    if not units:
        return
    root = records['review_assignment'][assignment['session_chain']['first_assignment_id']]
    frozen, store = at_revision(records, artifacts, root['recorded_revision'] - 1)
    for unit in units:
        if unit['kind'] == 'fulltext':
            from .bar_sources import _fulltext_source
            work = frozen.get('work', {}).get(unit['identity']['version_id'])
            require(work is not None, 'The frozen source version is missing.')
            matches = [capture for capture in work.get('fulltexts', [])
                       if capture['source_id'] == unit['identity']['source_id']
                       and capture.get('text') == unit['artifact']]
            require(len(matches) == 1, 'The frozen source requires one exact native capture.')
            _fulltext_source(frozen, store, work, matches[0])
        text = store.read(unit['artifact']).decode('utf-8')
        require(len(text) == unit['characters'] and unit['artifact']['sha256'] == unit['sha256'],
                'A frozen source representation changed.')
        validate_link(frozen, store, dict(version_id=unit['identity']['version_id'],
            source_id=unit['identity']['source_id'], artifact=unit['artifact'],
            locator=span_locator(text, 0, len(text), excerpt_length=0)))


def structural_occurrences(artifacts, inventory):
    """Bind v4 frame children to T202 identities before seeing any successor."""
    import json
    from .review_result_evidence_v1 import _identity
    result = []
    def visit(unit, value, full_path, relative_path, member_identity):
        identity = member_identity
        result.append(dict(unit=unit['handle'], path=list(relative_path), stable_key=digest(['record', identity]),
            source_identity=dict(logical_identity=copy.deepcopy(identity))))
        if isinstance(value, dict):
            for key in sorted(value):
                visit(unit, value[key], full_path + [key], relative_path + [key], ['member', full_path + [key]])
        elif isinstance(value, list):
            counts = {}
            for index, row in enumerate(value):
                sha256 = digest(row)
                count = counts.get(sha256, 0)
                counts[sha256] = count + 1
                visit(unit, row, full_path + [index], relative_path + [index], _identity(tuple(full_path), row, count))
    for unit in inventory['units']:
        if unit['kind'] == 'frame':
            text = artifacts.read(unit['artifact']).decode('utf-8')
            value = json.loads(text)
            require(serialize_record(value).decode('utf-8') == text, 'The predecessor frame is not canonical JSON.')
            path = copy.deepcopy(unit['identity']['field'])
            visit(unit, value, path, [], ['member', path])
    return result


def structural_mappings(artifacts, snapshot, inventory):
    from .review_session_carry_v1 import locate_structural_span
    if not snapshot['state']['turns']:
        return []
    old = {row['handle']: row for row in snapshot['inventory']['units']}
    mappings = []
    for entry in snapshot['inventory'].get('structural_occurrences', []):
        prior = old[entry['unit']]
        text = artifacts.read(prior['artifact']).decode('utf-8')
        start, end = locate_structural_span(text, entry['path'])
        for unit in inventory['units']:
            if (entry['stable_key'] == unit['key'] and entry['source_identity'] == unit.get('source_identity', unit['identity'])
                    and prior['representation'] == unit['representation']
                    and prior['artifact']['media_type'] == unit['artifact']['media_type']
                    and text[start:end] == artifacts.read(unit['artifact']).decode('utf-8')):
                mappings.append(dict(old_unit=entry['unit'], new_unit=unit['handle'], old_path=entry['path']))
    return mappings


def authenticate_recorded_final(records, artifacts, assignment, review):
    """A stored review is context only after matching its native selected final."""
    from .review_composite import read_final_output
    from .research_decisions import _response
    require(review.get('assignment_id') == assignment['id']
            and review.get('packet_digest') == assignment['packet_digest']
            and review.get('prompt_hash') == assignment['prompt_hash'],
            'The recorded review does not bind its native assignment.')
    observed, _ = read_final_output(records, artifacts, assignment)
    require(observed is not None and observed == _response(review['payload'])
            and digest(observed) == review['output_digest'],
            'The recorded review differs from its selected scientific output.')
