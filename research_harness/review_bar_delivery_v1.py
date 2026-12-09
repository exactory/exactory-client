"""Pure prospective bar delivery and source-completion rules.

Integration hooks, owned by T203:

* Supply read_session(records, artifacts, assignment, at_revision=None). It must
  authenticate the recorded protocol, selected accepted observations, request,
  output, packet, inventory, plan, state, carry and display receipts. Its view
  contains inventory, state, observations, carried_delivery, display_coverage,
  material_objections, blind_context, standard, last_recorded_bar_assignment_id,
  completed, settled, head_assignment_id, successor_assignment_id and revision.
  Historical reads reconstruct eligibility at at_revision, not today's head.
  Source units have handle, kind, identity (including exact version_id and
  source binding), artifact, sha256, characters, representation and
  required_display. Observations have assignment_id, attempt_id, request_digest,
  output_digest, output (requests and settled_requests) and deliveries. Text
  deliveries and carried_delivery use unit, start, end and span sha256; status
  rows use request_id, status and request_complete. Display receipts use unit
  and obligation. Request UIDs are digest([assignment_id, attempt_id, id]).
* Supply read_capture(records, artifacts, version_id, depth, at_revision=None).
  Authenticate native source provenance and exact representation eligibility,
  including required display uses. Return unit and identity_resolutions. An
  identity resolution binds request_uid, citation and version_id exactly.
  Records retain each originating assignment's pinned review_route for request-row measurement. Ledger
  sources retain every authorized alias in unit_handles, with one canonical
  unit and entry_id for each exact source identity, representation and artifact.
* Supply check_eligibility(records, artifacts, prior, successor,
  at_revision=None) for ordinary route and blind-context eligibility. Call the
  planner again immediately before commit. Record its admission revision.
* Wire request planning at projection, the derived ledger at final recording,
  and project_bar_delivery_limits beside recorded bar standards in result core.
  A new capture never enters a frozen inventory through these helpers.
* Plan common carry with T204, then supply its authenticate_carried_material
  as authenticate_carry when constructing a completion packet. Supply the
  existing evidence validator to reassess_bar_objections at final validation.

All adapters are required. Validators raise on refusal or return False; None
is accepted for validators that raise on failure. There is no inferred
authentication or fallback to released session readers. Each normalized
material_objection retains its original assignment_id and material_version;
source_needs identify exact relevant sources.
Only the field standard, not a whole scientific assessment, belongs in standard.
"""

from __future__ import annotations

import copy
from collections.abc import Mapping
import hashlib
import math
from types import MappingProxyType

from .errors import ResearchError
from .evidence import digest


PROTOCOL = 'bar-source-delivery-v1'
COMPLETION_PROTOCOL = 'bar-source-completion-v1'
_IDENTITY = ('role', 'reviewer_id', 'author_id', 'dossier_id', 'slot_id')
_BINDINGS = MappingProxyType(dict(
    objection=frozenset(('assignment_id', 'objection_id', 'material_version')),
    request=frozenset(('assignment_id', 'attempt_id', 'ledger_digest', 'request_uid')),
    delivery_limit=frozenset(('assignment_id', 'attempt_id', 'ledger_digest', 'entry_id'))))
_EXCLUDED = frozenset(('statement', 'candidate', 'title', 'author_value_claim', 'value_claim',
                       'result_assessment', 'assessment', 'problem_evidence', 'resolution_criteria'))


def _require(condition, message):
    if not condition:
        raise ResearchError('review_bar_delivery_invalid', message)


def _object(value, required=()):
    _require(isinstance(value, dict) and set(required) <= value.keys(),
             'Supply an object with all required fields: %s.' % ', '.join(required))


def _list(value):
    _require(isinstance(value, list), 'Supply a list of authenticated rows.')


def _string(value):
    _require(isinstance(value, str) and bool(value.strip()), 'Identifiers and labels must be nonblank text.')


def _json_value(value, ancestors=None):
    """Reject invalid JSON values before any digest or native serialization."""
    if value is None or type(value) in (bool, int):
        return
    if isinstance(value, str):
        _require(not any(0xD800 <= ord(character) <= 0xDFFF for character in value),
                 'Text must contain valid Unicode scalar values.')
        return
    if type(value) is float:
        _require(math.isfinite(value), 'JSON numbers must be finite.')
        return
    _require(isinstance(value, (dict, list)), 'Supply only JSON containers and scalar values.')
    ancestors = set() if ancestors is None else ancestors
    _require(id(value) not in ancestors, 'JSON containers must be acyclic.')
    ancestors.add(id(value))
    if isinstance(value, dict):
        _require(all(isinstance(key, str) for key in value), 'JSON object keys must be text.')
        for key in value:
            _json_value(key, ancestors)
        children = value.values()
    else:
        children = value
    for child in children:
        _json_value(child, ancestors)
    ancestors.remove(id(value))


def _assignment(value):
    _object(value, ('id', 'route_id') + _IDENTITY)
    _json_value(value)
    for key in ('id', 'route_id') + _IDENTITY:
        if key == 'dossier_id' and value[key] is None:
            continue
        _string(value[key])


def _assignments(records):
    _require(isinstance(records, Mapping) and 'review_assignment' in records, 'Supply native assignment records.')
    _require(isinstance(records['review_assignment'], Mapping), 'Supply native assignment records.')
    return records['review_assignment']


def _revision(value, nullable=False):
    _require(nullable and value is None or type(value) is int and value >= 0,
             'A revision must be a nonnegative integer.')


def _unit_descriptor(unit):
    _object(unit, ('handle', 'kind', 'identity', 'artifact', 'sha256', 'characters',
                   'representation', 'required_display'))
    _json_value(unit)
    for key in ('handle', 'representation'):
        _string(unit[key])
    _require(unit['kind'] in ('abstract', 'fulltext'), 'Supply an eligible source depth.')
    _object(unit['identity'], ('version_id',))
    _string(unit['identity']['version_id'])
    _object(unit['artifact'], ('sha256', 'size', 'path', 'media_type'))
    for key in ('path', 'media_type'):
        _string(unit['artifact'][key])
    for value in (unit['sha256'], unit['artifact']['sha256']):
        _require(isinstance(value, str) and len(value) == 64
                 and all(character in '0123456789abcdef' for character in value),
                 'Source digests must be lowercase SHA-256 identifiers.')
    _require(type(unit['artifact']['size']) is int and unit['artifact']['size'] >= 0
             and type(unit['characters']) is int and unit['characters'] >= 0,
             'Source sizes and character lengths must be nonnegative integers.')
    _list(unit['required_display'])
    for obligation in unit['required_display']:
        _string(obligation)


def _route(records, assignment):
    from . import review_transport as transport
    _require(isinstance(records.get('review_route'), Mapping), 'Supply native route records.')
    route = records['review_route'].get(assignment['route_id'])
    _object(route, ('id', 'adapter', 'model', 'configuration'))
    _json_value(route)
    _require(route['id'] == assignment['route_id'], 'Use the exact pinned assignment route.')
    _string(route['model'])
    _require(isinstance(route['adapter'], str)
             and route['adapter'] in (transport.ADAPTER,) + tuple(transport.LOCAL_ADAPTERS),
             'Use a supported pinned route adapter.')
    _object(route['configuration'], ('max_output_tokens',))
    maximum = route['configuration']['max_output_tokens']
    _require(type(maximum) is int and maximum > 0, 'The pinned route requires a positive output limit.')
    return route


def _request(request, route):
    from . import review_route_capacity as capacity
    from .review_session_v4 import REQUEST_ROW_CHARACTERS
    _object(request, ('id', 'kind'))
    _json_value(request)
    identifier = request['id']
    _require(isinstance(identifier, str) and 0 < len(identifier) <= 120 and bool(identifier.strip()),
             'A request ID must contain 1 to 120 characters and must not be blank.')
    fields = dict(source=('version_id', 'depth'), source_need=('citation', 'version_id', 'depth', 'reason'),
                  artifact=('sha256',), unit=('unit',), passage=('unit', 'anchor', 'characters'),
                  inventory_page=('page',), list_page=('list', 'after'))
    kind = request['kind']
    _require(isinstance(kind, str) and kind in fields, 'Supply a supported request kind.')
    _require(set(request) == {'id', 'kind'} | set(fields[kind]), 'A request must contain its exact kind fields.')
    if kind in ('source', 'source_need'):
        _require(request['depth'] in ('abstract', 'fulltext'), 'A source request requires an exact depth.')
        _require(kind == 'source_need' and request['version_id'] is None
                 or isinstance(request['version_id'], str) and bool(request['version_id'].strip()),
                 'Source versions must be exact identifiers or unresolved citations.')
        if kind == 'source_need':
            _string(request['citation'])
            _string(request['reason'])
    elif kind in ('unit', 'passage'):
        _string(request['unit'])
        if kind == 'passage':
            _require(type(request['characters']) is int and 0 < request['characters'] <= 100000,
                     'A passage requires 1 to 100000 characters.')
            anchor = request['anchor']
            _require(anchor is None or isinstance(anchor, str) and 0 < len(anchor) <= 600,
                     'A passage anchor must be text of 1 to 600 characters or null.')
    elif kind == 'artifact':
        _string(request['sha256'])
    elif kind == 'inventory_page':
        _revision(request['page'])
    else:
        _string(request['list'])
        _require(request['after'] is None or isinstance(request['after'], str), 'A list cursor must be text or null.')
    _require(capacity.measure_capacity_value(route, request) <= REQUEST_ROW_CHARACTERS,
             'The request exceeds the route-measured request row limit.')


def _delivery(row):
    _object(row)
    _require('unit' in row or 'request_id' in row, 'A delivery must name a source unit or request.')
    if row.get('request_id') is not None:
        _string(row['request_id'])
    if 'request_complete' in row:
        _require(type(row['request_complete']) is bool, 'Request completion must be a boolean.')
    if 'status' in row:
        _require(row['status'] in ('unavailable', 'already_delivered', 'delivered', 'source_identity_unresolved',
                                   'not_found', 'needs_disposition'),
                 'Unknown request delivery status.')
    if 'unit' in row:
        _object(row, ('unit', 'start', 'end', 'sha256'))
        _string(row['unit'])
        _string(row['sha256'])
        _require(type(row['start']) is int and type(row['end']) is int and 0 <= row['start'] <= row['end'],
                 'Delivery intervals must be valid decoded character ranges.')
        _require(row.get('status', 'delivered') == 'delivered', 'A terminal status cannot grant text delivery credit.')


def _objections(rows):
    """Validate normalized historical records with authenticated lineage metadata."""
    _list(rows)
    for row in rows:
        _object(row, ('id', 'material_version', 'claim', 'resolution_condition', 'source_needs'))
        for key in ('id', 'material_version', 'claim', 'resolution_condition'):
            _string(row[key])
        if 'assignment_id' in row:
            _string(row['assignment_id'])
        _list(row['source_needs'])
        for need in row['source_needs']:
            _object(need, ('version_id', 'depth'))
            _require(need['version_id'] is None or isinstance(need['version_id'], str) and need['version_id'].strip(),
                     'An objection source need requires an exact version or unresolved citation.')
            _require(need['depth'] in ('abstract', 'fulltext'), 'An objection source need requires an exact depth.')


def _response_objections(rows):
    """Validate the five scientific fields of reviewer response objections."""
    _list(rows)
    fields = ('id', 'claim', 'reason', 'evidence', 'resolution_condition')
    for row in rows:
        _object(row, fields)
        _require(set(row) == set(fields), 'Reviewer response objections require exactly the five scientific fields.')
        for key in ('id', 'claim', 'reason', 'resolution_condition'):
            _string(row[key])
        _list(row['evidence'])
    _require(len({row['id'] for row in rows}) == len(rows), 'Reviewer response objection IDs must be unique.')


def _view(view, records):
    _object(view, ('assignment_id', 'inventory', 'state', 'observations', 'carried_delivery', 'display_coverage',
                   'material_objections', 'blind_context', 'standard', 'last_recorded_bar_assignment_id',
                   'completed', 'settled', 'head_assignment_id', 'successor_assignment_id', 'revision'))
    _json_value(view)
    _string(view['assignment_id'])
    _string(view['head_assignment_id'])
    for key in ('last_recorded_bar_assignment_id', 'successor_assignment_id'):
        if view[key] is not None:
            _string(view[key])
    for key in ('completed', 'settled'):
        _require(type(view[key]) is bool, 'Session completion and settlement must be booleans.')
    _revision(view['revision'])
    _object(view['state'])
    _object(view['blind_context'])
    if view['standard'] is not None:
        _object(view['standard'])
    _object(view['inventory'], ('units',))
    _list(view['inventory']['units'])
    for unit in view['inventory']['units']:
        _object(unit, ('kind', 'handle'))
        _string(unit['kind'])
        _string(unit['handle'])
        if unit['kind'] in ('abstract', 'fulltext'):
            _unit_descriptor(unit)
    _list(view['observations'])
    for row in view['observations']:
        _object(row, ('assignment_id', 'attempt_id', 'request_digest', 'output_digest', 'output', 'deliveries'))
        for key in ('assignment_id', 'attempt_id', 'request_digest', 'output_digest'):
            _string(row[key])
        _object(row['output'])
        _list(row['output'].get('requests', []))
        if row['output'].get('requests', []):
            original = _assignments(records).get(row['assignment_id'])
            _assignment(original)
            route = _route(records, original)
            for request in row['output'].get('requests', []):
                _request(request, route)
        _list(row['output'].get('settled_requests', []))
        for identifier in row['output'].get('settled_requests', []):
            _string(identifier)
        _list(row['deliveries'])
        for delivery in row['deliveries']:
            _delivery(delivery)
    _list(view['carried_delivery'])
    for row in view['carried_delivery']:
        _delivery(row)
    _list(view['display_coverage'])
    for row in view['display_coverage']:
        _object(row, ('unit', 'obligation'))
        _string(row['unit'])
        _string(row['obligation'])
    _objections(view['material_objections'])


def _adapter(function, name):
    _require(callable(function), 'Supply the authenticated %s integration hook.' % name)


def _read(records, artifacts, assignment, read_session, at_revision=None):
    _adapter(read_session, 'session')
    _adapter(getattr(artifacts, 'read', None), 'artifact reader')
    _assignment(assignment)
    _revision(at_revision, nullable=True)
    _require(_assignments(records).get(assignment['id']) == assignment,
             'The bar assignment must be the exact recorded assignment.')
    _require(assignment.get('role') == 'bar', 'Only a blind bar can use source completion.')
    _route(records, assignment)
    view = read_session(records, artifacts, assignment, at_revision=at_revision)
    _view(view, records)
    _require(view['assignment_id'] == assignment['id'], 'The authenticated state names a different bar.')
    return view


def _union(intervals, length):
    rows = []
    for start, end in intervals:
        _require(type(start) is int and type(end) is int and 0 <= start <= end <= length,
                 'Delivery intervals must be valid decoded character ranges.')
        if start != end:
            rows.append([start, end])
    result = []
    for start, end in sorted(rows):
        if result and start <= result[-1][1]:
            result[-1][1] = max(result[-1][1], end)
        else:
            result.append([start, end])
    return result


def _subtract(requested, covered, length):
    result = []
    for start, end in _union(requested, length):
        cursor = start
        for left, right in _union(covered, length):
            if right <= cursor or left >= end:
                continue
            if left > cursor:
                result.append([cursor, left])
            cursor = max(cursor, right)
        if cursor < end:
            result.append([cursor, end])
    return result


def _text(artifacts, unit):
    _unit_descriptor(unit)
    body = artifacts.read(unit['artifact'])
    _require(isinstance(body, bytes), 'An authenticated artifact reader must return bytes.')
    _require(hashlib.sha256(body).hexdigest() == unit['artifact']['sha256'] == unit['sha256']
             and len(body) == unit['artifact']['size'], 'The source body must match its exact artifact.')
    try:
        text = body.decode('utf-8')
    except UnicodeDecodeError as error:
        raise ResearchError('review_bar_delivery_invalid', 'Text delivery requires an eligible UTF-8 representation.') from error
    _require(len(text) == unit['characters'], 'The source character length must match its body.')
    _require(unit['representation'] and unit['kind'] in ('abstract', 'fulltext'),
             'A source body requires an explicit representation and depth.')
    return text


def _units(view, artifacts):
    units = {}
    for unit in view['inventory']['units']:
        if unit['kind'] not in ('abstract', 'fulltext'):
            continue
        _require(unit['handle'] not in units, 'Source handles must be unique.')
        _text(artifacts, unit)
        units[unit['handle']] = unit
    return units


def _targets(request, units, artifacts, *, normalized=False):
    kind = request['kind']
    if kind in ('source', 'source_need'):
        version = request['version_id']
        selected = [unit for unit in units.values() if version is not None
                    and unit['identity']['version_id'] == version and unit['kind'] == request['depth']]
    elif kind in ('unit', 'passage'):
        selected = [units[request['unit']]] if request['unit'] in units else []
    elif kind == 'artifact':
        selected = [unit for unit in units.values() if unit['sha256'] == request['sha256']]
    else:
        return []
    targets = []
    for unit in selected:
        start, end = 0, unit['characters']
        if kind == 'passage':
            anchor = request['anchor']
            from .openness_reading_v7 import _find_anchor
            start = _find_anchor(_text(artifacts, unit), anchor, normalized)
            if start is None:
                continue
            end = min(end, start + request['characters'])
        targets.append(dict(unit=unit['handle'], ranges=[[start, end]]))
    return targets


def _bound_source(unit):
    return dict(version_id=unit['identity']['version_id'], representation=unit['representation'],
                artifact=unit['artifact'], source_identity=unit['identity'])


def _aliases(unit, units):
    bound = _bound_source(unit)
    return sorted(row['handle'] for row in units.values() if _bound_source(row) == bound)


def _display_complete(view, unit):
    units = {row['handle']: row for row in view['inventory']['units'] if row['kind'] in ('abstract', 'fulltext')}
    aliases = _aliases(unit, units)
    observed = {row['obligation'] for row in view['display_coverage'] if row['unit'] in aliases}
    required = {obligation for handle in aliases for obligation in units[handle]['required_display']}
    return required <= observed


def _covered(targets, coverage, units):
    return bool(targets) and all(not _subtract(target['ranges'], coverage.get(target['unit'], []),
        units[target['unit']]['characters']) for target in targets)


def _add_coverage(rows, coverage, units, artifacts):
    for row in rows:
        if row.get('unit') not in units:
            continue
        unit = units[row['unit']]
        start, end = row['start'], row['end']
        _union([[start, end]], unit['characters'])
        text = _text(artifacts, unit)[start:end]
        _require(hashlib.sha256(text.encode('utf-8')).hexdigest() == row['sha256'],
                 'The authenticated delivery range must match the exact source bytes.')
        for handle in _aliases(unit, units):
            coverage[handle] = _union(coverage.get(handle, []) + [[start, end]], unit['characters'])


def _all_coverage(view, units, artifacts):
    coverage = {}
    _add_coverage(view['carried_delivery'], coverage, units, artifacts)
    for observation in view['observations']:
        _add_coverage(observation['deliveries'], coverage, units, artifacts)
    return coverage


def resolve_completion_request_versions(predecessor, completion_needs):
    """Map inherited request UIDs to authenticated version_ids from completion_needs."""
    if not predecessor:
        return {}
    predecessor_digest = digest(predecessor)
    resolved = {}
    for need in completion_needs or ():
        if not isinstance(need, dict) or need.get('origin') != 'request':
            continue
        binding = need.get('binding')
        version = need.get('version_id')
        if (isinstance(binding, dict) and isinstance(binding.get('request_uid'), str)
                and isinstance(version, str) and version.strip()
                and binding.get('ledger_digest') == predecessor_digest):
            resolved.setdefault(binding['request_uid'], version)
    return resolved


def resolve_inherited_source_versions(predecessor, completion_needs, state):
    """Map non-terminal inherited citation-only source_need IDs to resolved version_ids."""
    resolved_needs = resolve_completion_request_versions(predecessor, completion_needs)
    by_request_id = {}
    for inherited in state.get('inherited_requests', ()):
        if inherited.get('processing_status') == 'terminal':
            continue
        request = inherited.get('original_request', {})
        version = resolved_needs.get(inherited.get('request_uid'))
        if (request.get('kind') == 'source_need' and request.get('version_id') is None
                and isinstance(version, str) and isinstance(request.get('id'), str)):
            by_request_id.setdefault(request['id'], version)
    return by_request_id


def _inherited_request_targets(inherited, units, artifacts, resolved_needs, *, normalized=False):
    request = inherited['original_request']
    mapping = inherited['current_mapping']
    terminal = inherited['processing_status'] == 'terminal'
    if mapping is not None and mapping['unit'] in units:
        return request, [dict(unit=mapping['unit'], ranges=copy.deepcopy(mapping['intervals']))]
    if not terminal and request.get('kind') in ('source', 'source_need', 'artifact'):
        version = resolved_needs.get(inherited['request_uid'])
        effective = (dict(request, version_id=version)
                     if request['kind'] == 'source_need' and request.get('version_id') is None
                     and isinstance(version, str) else request)
        return effective, _targets(effective, units, artifacts, normalized=normalized)
    return request, []


def _ledger(artifacts, assignment, view):
    from .review_prompt_paragraphs import uses_normalized_quotes
    normalized = uses_normalized_quotes(assignment)
    units = _units(view, artifacts)
    coverage, requests, by_id = {}, [], {}
    _add_coverage(view['carried_delivery'], coverage, units, artifacts)
    predecessor = view.get('predecessor_delivery')
    historical = {row['request_uid']: row for row in predecessor['requests']} if predecessor else {}
    resolved_needs = resolve_completion_request_versions(predecessor, view.get('completion_needs', ()))
    resolved_uids = {}
    for inherited in view['state'].get('inherited_requests', []):
        request = inherited['original_request']
        uid = digest([inherited['origin_assignment_id'], inherited['origin_attempt_id'], request['id']])
        _require(uid == inherited['request_uid'] and request['id'] not in by_id,
                 'An inherited request must retain its unique authenticated origin.')
        terminal = inherited['processing_status'] == 'terminal'
        effective_request, targets = _inherited_request_targets(
            inherited, units, artifacts, resolved_needs, normalized=normalized)
        if effective_request is not request:
            resolved_uids[uid] = effective_request['version_id']
        earlier = historical.get(uid)
        row = dict(copy.deepcopy(earlier or {}), request_uid=uid, assignment_id=inherited['origin_assignment_id'],
            attempt_id=inherited['origin_attempt_id'], output_digest=inherited['origin_output_digest'],
            inventory_digest=inherited['original_inventory_digest'], request=copy.deepcopy(request),
            targets=targets, request_complete=terminal,
            status=earlier['status'] if terminal and earlier else 'terminal' if terminal else 'pending',
            inherited_outcome=copy.deepcopy(earlier) if terminal else None,
            historical_terminal=terminal, settlement_provenance=copy.deepcopy(inherited['settlement_provenance']))
        if terminal:
            row['request_satisfied'] = inherited['request_satisfied']
            row['whole_source_delivered'] = bool(earlier and earlier['whole_source_delivered'])
        requests.append(row)
        by_id[request['id']] = row
    for observation in view['observations']:
        output = observation['output']
        _require(digest(output) == observation['output_digest'], 'An accepted output must retain its exact digest.')
        prior_coverage = copy.deepcopy(coverage)
        _add_coverage(observation['deliveries'], coverage, units, artifacts)
        for delivery in observation['deliveries']:
            identifier = delivery.get('request_id')
            if identifier is None:
                continue
            _require(identifier in by_id, 'A delivery status must bind an earlier accepted request.')
            row = by_id[identifier]
            status = delivery.get('status', 'delivered')
            _require(status in ('unavailable', 'already_delivered', 'delivered', 'source_identity_unresolved',
                                'not_found', 'needs_disposition'),
                     'Unknown request delivery status.')
            if status == 'source_identity_unresolved':
                _require(row['request']['kind'] == 'source_need' and row['request']['version_id'] is None
                         and row['request_uid'] not in resolved_uids
                         and not row['targets'] and delivery.get('unit') is None,
                         'An unresolved status must retain an unresolved citation without delivery credit.')
            if status == 'already_delivered' and (row['targets'] or row['request']['kind'] in ('source', 'source_need')):
                _require(_covered(row['targets'], prior_coverage, units),
                         'Already-delivered status requires authenticated prior coverage of every obligation.')
            if delivery.get('request_complete'):
                row.update(request_complete=True, status=status)
        for identifier in output.get('settled_requests', []):
            _require(identifier in by_id, 'A settlement must bind an earlier accepted request.')
            by_id[identifier].update(request_complete=True, status='settled',
                settlement=dict(assignment_id=observation['assignment_id'], attempt_id=observation['attempt_id'],
                                output_digest=observation.get('selected_output_digest', observation['output_digest'])))
        for request in output.get('requests', []):
            _require(isinstance(request.get('id'), str) and request['id'].strip() and request['id'] not in by_id,
                     'Accepted request identifiers must be nonblank and reserved within their lineage.')
            targets = _targets(request, units, artifacts, normalized=normalized)
            row = dict(request_uid=digest([observation['assignment_id'], observation['attempt_id'], request['id']]),
                assignment_id=observation['assignment_id'], attempt_id=observation['attempt_id'],
                output_digest=observation.get('selected_output_digest', observation['output_digest']),
                request_digest=observation['request_digest'],
                inventory_digest=digest(view['inventory']), request=copy.deepcopy(request), targets=targets,
                request_complete=False, status='pending')
            requests.append(row)
            by_id[request['id']] = row
    sources = {}
    for request in requests:
        if request.get('historical_terminal'):
            continue
        request['request_satisfied'] = _covered(request['targets'], coverage, units)
        request['whole_source_delivered'] = bool(request['targets']) and all(_covered(
            [dict(unit=target['unit'], ranges=[[0, units[target['unit']]['characters']]])], coverage, units)
            and _display_complete(view, units[target['unit']]) for target in request['targets'])
        original = request['request']
        targets = request['targets'] or [dict(unit=None, ranges=[])]
        if not request['targets'] and original['kind'] not in ('source', 'source_need', 'unit', 'passage', 'artifact'):
            continue
        for target in targets:
            unit = units.get(target['unit'])
            version = (unit['identity']['version_id'] if unit
                       else resolved_uids.get(request['request_uid'], original.get('version_id')))
            representation = unit['representation'] if unit else original.get('depth')
            identity = dict(version_id=version, representation=representation,
                            artifact=unit['artifact'] if unit else None, unit=target['unit'])
            origin = dict(assignment_id=request['assignment_id'], attempt_id=request['attempt_id'],
                          request_uid=request['request_uid'])
            source_identity = (unit['identity'] if unit else dict(citation=original.get('citation'),
                               unit=original.get('unit'), artifact_sha256=original.get('sha256')))
            bound_source = dict(version_id=version, representation=representation,
                                artifact=identity['artifact'], source_identity=source_identity)
            source_key = digest(bound_source)
            if source_key not in sources:
                delivered = copy.deepcopy(coverage.get(target['unit'], []))
                length = unit['characters'] if unit else None
                unread = _subtract([[0, length]], delivered, length) if unit else []
                reason = ('source_identity_unresolved' if version is None else 'source_unavailable') if not unit else (
                    'bounded_passage' if original['kind'] == 'passage' and unread else 'capacity' if unread else None)
                if unit and not _display_complete(view, unit):
                    reason = 'representation_unavailable'
                handles = _aliases(unit, units) if unit else []
                sources[source_key] = dict(identity, unit_handles=handles,
                    entry_id=digest(dict(origin=origin, source=bound_source)), origin=origin,
                    source_identity=copy.deepcopy(source_identity),
                    citation=original.get('citation'), characters=length, requested_ranges=[],
                    delivered_ranges=delivered, undelivered_ranges=unread, request_ids=[], request_uids=[],
                    request_satisfied=bool(unit), whole_source_delivered=bool(unit) and not unread
                        and _display_complete(view, unit), reason=reason)
                if handles:
                    sources[source_key]['unit'] = handles[0]
            source = sources[source_key]
            source['requested_ranges'] = _union(source['requested_ranges'] + target['ranges'],
                                                unit['characters']) if unit else []
            if request['request_uid'] not in source['request_uids']:
                source['request_ids'].append(original['id'])
                source['request_uids'].append(request['request_uid'])
            source['request_satisfied'] = source['request_satisfied'] and _covered([target], coverage, units)
            if source['undelivered_ranges'] and original['kind'] != 'passage' and unit:
                source['reason'] = 'capacity'
    result = dict(protocol=PROTOCOL, assignment_id=assignment['id'], reviewer_id=assignment['reviewer_id'],
                  slot_id=assignment['slot_id'], requests=requests, sources=list(sources.values()))
    if predecessor is not None:
        result['predecessor_delivery'] = copy.deepcopy(predecessor)
    return result


def describe_bar_delivery(records, artifacts, assignment, state=None, *, read_session):
    """Derive terminal status and reading credit from authenticated observations."""
    if state is not None:
        _object(state)
        _json_value(state)
    view = _read(records, artifacts, assignment, read_session)
    _require(state is None or state == view['state'], 'The supplied state differs from its authenticated projection.')
    return _ledger(artifacts, assignment, view)


def plan_bar_source_request_from_view(artifacts, route, assignment, view, request):
    """Schedule uncovered intervals of a source request against an already-built view."""
    _request(request, route)
    units = _units(view, artifacts)
    ledger = _ledger(artifacts, assignment, view)
    from .review_prompt_paragraphs import uses_normalized_quotes
    normalized = uses_normalized_quotes(assignment)
    resolved_needs = resolve_completion_request_versions(
        view.get('predecessor_delivery'), view.get('completion_needs', ()))
    inherited = next((row for row in view['state'].get('inherited_requests', [])
                      if row['processing_status'] != 'terminal' and row['original_request'] == request), None)
    if inherited is not None:
        effective_request, targets = _inherited_request_targets(
            inherited, units, artifacts, resolved_needs, normalized=normalized)
    else:
        effective_request = request
        targets = _targets(request, units, artifacts, normalized=normalized)
    coverage = _all_coverage(view, units, artifacts)
    deliveries, scheduled = [], set()
    for target in targets:
        unit = units[target['unit']]
        source = digest(_bound_source(unit))
        ranges = _subtract(target['ranges'], coverage.get(target['unit'], []), unit['characters'])
        if ranges and source not in scheduled:
            deliveries.append(dict(unit=target['unit'], ranges=ranges))
            scheduled.add(source)
    satisfied = _covered(targets, coverage, units)
    return dict(request=copy.deepcopy(request), deliveries=deliveries, request_complete=not targets or satisfied,
                request_satisfied=satisfied, status='already_delivered' if satisfied else
                    'pending' if targets else 'source_identity_unresolved' if effective_request.get('version_id') is None
                    and effective_request['kind'] == 'source_need' else 'unavailable', ledger_digest=digest(ledger))


def plan_bar_source_request(records, artifacts, assignment, request, *, read_session):
    """Schedule every uncovered interval of a frozen source request, including holes."""
    view = _read(records, artifacts, assignment, read_session)
    return plan_bar_source_request_from_view(artifacts, _route(records, assignment), assignment, view, request)


def _need(need):
    _object(need, ('origin', 'binding', 'version_id', 'depth'))
    _json_value(need)
    origin, binding = need.get('origin'), need.get('binding')
    _require(set(need) == {'origin', 'binding', 'version_id', 'depth'} and isinstance(origin, str)
             and origin in _BINDINGS and isinstance(binding, dict) and set(binding) == _BINDINGS[origin],
             'A completion need must use an exact tagged origin binding.')
    _require(need['depth'] in ('abstract', 'fulltext') and isinstance(need['version_id'], str)
             and bool(need['version_id'].strip()), 'Completion requires an exact source version and depth.')
    for value in binding.values():
        _string(value)


def _needs(needs):
    _list(needs)
    _require(bool(needs), 'Completion requires authenticated source needs.')
    for need in needs:
        _need(need)
    _require(len({digest(row) for row in needs}) == len(needs),
             'Completion requires distinct authenticated source needs.')


def _completion(manifest):
    _object(manifest, ('protocol', 'assignment_id', 'needs', 'admission_revision', 'predecessor_state_digest',
                       'predecessor_ledger_digest', 'successor_binding', 'blind_context', 'prior_bar_standard',
                       'material_objections', 'bar_delivery', 'new_evidence'))
    _json_value(manifest)
    _require(manifest['protocol'] == COMPLETION_PROTOCOL, 'Unknown source-completion protocol.')
    _string(manifest['assignment_id'])
    _needs(manifest['needs'])
    _revision(manifest['admission_revision'])
    for key in ('predecessor_state_digest', 'predecessor_ledger_digest'):
        _string(manifest[key])
    _assignment(manifest['successor_binding'])
    _object(manifest['blind_context'])
    if manifest['prior_bar_standard'] is not None:
        _object(manifest['prior_bar_standard'])
    _objections(manifest['material_objections'])
    _object(manifest['bar_delivery'])
    _list(manifest['new_evidence'])
    for row in manifest['new_evidence']:
        _object(row, ('unit', 'ranges', 'required_display'))
        _unit_descriptor(row['unit'])
        _list(row['ranges'])
        for span in row['ranges']:
            _require(isinstance(span, list) and len(span) == 2, 'A delivery range requires two offsets.')
        _union(row['ranges'], row['unit']['characters'])
        _list(row['required_display'])
        for obligation in row['required_display']:
            _string(obligation)


def _origin(need, ledger, view):
    origin, binding = need['origin'], need['binding']
    if origin == 'objection':
        matches = [row for row in view['material_objections'] if row['id'] == binding['objection_id']
                   and row['material_version'] == binding['material_version']
                   and row.get('assignment_id') == binding['assignment_id']]
        _require(len(matches) == 1, 'The objection and material version must authenticate in this lineage.')
        _require(any(row.get('version_id') == need['version_id'] and row['depth'] == need['depth']
                     for row in matches[0]['source_needs']), 'The source must address the authenticated objection need.')
        return dict(version_id=need['version_id'], depth=need['depth'])
    _require(binding['ledger_digest'] == digest(ledger), 'The need must bind the deterministic predecessor ledger.')
    field, identity = ('requests', 'request_uid') if origin == 'request' else ('sources', 'entry_id')
    matches = [row for row in ledger[field] if row[identity] == binding[identity]]
    _require(len(matches) == 1, 'The request or limit entry must authenticate in this lineage.')
    row = matches[0]
    origin_row = row if origin == 'request' else row['origin']
    _require(all(binding[key] == origin_row[key] for key in ('assignment_id', 'attempt_id')),
             'The need must bind the originating accepted assignment and attempt.')
    if origin == 'request':
        original = row['request']
        if row['targets']:
            source = next(item for item in ledger['sources'] if row['request_uid'] in item['request_uids'])
            return dict(version_id=source['version_id'], depth=source['representation'],
                        request_uid=row['request_uid'], citation=source['citation'])
        return dict(version_id=original.get('version_id'), depth=original.get('depth'),
                    request_uid=row['request_uid'], citation=original.get('citation'))
    return dict(version_id=row['version_id'], depth=row['representation'],
                request_uid=row['origin']['request_uid'], citation=row['citation'])


def _binding(assignment):
    return {key: assignment[key] for key in ('id', 'route_id') + _IDENTITY}


def _recorded_standard(records, artifacts, assignment, view, read_session, at_revision=None):
    identity, seen = _binding(assignment), set()
    while True:
        _require(assignment['id'] not in seen, 'Recorded bar standard lineage must be acyclic.')
        seen.add(assignment['id'])
        _require(all(assignment[key] == identity[key] for key in _IDENTITY),
                 'The recorded bar standard must retain its reviewer, author, subject and slot.')
        if view['standard'] is not None:
            _require(view['completed'], 'An unfinished completion cannot replace a recorded bar standard.')
            return assignment, view
        identifier = view['last_recorded_bar_assignment_id']
        if identifier is None:
            return None
        _require(identifier in records.get('review_assignment', {}),
                 'The last recorded bar standard must name an authenticated assignment.')
        assignment = records['review_assignment'][identifier]
        _assignment(assignment)
        view = _read(records, artifacts, assignment, read_session, at_revision)


def plan_bar_source_completion(records, artifacts, prior, needs, *, successor, read_session,
                               read_capture, check_eligibility, at_revision=None):
    """Admit an authenticated need without result currency or acquisition credit."""
    _adapter(read_capture, 'native capture')
    _adapter(check_eligibility, 'route and context eligibility')
    _assignment(successor)
    _needs(needs)
    view = _read(records, artifacts, prior, read_session, at_revision)
    _require(all(prior[key] == successor[key] for key in _IDENTITY),
             'Source completion retains the original bar reviewer, author, subject and slot.')
    _require(successor['id'] != prior['id'] and view['head_assignment_id'] == prior['id'] and view['settled']
             and view['successor_assignment_id'] is None, 'Use the settled eligible head without a competing successor.')
    _require(check_eligibility(records, artifacts, prior, successor, at_revision=at_revision) is not False,
             'The route and blind-context eligibility check refused completion.')
    ledger = _ledger(artifacts, prior, view)
    units = _units(view, artifacts)
    coverage = _all_coverage(view, units, artifacts)
    recorded = _recorded_standard(records, artifacts, prior, view, read_session, at_revision)
    evidence = []
    for need in needs:
        origin = _origin(need, ledger, view)
        capture = read_capture(records, artifacts, need['version_id'], need['depth'], at_revision=at_revision)
        _object(capture, ('unit', 'identity_resolutions'))
        _json_value(capture)
        _list(capture['identity_resolutions'])
        for resolution in capture['identity_resolutions']:
            _object(resolution, ('request_uid', 'citation', 'version_id'))
            for key in ('request_uid', 'citation', 'version_id'):
                _string(resolution[key])
        unit = capture['unit']
        _text(artifacts, unit)
        _require(unit['identity']['version_id'] == need['version_id'] and unit['kind'] == need['depth'],
                 'The capture must authenticate the exact requested version and depth.')
        _require(origin['depth'] in (need['depth'], unit['representation']),
                 'Source completion cannot substitute a different requested representation.')
        if origin['version_id'] is None:
            resolution = {key: origin[key] for key in ('request_uid', 'citation')}
            resolution['version_id'] = need['version_id']
            _require(resolution in capture['identity_resolutions'],
                     'An unresolved citation requires an authenticated exact source-identity resolution.')
        else:
            _require(origin['version_id'] == need['version_id'], 'Source completion cannot change an exact source version.')
        old_units = [row for row in units.values() if row['identity'] == unit['identity']
                     and row.get('artifact') == unit['artifact'] and row.get('representation') == unit['representation']]
        covered = [span for old in old_units for span in coverage.get(old['handle'], [])]
        ranges = _subtract([[0, unit['characters']]], covered, unit['characters'])
        displays = sorted(set(unit['required_display']) - {item['obligation'] for item in view['display_coverage']
                          if any(item['unit'] == old['handle'] for old in old_units)})
        _require(bool(ranges) or bool(displays), 'The need requires newly deliverable intervals or display obligations.')
        row = dict(unit=copy.deepcopy(unit), ranges=ranges, required_display=displays)
        if row not in evidence:
            evidence.append(row)
    return dict(protocol=COMPLETION_PROTOCOL, assignment_id=prior['id'], needs=copy.deepcopy(needs),
        admission_revision=view['revision'], predecessor_state_digest=digest(view['state']),
        predecessor_ledger_digest=digest(ledger), successor_binding=_binding(successor),
        blind_context=copy.deepcopy(view['blind_context']),
        prior_bar_standard=copy.deepcopy(recorded[1]['standard']) if recorded else None,
        material_objections=copy.deepcopy(view['material_objections']), bar_delivery=ledger, new_evidence=evidence)


def authenticate_bar_source_completion(records, artifacts, assignment, manifest, *, read_session,
                                       read_capture, check_eligibility):
    """Rebuild historical transition predicates at the recorded admission revision."""
    _completion(manifest)
    _assignment(assignment)
    prior = _assignments(records).get(manifest['assignment_id'])
    _require(prior is not None, 'Source completion requires its recorded predecessor.')
    expected = plan_bar_source_completion(records, artifacts, prior, manifest['needs'], successor=assignment,
        read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility,
        at_revision=manifest['admission_revision'])
    _require(manifest == expected, 'The source-completion manifest differs from its authenticated transition.')
    return True


def _blind(value):
    if isinstance(value, dict):
        _require(not _EXCLUDED.intersection(value), 'Blind bar packets exclude statement and candidate evaluation material.')
        for child in value.values():
            _blind(child)
    elif isinstance(value, list):
        for child in value:
            _blind(child)


def build_bar_source_completion_packet(records, artifacts, assignment, completion, carry, *, authenticate_carry,
                                       read_session, read_capture, check_eligibility):
    """Construct a blind packet only after common carry authentication succeeds."""
    _adapter(authenticate_carry, 'common carry authentication')
    _completion(completion)
    _assignment(assignment)
    _object(carry, ('protocol', 'predecessor_assignment_id'))
    _json_value(carry)
    _string(carry['predecessor_assignment_id'])
    _require(completion['protocol'] == COMPLETION_PROTOCOL and completion['successor_binding'] == _binding(assignment),
             'The completion packet requires its exact successor binding.')
    prior = _assignments(records).get(completion['assignment_id'])
    _require(prior is not None, 'A completion packet requires its exact recorded predecessor.')
    expected = plan_bar_source_completion(records, artifacts, prior, completion['needs'], successor=assignment,
        read_session=read_session, read_capture=read_capture, check_eligibility=check_eligibility)
    _require(completion == expected, 'The completion packet must match the current authenticated plan.')
    _require(carry.get('protocol') == 'review-session-carry-v1'
             and carry.get('predecessor_assignment_id') == completion['assignment_id'],
             'Common carry must bind the same completion predecessor.')
    _require(authenticate_carry(records, artifacts, assignment, carry) is not False,
             'Common carry authentication refused the completion packet.')
    packet = dict(source_completion=copy.deepcopy(completion), field_context=copy.deepcopy(completion['blind_context']),
        prior_bar_standard=copy.deepcopy(completion['prior_bar_standard']),
        material_objections=copy.deepcopy(completion['material_objections']), source_needs=copy.deepcopy(completion['needs']),
        bar_delivery=copy.deepcopy(completion['bar_delivery']), carried_delivery=copy.deepcopy(carry),
        newly_supplied_evidence=copy.deepcopy(completion['new_evidence']))
    _blind(packet)
    return packet


def reassess_bar_objections(objections, output, *, validate_evidence):
    """Retire only the exact prior material version with an evidenced resolution."""
    _adapter(validate_evidence, 'current finding evidence')
    _json_value(objections)
    _objections(objections)
    _json_value(output)
    _object(output, ('value', 'objections'))
    _object(output['value'], ('objection_findings',))
    _response_objections(output['objections'])
    findings = output['value']['objection_findings']
    _list(findings)
    for finding in findings:
        _object(finding, ('id', 'status', 'reason', 'evidence'))
        _string(finding['id'])
        _string(finding['reason'])
        _list(finding['evidence'])
    ids = [row['id'] for row in findings]
    _require(len(ids) == len(set(ids)) and set(ids) == {row['id'] for row in objections},
             'Address every required historical objection exactly once.')
    result = []
    for objection in objections:
        finding = next(row for row in findings if row['id'] == objection['id'])
        _require(finding['status'] in ('resolved', 'continuing', 'contested') and finding.get('evidence')
                 and isinstance(finding.get('reason'), str) and finding['reason'].strip(),
                 'Every reassessment requires a status, reason and authenticated evidence.')
        _require(validate_evidence(finding['evidence']) is not False,
                 'The current evidence validator refused the objection finding.')
        if finding['status'] != 'resolved':
            retained = [row for row in output['objections'] if row['id'] == objection['id']]
            _require(len(retained) == 1 and all(retained[0][key] == objection[key]
                for key in ('claim', 'resolution_condition')), 'Continuing and contested objections remain binding.')
        result.append(dict(copy.deepcopy(objection), finding=copy.deepcopy(finding),
                           retired=finding['status'] == 'resolved'))
    return result


def project_bar_delivery_limits(records, artifacts, bars, *, read_session):
    """Forward only recorded bar standards and their authenticated final ledgers."""
    _assignments(records)
    _list(bars)
    projected = []
    for assignment in bars:
        view = _read(records, artifacts, assignment, read_session)
        recorded = _recorded_standard(records, artifacts, assignment, view, read_session)
        if recorded is not None:
            assignment, view = recorded
            projected.append(dict(assignment_id=assignment['id'], reviewer_id=assignment['reviewer_id'],
                slot_id=assignment['slot_id'], bar_standard=copy.deepcopy(view['standard']),
                material_objections=copy.deepcopy(view['material_objections']),
                bar_delivery_limits=_ledger(artifacts, assignment, view)))
    return projected
